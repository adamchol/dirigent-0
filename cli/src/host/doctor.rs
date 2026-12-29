//! Explicit connectivity checks, without registering a worker or taking a lease.
use super::{enroll, service, status, Config, Endpoints};
use crate::{api::Api, credentials, output, AuthMode};
use chlive_client::{ServerMsg, AUTH_MISSING};
use dirigent_player::control_socket;
use dirigent_protocol::control::pb::{self, players_client::PlayersClient};
use futures::{Future, SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::time::timeout;
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Error, Message},
};
use tonic::Code;

const LIMIT: Duration = Duration::from_secs(8);

#[derive(Serialize)]
struct Check {
    name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint: Option<String>,
    ok: bool,
    ms: u64,
    detail: String,
}

type Outcome = Result<String, String>;

// Never print credentials, raw network errors, server bodies or query parameters.
fn display_url(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return "invalid URL".into();
    };
    if !matches!(parsed.scheme(), "http" | "https" | "ws" | "wss") {
        return "invalid URL".into();
    }
    if !matches!(parsed.path(), "/" | "/api" | "/live" | "/connect") {
        parsed.set_path("/redacted");
    }
    let _ = parsed.set_password(None);
    let _ = parsed.set_username("");
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.to_string()
}

async fn check(
    name: &'static str,
    endpoint: Option<&str>,
    probe: impl Future<Output = Outcome>,
) -> Check {
    let start = Instant::now();
    let result = timeout(LIMIT, probe).await.unwrap_or_else(|_| {
        Err(format!(
            "Timed out after {}s. Check reachability and proxy timeouts.",
            LIMIT.as_secs()
        ))
    });
    Check {
        name,
        endpoint: endpoint.map(display_url),
        ok: result.is_ok(),
        ms: start.elapsed().as_millis() as u64,
        detail: result.unwrap_or_else(|e| e),
    }
}

fn network(error: &str) -> String {
    let lower = error.to_lowercase();
    if lower.contains("certificate") || lower.contains("tls") {
        "TLS failed. Check certificate trust and hostname.".into()
    } else if lower.contains("dns") || lower.contains("lookup address") {
        "Name resolution failed. Check DNS or tailnet access.".into()
    } else if lower.contains("refused") {
        "Connection refused. Check the service and port.".into()
    } else if lower.contains("timed out") {
        "Connection timed out. Check network access.".into()
    } else {
        "Connection failed. Check the address and network route.".into()
    }
}

async fn api(http: &reqwest::Client, base: &str) -> Outcome {
    let response = http
        .get(format!("{base}/auth"))
        .send()
        .await
        .map_err(|e| network(&format!("{:#}", anyhow::Error::from(e))))?;
    if !response.status().is_success() {
        return Err(format!(
            "HTTP {}. Check the API route.",
            response.status().as_u16()
        ));
    }
    match response.json::<AuthMode>().await {
        Ok(AuthMode::Declared) => Ok("Declared authentication".into()),
        Ok(AuthMode::Oidc { .. }) => Ok("OpenID Connect".into()),
        Err(_) => Err("Not a Dirigent API response. Check /api routing.".into()),
    }
}

async fn control(ep: &Endpoints) -> Outcome {
    // Expect the specific refusal for an empty, uncredentialed request. A 101
    // upgrade or HTTP 200 alone could just be a proxy or the HTML frontend.
    let result = if control_socket::is_web(&ep.control) {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tx.send(pb::FromPlayer::default())
            .await
            .expect("receiver is here");
        control_socket::open::<_, pb::ToPlayer>(&ep.control, None, rx)
            .await
            .map(|_| ())
    } else {
        let channel = dirigent_player::control_channel(&ep.control)
            .await
            .map_err(|e| {
                let text = format!("{e:#}");
                if text.contains("HTTP/2 was not negotiated") {
                    super::diagnose(&text)
                } else {
                    network(&text)
                }
            })?;
        PlayersClient::new(channel)
            .host(tokio_stream::empty::<pb::FromHost>())
            .await
            .map(|_| ())
            .map_err(Into::into)
    };
    let Err(error) = result else {
        return Err("Control accepted an empty request unexpectedly.".into());
    };
    let web = control_socket::is_web(&ep.control);
    if let Some(s) = error.downcast_ref::<tonic::Status>() {
        if (web && s.code() == Code::InvalidArgument)
            || (!web
                && s.code() == Code::Unauthenticated
                && s.message() == "worker credential required")
        {
            return Ok(format!("{} route verified", ep.transport()));
        }
        if s.message().contains("invalid compression flag: 60") {
            return Err(super::diagnose(s.message()));
        }
        return Err(format!(
            "Unexpected {} response ({}). Check routing to control.",
            ep.transport(),
            s.code()
        ));
    }
    let reason = error.to_string();
    if reason.starts_with("WebSocket upgrade returned HTTP") {
        return Err(
            "WebSocket upgrade failed. Check /connect routing and web/control versions.".into(),
        );
    }
    Err(network(&format!("{error:#}")))
}

