//! The control plane alone addresses objects. Neither endpoint accepts an object key.
use crate::{authenticated_player, not_found, owned, Caller, Control, Failed};
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use dirigent_protocol::attachment::{self, Attachment, FILE_LIMIT, IMAGE_LIMIT};
use futures::TryStreamExt;
use object_store::{aws::AmazonS3Builder, path::Path as Key, ObjectStore};
use uuid::Uuid;

pub struct Storage {
    objects: Box<dyn ObjectStore>,
    // Bound simultaneous buffering and decoding, and drain writes before pruning.
    uploads: tokio::sync::Semaphore,
}
const SLOTS: u32 = 2;
impl Storage {
    pub fn configured() -> Option<Self> {
        let var = std::env::var;
        let mut endpoint = var("DIRIGENT_ATTACHMENTS_ENDPOINT").ok()?;
        if !endpoint.contains("://") {
            endpoint = format!("https://{endpoint}");
        }
        let s3 = AmazonS3Builder::new()
            .with_allow_http(endpoint.starts_with("http://"))
            .with_endpoint(endpoint)
            .with_bucket_name(var("DIRIGENT_ATTACHMENTS_BUCKET").expect("attachments bucket"))
            .with_region(var("DIRIGENT_ATTACHMENTS_REGION").unwrap_or_else(|_| "us-east-1".into()))
            .with_access_key_id(
                var("DIRIGENT_ATTACHMENTS_ACCESS_KEY").expect("attachments access key"),
            )
            .with_secret_access_key(
                var("DIRIGENT_ATTACHMENTS_SECRET_KEY").expect("attachments secret key"),
            )
            .build()
            .expect("attachments S3 configuration");
        Some(Self {
            objects: Box::new(s3),
            uploads: tokio::sync::Semaphore::new(SLOTS as usize),
        })
    }
    async fn save(&self, id: Uuid, file: &Attachment, data: Bytes) -> Result<(), Failed> {
        let key = key(id, &file.sha256)?;
        match self.objects.head(&key).await {
            Ok(_) => Ok(()),
            Err(object_store::Error::NotFound { .. }) => self
                .objects
                .put(&key, data.into())
                .await
                .map(|_| ())
                .map_err(|_| unavailable()),
            Err(_) => Err(unavailable()),
        }
    }
    pub async fn forget(&self, id: Uuid) -> anyhow::Result<()> {
        let _drain = self.uploads.acquire_many(SLOTS).await?;
        let prefix = Key::from(format!("attachments/{id}/sha256"));
        let mut all = self.objects.list(Some(&prefix));
        while let Some(file) = all.try_next().await? {
            self.objects.delete(&file.location).await?;
        }
        Ok(())
    }
}
fn key(id: Uuid, hash: &str) -> Result<Key, Failed> {
    if !attachment::valid(hash) {
        return Err(not_found());
    }
    Ok(Key::from(format!("attachments/{id}/sha256/{hash}")))
}
fn unavailable() -> Failed {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "Attachment storage unavailable".into(),
    )
}
fn storage(c: &Control) -> Result<&Storage, Failed> {
    c.pruner
        .and_then(|p| p.attachments.as_ref())
        .ok_or_else(unavailable)
}
async fn player(c: &Control, h: &HeaderMap) -> Result<Uuid, Failed> {
    let subject = authenticated_player(c, h)?;
    c.attached
        .lock()
        .await
        .iter()
        .find_map(|(id, a)| (a.subject == subject).then_some(*id))
        .ok_or_else(not_found)
}
#[derive(serde::Deserialize)]
pub struct Upload {
    name: String,
    #[serde(default)]
    inspect: bool,
}
async fn upload(
    store: &Storage,
    id: Uuid,
    input: Upload,
    body: Body,
    image: bool,
) -> Result<Json<Attachment>, Failed> {
    let name = input.name;
    if name.is_empty()
        || name.len() > 255
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid filename".into()));
    }
    let limit = if image { IMAGE_LIMIT } else { FILE_LIMIT };
    let data = tokio::time::timeout(std::time::Duration::from_secs(90), to_bytes(body, limit))
        .await
        .map_err(|_| (StatusCode::REQUEST_TIMEOUT, "Upload timed out".into()))?
        .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "File too large".into()))?;
    let raw = data.clone();
    let file = tokio::task::spawn_blocking(move || attachment::describe(name, &raw))
        .await
        .map_err(|_| unavailable())?;
    if image && file.width.is_none() {
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected a still PNG, JPEG or WebP up to 32 megapixels".into(),
        ));
    }
    store.save(id, &file, data).await?;
    Ok(Json(file))
}
pub async fn user_upload(
    State(c): State<&'static Control>,
    Caller(who): Caller,
    Path(id): Path<Uuid>,
    Query(input): Query<Upload>,
    body: Body,
) -> Result<Json<Attachment>, Failed> {
    let s = storage(c)?;
    let _slot = s.uploads.acquire().await.unwrap();
    owned(c, id, &who).await?;
    upload(s, id, input, body, true).await
}
pub async fn player_upload(
    State(c): State<&'static Control>,
    h: HeaderMap,
    Query(input): Query<Upload>,
    body: Body,
) -> Result<Json<Attachment>, Failed> {
    let s = storage(c)?;
    let _slot = s.uploads.acquire().await.unwrap();
    let inspect = input.inspect;
    upload(s, player(c, &h).await?, input, body, inspect).await
}
async fn download(c: &Control, id: Uuid, hash: String, image: bool) -> Result<Response, Failed> {
    let object = storage(c)?
        .objects
        .get(&key(id, &hash)?)
        .await
        .map_err(|e| match e {
            object_store::Error::NotFound { .. } => not_found(),
            _ => unavailable(),
        })?;
    if image && object.meta.size > IMAGE_LIMIT as u64 {
        return Err(not_found());
    }
    Ok((
        [
            ("content-disposition", "attachment"),
            ("content-type", "application/octet-stream"),
            ("x-content-type-options", "nosniff"),
            ("cache-control", "private, no-store"),
            ("content-security-policy", "default-src 'none'; sandbox"),
        ],
        Body::from_stream(object.into_stream()),
    )
        .into_response())
}
#[derive(serde::Deserialize)]
pub struct Preview {
    #[serde(default)]
    thumbnail: bool,
}

