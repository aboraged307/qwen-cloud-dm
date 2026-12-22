//! Previews without a browser: image thumbnails via the `image` crate and
//! text extraction for text documents.

use image::{DynamicImage, GenericImageView};

use crate::detect::{detect, MediaKind};

/// Decode an image and downscale it to fit within `max_dim` (preserving aspect
/// ratio). Returns `None` if the bytes are not a decodable image.
pub fn image_thumbnail(bytes: &[u8], max_dim: u32) -> Option<DynamicImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = img.dimensions();
    if w <= max_dim && h <= max_dim {
        Some(img)
    } else {
        Some(img.thumbnail(max_dim, max_dim))
    }
}

/// Extract preview text from a text document. PDFs and other binary documents
/// are not rasterised here (no embedded browser); they return `None` and the
/// UI shows a document placeholder.
pub fn extract_text(bytes: &[u8]) -> Option<String> {
    match detect(bytes) {
        MediaKind::Text => std::str::from_utf8(bytes).ok().map(|s| s.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_text_document() {
        let text = "Hello\nمرحبا";
        assert_eq!(extract_text(text.as_bytes()).as_deref(), Some(text));
        assert!(extract_text(b"%PDF-1.7").is_none());
    }

    #[test]
    fn thumbnail_downscales() {
        let img = DynamicImage::new_rgb8(64, 32);
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let thumb = image_thumbnail(&png, 16).expect("decode png");
        let (w, h) = thumb.dimensions();
        assert!(w <= 16 && h <= 16);
    }
}
