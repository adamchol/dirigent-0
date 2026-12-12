//! Immutable originals; filenames and captions belong to references, not objects.
use image::{ImageDecoder, ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Cursor;

pub const IMAGE_LIMIT: usize = 10 << 20;
pub const FILE_LIMIT: usize = 100 << 20;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub sha256: String,
    pub name: String,
    pub size: usize,
    pub media_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn valid(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub fn format(bytes: &[u8]) -> Option<ImageFormat> {
    image::guess_format(bytes)
        .ok()
        .filter(|f| matches!(f, ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP))
}

fn decode(bytes: &[u8]) -> Option<(ImageFormat, image::DynamicImage)> {
    if bytes.len() > IMAGE_LIMIT {
        return None;
    }
    let f = format(bytes)?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), f);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 << 20);
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if w.checked_mul(h)? > 32_000_000 || decoder.total_bytes() > 256 << 20 {
        return None;
    }
    match f {
        ImageFormat::Png
            if image::codecs::png::PngDecoder::new(Cursor::new(bytes))
                .ok()?
                .is_apng()
                .ok()? =>
        {
            return None
        }
        ImageFormat::WebP
            if image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
                .ok()?
                .has_animation() =>
        {
            return None
        }
        _ => {}
    }
    let orientation = decoder.orientation().ok()?;
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    Some((f, img))
}

/// A disposable chat preview. Never pass through uploaded bytes as active web content.
pub fn thumbnail(bytes: &[u8]) -> Option<Vec<u8>> {
    let (_, mut img) = decode(bytes)?;
    if img.width().max(img.height()) > 800 {
        img = img.thumbnail(800, 800);
    }
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

pub fn describe(name: String, bytes: &[u8]) -> Attachment {
    let image = decode(bytes);
    Attachment {
        sha256: digest(bytes),
        name,
        size: bytes.len(),
        caption: None,
        media_type: image
            .as_ref()
            .map_or("application/octet-stream", |(f, _)| f.to_mime_type())
            .into(),
        width: image.as_ref().map(|(_, i)| i.width()),
        height: image.as_ref().map(|(_, i)| i.height()),
    }
}

/// Encode fresh pixels (no EXIF). Bound even noisy screenshots so eight fit in one request.
pub fn visual(bytes: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    let (_, mut img) = decode(bytes)?;
    if img.width().max(img.height()) > 1568 {
        img = img.thumbnail(1568, 1568)
    }
    let mut data = Cursor::new(Vec::new());
    img.write_to(&mut data, ImageFormat::Png).ok()?;
    if data.position() <= 1_500_000 {
        return Some(("image/png", data.into_inner()));
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 88)
        .encode_image(&img.to_rgb8())
        .ok()?;
    if jpeg.len() > 1_500_000 {
        jpeg.clear();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
            .encode_image(&img.thumbnail(1024, 1024).to_rgb8())
            .ok()?;
    }
    Some(("image/jpeg", jpeg))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn originals_are_not_named_or_decoded_by_extension() {
        let mut buf = Cursor::new(vec![]);
        image::DynamicImage::new_rgb8(5, 7)
            .write_to(&mut buf, ImageFormat::Png)
            .unwrap();
        let a = describe("a.pdf".into(), buf.get_ref());
        assert!(valid(&a.sha256));
        assert_eq!(a.width, Some(5));
        assert_eq!(a.media_type, "image/png");
        assert_eq!(a.sha256, describe("b".into(), buf.get_ref()).sha256);
        assert!(visual(buf.get_ref()).is_some());
        assert!(describe("a.png".into(), b"<svg/>").width.is_none());
        assert!(!valid(&"/".repeat(64)));
    }
}
