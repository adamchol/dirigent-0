//! Session-scoped originals in control; only derived visual inputs in this player's cache.
use super::{Registry, Tool, ToolCtx, ToolOutput};
use crate::provider::{Request, ToolSpec};
use anyhow::{anyhow, ensure, Result};
use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use dirigent_protocol::{
    attachment::{self, Attachment, FILE_LIMIT, IMAGE_LIMIT},
    control::pb,
    ContentBlock, Event,
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{io::AsyncReadExt, sync::watch};
use tokio_util::sync::CancellationToken;

pub(crate) fn omitted_images(count: usize) -> usize {
    count.saturating_sub(12).div_ceil(4) * 4
}

type Visual = (&'static str, Arc<str>);
pub struct Client {
    url: String,
    http: reqwest::Client,
    tokens: watch::Receiver<pb::Tokens>,
    // Rebuilt from handled inputs and successful tool events, not summaries.
    files: Mutex<Vec<Attachment>>,
    cache: tokio::sync::Mutex<VecDeque<(String, Visual)>>,
    local: bool,
}
impl Registry {
    pub fn with_attachments(
        mut self,
        control: &str,
        tokens: watch::Receiver<pb::Tokens>,
        local: bool,
    ) -> Result<Self> {
        self.attachments = Some(Arc::new(Client {
            url: format!("{}/attachments", control.trim_end_matches('/')),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(100))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            tokens,
            files: Mutex::default(),
            cache: Default::default(),
            local,
        }));
        for tool in [Action::View, Action::List, Action::Share] {
            if !local && matches!(tool, Action::Share) {
                continue;
            }
            self.specs.push(tool.spec());
            self.tools.push(Arc::new(tool));
        }
        Ok(self)
    }
}

pub async fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        tokio::fs::metadata(path).await?.is_file(),
        "Expected a regular file"
    );
    let f = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await?;
    let meta = f.metadata().await?;
    ensure!(
        meta.is_file() && meta.len() <= limit as u64,
        "Expected a regular file no larger than {limit} bytes"
    );
    let mut bytes = Vec::new();
    f.take(limit as u64 + 1).read_to_end(&mut bytes).await?;
    ensure!(bytes.len() <= limit, "File too large");
    Ok(bytes)
}

