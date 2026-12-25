//! `dirigent version`: this CLI's version, and what the dirigent it's signed in to runs
//! (control's `GET /about`, and your connected hosts from `GET /environments`).

use std::fmt::Write;

use serde::{Deserialize, Serialize};

use crate::api::Api;

/// `GET /about`.
#[derive(Deserialize, Serialize)]
pub struct About {
    pub control: Control,
    pub players: Players,
    pub postgres: Option<String>,
    pub clickhouse: Option<String>,
    pub pods: Option<Vec<Pod>>,
    #[serde(default)]
    pub errors: Vec<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Control {
    pub version: String,
    pub started: String,
    pub runner: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Players {
    pub vm: String,
    pub system: Option<System>,
}

#[derive(Deserialize, Serialize)]
pub struct System {
    pub configured: bool,
    pub state: Option<String>,
    pub store_path: Option<String>,
    pub error: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Pod {
    pub name: String,
    pub component: String,
    pub images: Vec<String>,
    pub phase: String,
    pub ready: bool,
    pub restarts: i32,
    pub started: Option<String>,
}

/// One of your connected hosts, as `GET /environments` tells it.
#[derive(Deserialize, Serialize)]
pub struct Host {
    pub name: String,
    pub os: String,
    pub arch: String,
    pub version: String,
    #[serde(rename = "busy")]
    pub started: u32,
    pub slots: u32,
}

#[derive(Deserialize)]
struct Environments {
    workers: Vec<serde_json::Value>,
}

/// What the dirigent runs, and workers.
pub async fn fetch(api: &mut Api) -> anyhow::Result<(About, Vec<Host>)> {
    let about: About = api.get("/about").await?;
    let environments: Environments = api.get("/environments").await?;
    let online = environments
        .workers
        .into_iter()
        .filter(|w| w["online"] == true)
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()?;
    Ok((about, online))
}

/// `about` and `hosts` as `dirigent version` prints them, under this CLI's version `cli`, for a
/// dirigent at `url`.
pub fn render(cli: &str, url: &str, about: &About, hosts: &[Host]) -> String {
    let mut out = String::new();
    use crate::output::{clean, field, title};
    let _ = writeln!(out, "{}", title("Dirigent"));
    field(&mut out, "CLI", cli);
    field(&mut out, "Server", url);
    let c = &about.control;
    let runner = c.runner.as_deref().unwrap_or("none");
    field(&mut out, "Control", &c.version);
    field(&mut out, "Started", &c.started);
    field(&mut out, "Runner", runner);
    let system = match &about.players.system {
        None => "unknown".to_string(),
        Some(System {
            configured: false, ..
        }) => "the image's own".to_string(),
        Some(s) => {
            let mut t = s.state.clone().unwrap_or_else(|| "not built".into());
            if let Some(p) = &s.store_path {
                let _ = write!(t, " {p}");
            }
            if let Some(e) = &s.error {
                let _ = write!(t, ": {e}");
            }
            t
        }
    };
    field(&mut out, "Player VM", &about.players.vm);
    field(&mut out, "System", &system);
    field(
        &mut out,
        "Postgres",
        about.postgres.as_deref().unwrap_or("unknown"),
    );
    field(
        &mut out,
        "ClickHouse",
        about.clickhouse.as_deref().unwrap_or("unknown"),
    );
    match &about.pods {
        None => field(&mut out, "Pods", "None (not in Kubernetes)"),
        Some(pods) => {
            let _ = writeln!(out, "\n{}", title("Pods"));
            // columns as wide as their widest
            let wc = pods.iter().map(|p| p.component.len()).max().unwrap_or(0);
            let wn = pods.iter().map(|p| p.name.len()).max().unwrap_or(0);
            for p in pods {
                let health = if p.ready {
                    "ready".to_string()
                } else {
                    p.phase.to_lowercase()
                };
                let restarts = match p.restarts {
                    0 => String::new(),
                    1 => ", 1 restart".into(),
                    n => format!(", {n} restarts"),
                };
                let _ = writeln!(
                    out,
                    "  {:<wc$}  {:<wn$}  {:<18}  {}",
                    clean(&p.component),
                    clean(&p.name),
                    clean(&format!("{health}{restarts}")),
                    clean(&p.images.join(" "))
                );
            }
        }
    }
    if hosts.is_empty() {
        field(&mut out, "Workers", "None connected");
    } else {
        let _ = writeln!(out, "\n{}", title("Connected workers"));
        for h in hosts {
            let _ = writeln!(
                out,
                "  {:<14} {} · {} {} · {}/{} busy",
                clean(&h.name),
                clean(&h.version),
                clean(&h.os),
                clean(&h.arch),
                h.started,
                h.slots
            );
        }
    }
    for e in &about.errors {
        field(&mut out, "Unavailable", e);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_tells_the_cli_control_players_databases_pods_and_hosts() {
        let about: About = serde_json::from_value(serde_json::json!({
            "control": {
                "version": "0.1.12+abc1234",
                "started": "2026-11-15T12:00:00Z",
                "runner": "kube:dirigent/dirigent",
            },
            "players": {
                "vm": "0.1.12+abc1234",
                "system": { "configured": true, "state": "ready", "store_path": "/nix/store/x" },
            },
            "postgres": "17.2",
            "clickhouse": null,
            "pods": [
                { "name": "dirigent-chlive-0", "component": "chlive", "images": ["chlive:sha-1"],
                  "phase": "Running", "ready": true, "restarts": 0 },
                { "name": "dirigent-web-1", "component": "web", "images": ["web:0.1.12"],
                  "phase": "Pending", "ready": false, "restarts": 2 },
            ],
            "errors": ["ClickHouse: no answer in 5 seconds"],
        }))
        .unwrap();
        let hosts = [Host {
            name: "macbook".into(),
            os: "macOS 15.2".into(),
            arch: "aarch64".into(),
            version: "0.1.12+abc1234".into(),
            started: 1,
            slots: 2,
        }];
        assert_eq!(
            render("0.1.12+abc1234", "https://d.example.com", &about, &hosts),
            "\
Dirigent
  CLI          0.1.12+abc1234
  Server       https://d.example.com
  Control      0.1.12+abc1234
  Started      2026-11-15T12:00:00Z
  Runner       kube:dirigent/dirigent
  Player VM    0.1.12+abc1234
  System       ready /nix/store/x
  Postgres     17.2
  ClickHouse   unknown

Pods
  chlive  dirigent-chlive-0  ready               chlive:sha-1
  web     dirigent-web-1     pending, 2 restarts  web:0.1.12

Connected workers
  macbook        0.1.12+abc1234 · macOS 15.2 aarch64 · 1/2 busy
  Unavailable  ClickHouse: no answer in 5 seconds
"
        );
    }

    #[test]
    fn outside_kubernetes_without_hosts_or_a_system_of_its_own() {
        let about: About = serde_json::from_value(serde_json::json!({
            "control": { "version": "dev", "started": "2026-11-15T12:00:00Z", "runner": null },
            "players": { "vm": "0.1.0", "system": { "configured": false } },
            "postgres": "17.2",
            "clickhouse": "26.7.2.59",
            "pods": null,
        }))
        .unwrap();
        let out = render("dev", "http://localhost:3000", &about, &[]);
        assert!(out.contains("Runner       none\n"), "{out}");
        assert!(out.contains("System       the image's own\n"), "{out}");
        assert!(
            out.contains("Pods         None (not in Kubernetes)\n"),
            "{out}"
        );
        assert!(out.contains("Workers      None connected\n"), "{out}");
    }
}