async fn events(url: &str, token: Option<String>) -> Outcome {
    let config = WebSocketConfig::default()
        .max_message_size(Some(65536))
        .max_frame_size(Some(65536));
    let (mut socket, _) = connect_async_with_config(url, Some(config), true)
        .await
        .map_err(|e| match e {
            Error::Http(r) => format!(
                "WebSocket upgrade returned HTTP {}. Check /live routing and proxy authentication.",
                r.status().as_u16()
            ),
            other => network(&other.to_string()),
        })?;
    let hello = if let Some(token) = &token {
        json!({"type":"hello","token":token})
    } else {
        json!({"type":"hello"})
    };
    socket
        .send(Message::Text(hello.to_string().into()))
        .await
        .map_err(|_| "Could not send chlive greeting.")?;
    while let Some(Ok(frame)) = socket.next().await {
        let Message::Text(text) = frame else { continue };
        return match serde_json::from_str::<ServerMsg>(&text) {
            Ok(ServerMsg::Authenticated { .. }) if token.is_some() => {
                Ok("chlive authenticated".into())
            }
            Ok(ServerMsg::Error { code, .. }) if token.is_none() && code == AUTH_MISSING => {
                Ok("chlive route verified (no credentials sent)".into())
            }
            Ok(ServerMsg::Error { .. }) => {
                Err("chlive refused authentication. Check sign-in and the event server.".into())
            }
            _ => Err("Not a chlive greeting. Check the /live WebSocket route.".into()),
        };
    }
    Err("Socket closed before chlive replied. Check the /live upstream.".into())
}

