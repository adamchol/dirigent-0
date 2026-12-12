//! Players can search, never choose where the subscription token goes.
use std::time::Duration;

use axum::{
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode},
    Json,
};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{authenticated_player, Control, Failed};

pub struct Brave {
    http: Client,
    key: HeaderValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Search {
    query: String,
    limit: Option<usize>,
    #[serde(default)]
    domains: Vec<String>,
}

pub async fn search(
    State(control): State<&'static Control>,
    headers: HeaderMap,
    Json(input): Json<Search>,
) -> Result<Json<Value>, Failed> {
    let subject = authenticated_player(control, &headers)?;
    let brave = control
        .brave
        .as_ref()
        .ok_or((StatusCode::NOT_FOUND, "search unavailable".into()))?;
    if !control
        .attached
        .lock()
        .await
        .values()
        .any(|a| a.subject == subject)
    {
        return Err((StatusCode::FORBIDDEN, "no active player".into()));
    }
    let url = Url::parse("https://api.search.brave.com/res/v1/web/search").unwrap();
    brave.run(url, input).await.map(Json)
}

impl Brave {
    pub fn configured() -> Option<Self> {
        Self::new(std::env::var("DIRIGENT_BRAVE_API_KEY").ok()?.trim())
    }

    fn new(token: &str) -> Option<Self> {
        if token.is_empty() {
            return None;
        }
        let mut key = HeaderValue::from_str(token).ok()?;
        key.set_sensitive(true);
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .ok()?;
        Some(Self { http, key })
    }

    async fn run(&self, mut url: Url, input: Search) -> Result<Value, Failed> {
        let limit = input.limit.unwrap_or(5);
        let mut query = input.query.trim().to_owned();
        if !(1..=10).contains(&limit) || query.is_empty() || input.domains.len() > 5 {
            return Err((StatusCode::BAD_REQUEST, "invalid search parameters".into()));
        }
        let domains: Vec<_> = input
            .domains
            .iter()
            .map(|d| d.to_ascii_lowercase())
            .collect();
        if !domains.is_empty() {
            if domains.iter().any(|d| {
                d.is_empty()
                    || d.len() > 253
                    || !d
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            }) {
                return Err((StatusCode::BAD_REQUEST, "invalid domain".into()));
            }
            query.push_str(&format!(" (site:{})", domains.join(" OR site:")));
        }
        if query.chars().count() > 400 {
            return Err((StatusCode::BAD_REQUEST, "query too long".into()));
        }
        url.query_pairs_mut()
            .append_pair("q", &query)
            .append_pair("count", &limit.to_string())
            .append_pair("text_decorations", "false");
        let failed = || (StatusCode::BAD_GATEWAY, "search failed".to_string());
        let mut response = self
            .http
            .get(url)
            .header("X-Subscription-Token", self.key.clone())
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|_| failed())?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            return Err((StatusCode::TOO_MANY_REQUESTS, "search rate limited".into()));
        }
        if !response.status().is_success() {
            return Err(failed());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
            if body.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err(failed());
            }
            body.extend_from_slice(&chunk);
        }
        let data: Value = serde_json::from_slice(&body).map_err(|_| failed())?;
        let results: Vec<_> = data["web"]["results"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let url = row["url"].as_str()?;
                let parsed = Url::parse(url).ok()?;
                let host = parsed.host_str()?;
                if !matches!(parsed.scheme(), "https" | "http")
                    || url.len() > 2048
                    || !(domains.is_empty()
                        || domains.iter().any(|d| {
                            host == d || host.strip_suffix(d).is_some_and(|s| s.ends_with('.'))
                        }))
                {
                    return None;
                }
                let title: String = row["title"].as_str()?.chars().take(250).collect();
                let snippet: String = row["description"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(800)
                    .collect();
                Some(json!({"url":url,"title":title,"snippet":snippet}))
            })
            .take(limit)
            .collect();
        Ok(json!({"results":results}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};

    #[tokio::test]
    async fn restricted_results_and_opaque_errors() {
        assert!(Brave::new("").is_none());
        let brave = Brave::new("mock").unwrap();
        let server = Router::new()
            .route(
                "/",
                get(|headers: HeaderMap, uri: axum::http::Uri| async move {
                    assert_eq!(headers["x-subscription-token"], "mock");
                    assert!(uri.query().unwrap().contains("q=a%26b+"));
                    Json(json!({"web":{"results":[
                        {"url":"https://notexample.org/","title":"outside"},
                        {"url":"https://www.example.org/","title":"inside","description":"found"},
                        {"url":"https://example.org/","title":"extra"}
                    ]}}))
                }),
            )
            .route(
                "/fail",
                get(|| async { (StatusCode::UNAUTHORIZED, "private upstream message") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let input = || Search {
            query: "a&b".into(),
            limit: Some(1),
            domains: vec!["example.org".into()],
        };
        let out = brave.run(url.clone(), input()).await.unwrap();
        assert_eq!(
            out,
            json!({"results":[{"url":"https://www.example.org/","title":"inside","snippet":"found"}]})
        );
        assert_eq!(
            brave
                .run(url.join("fail").unwrap(), input())
                .await
                .unwrap_err()
                .1,
            "search failed"
        );
        assert_eq!(
            brave
                .run(
                    url,
                    Search {
                        limit: Some(11),
                        ..input()
                    }
                )
                .await
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
    }
}
