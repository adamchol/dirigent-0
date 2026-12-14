//! Resolve the working window on attach and model switches, never on every tool call.
use crate::session::control::{AnthropicKey, PlanTokens};
use dirigent_protocol::control::{Provider, Settings};
use dirigent_protocol::WindowSource;
use serde_json::Value;
use std::time::Duration;

pub async fn window(
    cli: &crate::Args,
    settings: &Settings,
    key: &AnthropicKey,
    plan: &PlanTokens,
) -> (u64, WindowSource) {
    if let Some(window) = cli.context_window {
        return (window, WindowSource::Override);
    }
    let (provider, model) = (settings.provider, settings.model.as_str());
    if !cli.mock {
        let lookup = async {
            let (base, credential) = match provider {
                Provider::Anthropic => (
                    cli.base_url
                        .as_deref()
                        .unwrap_or("https://api.anthropic.com/v1/"),
                    key.ready().await?,
                ),
                Provider::Chatgpt => (cli.openai_base_url.as_str(), plan.ready().await?),
            };
            discover(base, provider, model, credential).await
        };
        if let Ok(Some(tokens)) = tokio::time::timeout(Duration::from_secs(2), lookup).await {
            return (tokens, WindowSource::Provider);
        }
        let tokens = fallback(provider, model);
        tracing::warn!(model, tokens, "model window unavailable, using fallback");
        return (tokens, WindowSource::Fallback);
    }
    (fallback(provider, model), WindowSource::Mock)
}

// A plan's catalog, not the public API model card, describes its supported windows.
async fn discover(base: &str, provider: Provider, model: &str, credential: String) -> Option<u64> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let mut url = reqwest::Url::parse(base).ok()?;
    url.path_segments_mut().ok()?.pop_if_empty().push("models");
    let request = match provider {
        Provider::Anthropic => {
            url.path_segments_mut().ok()?.push(model);
            client
                .get(url)
                .header("anthropic-version", "2023-06-01")
                .header("x-api-key", credential)
        }
        Provider::Chatgpt => client.get(url).bearer_auth(credential),
    };
    let response = request.send().await.ok()?.error_for_status().ok()?;
    let body: Value = response.json().await.ok()?;
    let tokens = |v: &Value| {
        v.as_u64()
            .filter(|n| (1_024..=u64::from(u32::MAX)).contains(n))
    };
    match provider {
        Provider::Anthropic => tokens(&body["max_input_tokens"]),
        Provider::Chatgpt => {
            let entry = body["models"]
                .as_array()?
                .iter()
                .find(|m| m["slug"] == model)?;
            // The account's maximum takes precedence even if smaller than the default.
            tokens(&entry["max_context_window"]).or_else(|| tokens(&entry["context_window"]))
        }
    }
}

fn base_model(model: &str) -> &str {
    model
        .rsplit_once('-')
        .filter(|(_, s)| s.len() == 8 && s.bytes().all(|c| c.is_ascii_digit()))
        .map_or(model, |(id, _)| id)
}

// Astra's total includes 128k reserved for output, not usable prompt space.
// https://developers.openai.com/api/docs/models/gpt-6.3-astra
pub fn prompt_budget(settings: &Settings, window: u64) -> u64 {
    match (settings.provider, base_model(&settings.model)) {
        (Provider::Chatgpt, "gpt-6.3-astra") => window.min(922_000),
        _ => window,
    }
}

fn fallback(provider: Provider, model: &str) -> u64 {
    let id = base_model(model);
    match provider {
        Provider::Anthropic => match id {
            "claude-sonnet-4-6" | "claude-sonnet-5" | "claude-sonnet-5-5" | "claude-haiku-5-5"
            | "claude-opus-4-6" | "claude-opus-4-7" | "claude-opus-4-8" | "claude-opus-5"
            | "claude-opus-5-5" | "claude-fable-5" | "claude-fable-5-1" | "claude-fable-5-2" => {
                1_000_000
            }
            _ => 200_000,
        },
        Provider::Chatgpt => match id {
            "gpt-6.3-astra" => 1_050_000,
            "gpt-5.5" => 400_000,
            _ => 272_000,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Json, Router};
    use serde_json::json;

    #[test]
    fn defaults_depend_on_model_and_provider() {
        assert_eq!(fallback(Provider::Anthropic, "claude-sonnet-5"), 1_000_000);
        assert_eq!(
            fallback(Provider::Anthropic, "claude-opus-4-6-20260101"),
            1_000_000
        );
        assert_eq!(fallback(Provider::Anthropic, "claude-haiku-4-5"), 200_000);
        assert_eq!(
            fallback(Provider::Anthropic, "claude-sonnet-5-custom"),
            200_000
        );
        assert_eq!(fallback(Provider::Chatgpt, "gpt-5.5"), 400_000);
        assert_eq!(fallback(Provider::Chatgpt, "gpt-6.3-astra"), 1_050_000);
        assert_eq!(fallback(Provider::Chatgpt, "unknown"), 272_000);
    }

    #[tokio::test]
    async fn uses_the_matching_catalog_entry_and_honors_smaller_windows() {
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async {
                    Json(json!({"models":[
                        {"slug":"gpt-6.3-astra", "context_window":272000, "max_context_window":1050000},
                        {"slug":"a", "context_window":128000, "max_context_window":0},
                        {"slug":"b", "max_context_window":512000},
                        {"slug":"c", "context_window":0},
                        {"slug":"d", "context_window":400000, "max_context_window":200000}
                    ]}))
                }),
            )
            .route(
                "/v1/models/claude-sonnet-5",
                get(|| async { Json(json!({"max_input_tokens":600000})) }),
            );
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1/", tcp.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(tcp, app).await });
        for (model, expected) in [
            ("gpt-6.3-astra", Some(1050000)),
            ("a", Some(128000)),
            ("b", Some(512000)),
            ("c", None),
            ("d", Some(200000)),
            ("missing", None),
        ] {
            assert_eq!(
                discover(&base, Provider::Chatgpt, model, "mock".into()).await,
                expected
            );
        }
        assert_eq!(
            discover(&base, Provider::Anthropic, "claude-sonnet-5", "mock".into()).await,
            Some(600000)
        );
        assert_eq!(
            discover(&base, Provider::Anthropic, "missing", "mock".into()).await,
            None
        );
        server.abort();
    }
}