impl Client {
    pub fn observe(&self, event: &Event) {
        let refs = match event {
            Event::UserMessage { attachments, .. } => attachments.clone(),
            Event::ToolResult {
                meta,
                is_error: false,
                name,
                ..
            } if matches!(name.as_str(), "Read" | "ViewImage" | "ShareFile") => {
                serde_json::from_value(meta["attachments"].clone()).unwrap_or_default()
            }
            _ => return,
        };
        let mut files = self.files.lock().unwrap();
        for file in refs
            .into_iter()
            .take(8)
            .filter(|a| attachment::valid(&a.sha256))
        {
            if !files.contains(&file) {
                files.push(file)
            }
        }
    }
    fn token(&self) -> String {
        self.tokens.borrow().player.clone()
    }
    async fn upload(
        &self,
        ctx: &ToolCtx,
        path: &Path,
        bytes: Vec<u8>,
        inspect: bool,
    ) -> Result<Attachment> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow!("Invalid filename"))?;
        if inspect {
            ensure!(
                bytes.len() <= IMAGE_LIMIT && attachment::format(&bytes).is_some(),
                "Expected a PNG, JPEG or WebP up to 10 MiB"
            )
        }
        ensure!(
            ctx.secrets.redact(name) == name
                && !ctx
                    .secrets
                    .current()
                    .values()
                    .any(|v| !v.is_empty() && bytes.windows(v.len()).any(|w| w == v.as_bytes())),
            "File contains a session secret"
        );
        let hash = attachment::digest(&bytes);
        let mut url = url::Url::parse(&self.url)?;
        url.query_pairs_mut().append_pair("name", name);
        if inspect {
            url.query_pairs_mut().append_pair("inspect", "true");
        }
        let result = self
            .http
            .post(url)
            .bearer_auth(self.token())
            .body(bytes)
            .send()
            .await
            .map_err(|_| anyhow!("Could not upload file"))?;
        ensure!(
            result.status().is_success(),
            "Attachment upload failed: {}",
            result.status()
        );
        let file: Attachment = result
            .json()
            .await
            .map_err(|_| anyhow!("Invalid upload response"))?;
        ensure!(file.sha256 == hash, "Attachment integrity check failed");
        if inspect {
            ensure!(file.width.is_some(), "Invalid, animated or oversized image");
            ctx.record_read(path)
        }
        Ok(file)
    }
    pub async fn inspect(&self, ctx: &ToolCtx, path: &Path, bytes: Vec<u8>) -> ToolOutput {
        match self.upload(ctx, path, bytes, true).await {
            Ok(f) => output(vec![f], false),
            Err(e) => ToolOutput::error(e.to_string()),
        }
    }
    async fn visual(&self, hash: &str) -> Result<Visual> {
        ensure!(attachment::valid(hash), "Invalid attachment ID");
        let mut cache = self.cache.lock().await;
        if let Some((_, data)) = cache.iter().find(|(id, _)| id == hash) {
            return Ok(data.clone());
        }
        let response = self
            .http
            .get(format!("{}/{hash}", self.url))
            .bearer_auth(self.token())
            .send()
            .await?
            .error_for_status()?;
        let bytes = response.bytes().await?;
        ensure!(
            bytes.len() <= IMAGE_LIMIT && attachment::digest(&bytes) == hash,
            "Invalid image bytes"
        );
        let data: Visual = tokio::task::spawn_blocking(move || {
            attachment::visual(&bytes).map(|(mime, b)| (mime, STANDARD.encode(b).into()))
        })
        .await?
        .ok_or_else(|| anyhow!("Invalid image"))?;
        cache.push_back((hash.to_owned(), data.clone()));
        if cache.len() > 12 {
            cache.pop_front();
        }
        Ok(data)
    }
    /// Drop four at a time; even immediately after eviction the last eight fit.
    pub async fn prepare(&self, req: &mut Request) {
        let count = req
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter(|b| matches!(b, ContentBlock::Image { .. }))
            .count();
        let mut skip = omitted_images(count);
        for block in req.messages.iter_mut().flat_map(|m| &mut m.content) {
            if let ContentBlock::Image { file, data } = block {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                match self.visual(&file.sha256).await {
                    Ok(v) => *data = Some(v),
                    Err(_) => {
                        *block = ContentBlock::Text {
                            text: format!("[Image unavailable: {:?}, attachment_id: {}. Tell the user; do not infer its contents.]", file.name, file.sha256),
                        };
                    }
                }
            }
        }
    }
    fn source(&self, input: &Value, ctx: &ToolCtx) -> Result<Source> {
        // Some providers fill unused optional strings with empty placeholders.
        let field = |key: &str| -> Result<Option<&str>> {
            match &input[key] {
                Value::Null => Ok(None),
                Value::String(s) if s.trim().is_empty() => Ok(None),
                Value::String(s) => {
                    ensure!(
                        ctx.secrets.redact(s) == *s,
                        "Input contains a session secret"
                    );
                    Ok(Some(s))
                }
                _ => Err(anyhow!("Expected a string for {key}")),
            }
        };
        let source = match (field("file_path")?, field("attachment_id")?) {
            (Some(p), None) if self.local => {
                let path = ctx.resolve(p).map_err(anyhow::Error::msg)?;
                let meta = path.metadata()?;
                ensure!(
                    meta.is_file() && meta.len() <= FILE_LIMIT as u64,
                    "Expected a regular file up to 100 MiB"
                );
                Origin::Local(p.to_owned())
            }
            (None, Some(id)) => {
                let id = id.strip_prefix("sha256:").unwrap_or(id);
                let file = self
                    .files
                    .lock()
                    .unwrap()
                    .iter()
                    .rev()
                    .find(|f| f.sha256 == id)
                    .cloned()
                    .ok_or_else(|| anyhow!("Unknown attachment; use ListAttachments"))?;
                ensure!(
                    ctx.secrets.redact(&file.name) == file.name,
                    "Filename contains a session secret"
                );
                Origin::Stored(file)
            }
            _ => {
                return Err(anyhow!(
                "Provide exactly one non-empty absolute file_path (coder only) or attachment_id"
            ))
            }
        };
        Ok(Source {
            origin: source,
            caption: field("caption")?.map(String::from),
        })
    }

    async fn resolve(&self, source: Source, ctx: &ToolCtx, inspect: bool) -> Result<Attachment> {
        let mut f = match source.origin {
            Origin::Local(p) => {
                // Prior uploads may have taken time; check path containment again.
                let path = ctx.resolve(&p).map_err(anyhow::Error::msg)?;
                let bytes = read(&path, if inspect { IMAGE_LIMIT } else { FILE_LIMIT }).await?;
                self.upload(ctx, &path, bytes, inspect).await?
            }
            Origin::Stored(f) => {
                if inspect {
                    self.visual(&f.sha256)
                        .await
                        .map_err(|_| anyhow!("Image unavailable or unsupported"))?;
                }
                f
            }
        };
        f.caption = source.caption;
        Ok(f)
    }
}