async fn inspect(http: reqwest::Client, url: Option<String>) -> Result<Vec<Check>, String> {
    let explicit = url.is_some();
    let mut config = Config::default();
    let mut local = None;
    let mut account = None;
    let mut configured = false;
    if let Some(url) = url {
        config.url = Some(url);
    } else {
        let services = match service::os() {
            Ok(os) => timeout(Duration::from_secs(2), status::services(os))
                .await
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let path = status::service_config(&services).map_err(|_| "Cannot locate worker.toml.")?;
        configured = path.exists();
        config = Config::load(&path)
            .map_err(|_| "Could not read worker.toml. Check permissions and TOML keys.")?;
        local = enroll::local()
            .map_err(|_| "Cannot read worker.json. Check the worker registration.")?;
        if let Some(w) = &local {
            w.policy.apply(&mut config);
        }
        let path = credentials::path().map_err(|_| "Cannot locate CLI credentials.")?;
        account = credentials::load(&path)
            .map_err(|_| "Cannot read CLI credentials. Check dirigent login.")?
            .map(|creds| Api::read_only(http.clone(), creds));
    }
    let saved = local
        .as_ref()
        .map(|w| w.api.as_str())
        .or_else(|| account.as_ref().map(|a| a.creds.api.as_str()))
        .unwrap_or_default();
    if saved.is_empty() && config.url.is_none() && config.api.is_none() {
        return Err(
            "No server configured. Use dirigent doctor --url <web origin> or dirigent login."
                .into(),
        );
    }
    let ep = config.endpoints(saved).map_err(|_| {
        "Invalid endpoints. Check url, api, control_grpc and chlive in the worker configuration."
    })?;
    let mut checks = vec![];
    if local.as_ref().is_some_and(|w| w.api != ep.api) {
        return Err("The configured API differs from the enrolled server. Restore the original api in worker.toml.".into());
    }
    let account_and_events = async {
        let mut token = None;
        let authentication = async {
            let Some(mut account) = account else {
                return Ok("Not signed in · registration not checked".into());
            };
            if account.creds.api != ep.api {
                return Err("Signed in to a different API. Check the selected server.".into());
            }
            let data = account
                .get::<Value>("/workers")
                .await
                .map_err(|_| "Cannot verify sign-in. Check the API or run dirigent login.")?;
            let workers = data["workers"]
                .as_array()
                .ok_or("Unexpected /workers response. Check the server version.")?;
            // Never send a user token to a worker-specified alternate event server.
            if crate::sync::live(&ep.api).ok().as_deref() == Some(&ep.chlive) {
                token = Some(
                    account
                        .chlive_token()
                        .await
                        .map_err(|_| "Cannot obtain an event token. Check dirigent login.")?,
                );
            }
            let Some(w) = &local else {
                return Ok("Signed in · no local worker registration".into());
            };
            match workers
                .iter()
                .find(|r| r["id"] == w.id && r["mine"] == true)
            {
                None => Err("Worker not visible. Check account or revocation.".into()),
                Some(w) if w["online"] != true => {
                    Err("Worker offline. Check dirigent worker status --verbose.".into())
                }
                Some(w) if w["draining"] == true => {
                    Ok("Online · draining (not accepting sessions)".into())
                }
                Some(_) => Ok("Registered and online".into()),
            }
        };
        let auth = check("Account", None, authentication).await;
        let live = check("Events", Some(&ep.chlive), events(&ep.chlive, token)).await;
        (auth, live)
    };
    let runtime = async {
        if !configured && local.is_none() {
            return None;
        }
        let probe = async {
            config.check().map_err(|_| "Invalid runtime configuration. Check enabled runtimes, engine and directory permissions.")?;
            config.prepare().await.map_err(|e| e.to_string())?;
            Ok(output::runtimes(config.native, !config.no_container).to_string())
        };
        Some(check("Runtime", None, probe).await)
    };
    let (api_check, control_check, (auth, event_check), runtime) = tokio::join!(
        check("API", Some(&ep.api), api(&http, &ep.api)),
        check("Control", Some(&ep.control), control(&ep)),
        account_and_events,
        runtime
    );
    checks.extend([api_check, control_check, event_check]);
    if !explicit {
        checks.push(auth);
    }
    checks.extend(runtime);
    Ok(checks)
}

pub async fn run(url: Option<String>, json: bool) -> anyhow::Result<bool> {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(LIMIT)
        .build()?;
    let checks = inspect(http, url).await.unwrap_or_else(|detail| {
        vec![Check {
            name: "Config",
            endpoint: None,
            ok: false,
            ms: 0,
            detail,
        }]
    });
    let ok = checks.iter().all(|c| c.ok);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"ok":ok,"version":dirigent_player::version(),"checks":checks})
            )?
        );
    } else {
        println!(
            "{}  {}\n",
            output::title("Dirigent doctor"),
            output::dim(dirigent_player::version())
        );
        for c in checks {
            let result = if c.ok { "✓" } else { "✗" };
            let timing = if c.endpoint.is_some() {
                format!("{} ms", c.ms)
            } else {
                String::new()
            };
            println!(
                "{result}  {:<9} {:>8}  {}",
                c.name,
                timing,
                output::clean(&c.detail)
            );
            if let Some(url) = c.endpoint {
                println!("   {}", output::dim(&url));
            }
        }
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_hide_credentials_and_custom_paths() {
        assert_eq!(
            display_url("wss://user:secret@example.org/live?token=secret#secret"),
            "wss://example.org/live"
        );
        assert_eq!(
            display_url("https://example.org/secret"),
            "https://example.org/redacted"
        );
        assert!(!network("TLS failure: secret").contains("secret"));
    }

    #[tokio::test]
    async fn explicit_origin_rejects_credentials_before_probing() {
        let result = inspect(
            reqwest::Client::new(),
            Some("https://user:secret@example.org".into()),
        )
        .await;
        assert!(result.is_err_and(|message| !message.contains("secret")));
    }

    #[tokio::test]
    async fn event_probe_requires_protocol_reply_not_just_upgrade() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/live", listener.local_addr().unwrap());
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let hello = socket.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(hello.as_str(), r#"{"type":"hello"}"#);
            socket.send(Message::Text("secret".into())).await.unwrap();
        };
        let (_, result) = tokio::join!(server, check("Events", Some(&url), events(&url, None)));
        assert!(!result.ok);
        assert!(!result.detail.contains("secret"));
    }
}