pub async fn user_get(
    State(c): State<&'static Control>,
    Caller(who): Caller,
    Path((id, hash)): Path<(Uuid, String)>,
    Query(preview): Query<Preview>,
) -> Result<Response, Failed> {
    let _ = crate::get_session(State(c), Caller(who), Path(id)).await?;
    if !preview.thumbnail {
        return download(c, id, hash, false).await;
    }
    let slot = storage(c)?.uploads.acquire().await.unwrap();
    let original = download(c, id, hash, true).await?;
    let data = to_bytes(original.into_body(), IMAGE_LIMIT)
        .await
        .map_err(|_| unavailable())?;
    let png = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        attachment::thumbnail(&data)
    })
    .await
    .map_err(|_| unavailable())?
    .ok_or_else(not_found)?;
    Ok((
        [
            ("content-type", "image/png"),
            ("cache-control", "private, no-store"),
            ("x-content-type-options", "nosniff"),
        ],
        png,
    )
        .into_response())
}
pub async fn player_get(
    State(c): State<&'static Control>,
    h: HeaderMap,
    Path(hash): Path<String>,
) -> Result<Response, Failed> {
    download(c, player(c, &h).await?, hash, true).await
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn scoped_objects_and_cleanup() {
        let s = Storage {
            objects: Box::new(object_store::memory::InMemory::new()),
            uploads: tokio::sync::Semaphore::new(SLOTS as usize),
        };
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let put = |id, image| {
            upload(
                &s,
                id,
                Upload {
                    name: "test.pdf".into(),
                    inspect: false,
                },
                Body::from("pdf"),
                image,
            )
        };
        assert!(put(a, true).await.is_err());
        let f = put(a, false).await.unwrap().0;
        assert!(s.objects.head(&key(b, &f.sha256).unwrap()).await.is_err());
        let _ = put(b, false).await.unwrap();
        s.forget(a).await.unwrap();
        assert!(s.objects.head(&key(a, &f.sha256).unwrap()).await.is_err());
        assert!(s.objects.head(&key(b, &f.sha256).unwrap()).await.is_ok());
        assert!(key(a, "../b").is_err());
    }
}