struct Source {
    origin: Origin,
    caption: Option<String>,
}

enum Origin {
    Local(String),
    Stored(Attachment),
}
fn output(files: Vec<Attachment>, shared: bool) -> ToolOutput {
    let action = if shared { "Shared" } else { "Inspected" };
    let summary = files
        .iter()
        .map(|f| {
            format!(
                "{action} {:?} ({} bytes, attachment_id: {})",
                f.name, f.size, f.sha256
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    ToolOutput::ok(summary).with_meta(json!({"attachments":files}))
}

enum Action {
    View,
    List,
    Share,
}
impl Action {
    async fn run(&self, input: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let c = ctx
            .attachments
            .as_ref()
            .ok_or_else(|| anyhow!("Attachment service unavailable"))?;
        match self {
            Self::List => {
                let offset = super::opt_u64(&input, "offset").unwrap_or(0) as usize;
                let files = c.files.lock().unwrap();
                let page = files.iter().rev().skip(offset).take(40).collect::<Vec<_>>();
                Ok(ToolOutput::ok(
                    json!({"total":files.len(),"files":page}).to_string(),
                ))
            }
            Self::View => Ok(output(
                vec![c.resolve(c.source(&input, ctx)?, ctx, true).await?],
                false,
            )),
            Self::Share => {
                let list = input["files"]
                    .as_array()
                    .ok_or_else(|| anyhow!("Expected files"))?;
                ensure!((1..=8).contains(&list.len()), "Share 1–8 files");
                // Reject malformed batches before uploading any of their files.
                let sources = list
                    .iter()
                    .map(|item| c.source(item, ctx))
                    .collect::<Result<Vec<_>>>()?;
                let mut files = vec![];
                for source in sources {
                    files.push(c.resolve(source, ctx, false).await?)
                }
                Ok(output(files, true))
            }
        }
    }
}
#[async_trait]
impl Tool for Action {
    fn spec(&self) -> ToolSpec {
        let mut source = json!({"type":"object","properties":{"file_path":{"type":"string"},"attachment_id":{"type":"string"}},"additionalProperties":false});
        let (name, description, input_schema) = match self {
            Self::View => (
                "ViewImage",
                "Inspect a still image by absolute file_path (coder only) or session attachment_id. Supply exactly one. Not a delivery tool.",
                source,
            ),
            Self::List => (
                "ListAttachments",
                "Find historical session attachments, newest first. Use sha256 as attachment_id. 40 per page, zero-based offset.",
                json!({"type":"object","properties":{"offset":{"type":"integer","minimum":0}},"additionalProperties":false}),
            ),
            Self::Share => {
                source["properties"]["caption"] = json!({"type":"string"});
                (
                    "ShareFile",
                    "Deliver selected files to the user in chat, up to 100 MiB each. For each provide either absolute file_path or an immutable attachment_id, optionally caption. Never share credentials or sensitive screenshots.",
                    json!({
                        "type":"object",
                        "properties":{"files":{"type":"array","minItems":1,"maxItems":8,"items":source}},
                        "required":["files"],"additionalProperties":false
                    }),
                )
            }
        };
        ToolSpec {
            name: name.into(),
            description: description.into(),
            input_schema,
        }
    }
    fn read_only(&self) -> bool {
        !matches!(self, Self::Share)
    }
    async fn call(&self, input: Value, ctx: &ToolCtx, cancel: CancellationToken) -> ToolOutput {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => ToolOutput::error("Cancelled"),
            result = self.run(input,ctx) => result.unwrap_or_else(|e|ToolOutput::error(e.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Message;
    use crate::tools::testing;

    #[tokio::test]
    async fn inspect_overwrite_reopen_and_deliver() {
        use axum::{
            body::Bytes,
            extract::Query,
            routing::{get, post},
            Json, Router,
        };
        use std::collections::HashMap;
        let store = Arc::new(Mutex::new(HashMap::new()));
        let writes = store.clone();
        let app = Router::new()
            .route(
                "/attachments",
                post(
                    move |Query(params): Query<HashMap<String, String>>, bytes: Bytes| async move {
                        let file = attachment::describe(params["name"].clone(), &bytes);
                        writes.lock().unwrap().insert(file.sha256.clone(), bytes);
                        Json(file)
                    },
                ),
            )
            .route(
                "/attachments/{id}",
                get(
                    move |axum::extract::Path(id): axum::extract::Path<String>| async move {
                        store.lock().unwrap()[&id].clone()
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (_, tokens) = watch::channel(pb::Tokens::default());
        let registry = Registry::default_set()
            .with_attachments(&url, tokens, true)
            .unwrap();
        let (_dir, mut ctx) = testing::ctx();
        ctx.attachments = registry.attachments.clone();
        let c = ctx.attachments.as_ref().unwrap();
        let path = ctx.workdir.join("same file");
        let png=STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
        std::fs::write(&path, &png).unwrap();
        let local = json!({"file_path":path});
        let out = registry
            .get("Read")
            .unwrap()
            .call(local.clone(), &ctx, CancellationToken::new())
            .await;
        assert!(!out.is_error, "{}", out.content);
        c.observe(&Event::ToolResult {
            call_id: "1".into(),
            name: "Read".into(),
            content: out.content,
            meta: out.meta,
            is_error: false,
        });
        for tool in ["ViewImage", "ShareFile"] {
            let item = json!({"file_path":path,"attachment_id":""});
            let input = if tool == "ShareFile" {
                json!({"files":[item]})
            } else {
                item
            };
            let out = registry
                .get(tool)
                .unwrap()
                .call(input, &ctx, CancellationToken::new())
                .await;
            assert!(!out.is_error, "{tool}: {}", out.content);
            assert_eq!(
                out.meta["attachments"][0]["sha256"],
                attachment::digest(&png)
            );
        }
        std::fs::write(&path, b"%PDF-1.7").unwrap();
        let id = attachment::digest(&png);
        Action::View
            .run(json!({"attachment_id":id}), &ctx)
            .await
            .unwrap();
        let shared = Action::Share
            .run(json!({"files":[local,{"attachment_id":id}]}), &ctx)
            .await
            .unwrap();
        let files = &shared.meta["attachments"];
        assert_eq!(files[0]["sha256"], attachment::digest(b"%PDF-1.7"));
        assert_eq!(files[1]["sha256"], id);
    }

    fn share_context() -> (tempfile::TempDir, ToolCtx, String) {
        let (dir, mut ctx) = testing::ctx();
        let (_, tokens) = watch::channel(pb::Tokens::default());
        ctx.attachments = Registry::default_set()
            .with_attachments("http://127.0.0.1:1", tokens, true)
            .unwrap()
            .attachments;
        let file = attachment::describe("sample.txt".into(), b"sample");
        let id = file.sha256.clone();
        ctx.attachments
            .as_ref()
            .unwrap()
            .observe(&Event::UserMessage {
                text: String::new(),
                via: None,
                attachments: vec![file],
            });
        (dir, ctx, id)
    }

    #[tokio::test]
    async fn share_accepts_empty_unused_path() {
        let (_dir, ctx, id) = share_context();
        for path in [json!(""), json!(" \t"), Value::Null] {
            let out = Action::Share
                .run(
                    json!({"files":[{"file_path":path,"attachment_id":id,"caption":""}]}),
                    &ctx,
                )
                .await
                .unwrap();
            assert_eq!(out.meta["attachments"][0]["sha256"], id);
            assert!(out.meta["attachments"][0].get("caption").is_none());
        }
    }

    #[tokio::test]
    async fn share_rejects_malformed_or_ambiguous_sources() {
        let (_dir, ctx, id) = share_context();
        for item in [
            json!({}),
            json!({"file_path":"", "attachment_id":" "}),
            json!({"file_path":"/other", "attachment_id":id}),
            json!({"file_path":false,"attachment_id":id}),
            json!({"caption":123,"attachment_id":id}),
            json!({"attachment_id":"unknown"}),
        ] {
            assert!(
                Action::Share
                    .run(json!({"files":[item]}), &ctx)
                    .await
                    .is_err(),
                "{item}"
            );
        }
    }

    #[tokio::test]
    async fn share_validates_the_whole_batch_before_upload() {
        let (_dir, ctx, id) = share_context();
        let path = ctx.workdir.join("local");
        std::fs::write(&path, "sample").unwrap();
        let out = Action::Share
            .call(
                json!({"files":[{"file_path":path},{"attachment_id":"unknown"}]}),
                &ctx,
                CancellationToken::new(),
            )
            .await;
        assert!(out.is_error && out.content.contains("Unknown attachment"));
        assert!(out.meta.is_null());
        for n in [0, 8, 9] {
            let files = vec![json!({"attachment_id":id}); n];
            assert_eq!(
                Action::Share
                    .run(json!({"files":files}), &ctx)
                    .await
                    .is_ok(),
                n == 8
            );
        }
    }

    #[tokio::test]
    async fn share_checks_decoded_caption_for_secrets() {
        let (_dir, mut ctx, id) = share_context();
        let value = "dummy\"quoted";
        ctx.secrets = crate::secrets::Secrets::channel(&[("TEST", value)]).1;
        assert!(Action::Share
            .run(
                json!({"files":[{"attachment_id":id,"caption":value}]}),
                &ctx
            )
            .await
            .is_err());
    }

    #[tokio::test]
    async fn retained_ids_survive_eviction_and_reshare_without_reading_a_path() {
        let (_, tokens) = watch::channel(pb::Tokens::default());
        let registry = Registry::default_set()
            .with_attachments("http://127.0.0.1:1", tokens, true)
            .unwrap();
        let (_dir, mut ctx) = testing::ctx();
        ctx.attachments = registry.attachments;
        let c = ctx.attachments.as_ref().unwrap();
        let mut msg = Message::user("compare");
        let mut first = String::new();
        for n in 0..13u8 {
            let file = attachment::describe("same.png".into(), &[n]);
            if n == 0 {
                first = file.sha256.clone()
            }
            c.observe(&Event::UserMessage {
                text: String::new(),
                via: None,
                attachments: vec![file.clone()],
            });
            if n >= 4 {
                c.cache
                    .lock()
                    .await
                    .push_back((file.sha256.clone(), ("image/png", "mock".into())))
            }
            msg.content.push(ContentBlock::Image { file, data: None });
        }
        let mut req = Request {
            model: "mock".into(),
            system: None,
            messages: vec![msg],
            tools: vec![],
            effort: None,
        };
        c.prepare(&mut req).await;
        let blocks = &req.messages[0].content;
        assert!(blocks[1..5]
            .iter()
            .all(|b| matches!(b, ContentBlock::Image { data: None, .. })));
        assert!(blocks[5..]
            .iter()
            .all(|b| matches!(b, ContentBlock::Image { data: Some(_), .. })));
        let out = Action::Share
            .run(
                json!({"files":[{"attachment_id":first,"caption":"Before"}]}),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(out.meta["attachments"][0]["sha256"], first);
        assert_eq!(out.meta["attachments"][0]["caption"], "Before");
        assert!(Action::List
            .run(json!({}), &ctx)
            .await
            .unwrap()
            .content
            .contains(&first));
        assert!(Action::Share
            .run(
                json!({"files":[{"attachment_id":first,"file_path":"/other"}]}),
                &ctx
            )
            .await
            .is_err());
    }
}
