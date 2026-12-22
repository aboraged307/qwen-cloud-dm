//! Format detection by magic bytes, never by file extension.

/// Broad media category used to choose a preview/playback path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
    Audio,
    Document,
    Text,
    Unknown,
}

/// Detect the media kind from the leading bytes of a file.
pub fn detect(bytes: &[u8]) -> MediaKind {
    if let Some(kind) = infer::get(bytes) {
        let mime = kind.mime_type();
        if mime.starts_with("image/") {
            return MediaKind::Image;
        }
        if mime.starts_with("video/") {
            return MediaKind::Video;
        }
        if mime.starts_with("audio/") {
            return MediaKind::Audio;
        }
        if mime == "application/pdf" {
            return MediaKind::Document;
        }
        // Other recognised binary formats fall through to Unknown.
        return MediaKind::Unknown;
    }
    // No magic signature: treat valid UTF-8 text as a text document.
    if std::str::from_utf8(bytes).is_ok() {
        MediaKind::Text
    } else {
        MediaKind::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_png_by_magic() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(detect(&png), MediaKind::Image);
    }

    #[test]
    fn detects_wav_by_magic() {
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&[0, 0, 0, 0]);
        wav.extend_from_slice(b"WAVE");
        assert_eq!(detect(&wav), MediaKind::Audio);
    }

    #[test]
    fn detects_pdf_by_magic() {
        assert_eq!(detect(b"%PDF-1.7\n"), MediaKind::Document);
    }

    #[test]
    fn detects_plain_text() {
        assert_eq!(detect(b"Hello, world!\n"), MediaKind::Text);
        assert_eq!(detect("مرحبا بالعالم".as_bytes()), MediaKind::Text);
    }

    #[test]
    fn extension_is_ignored() {
        // PNG magic bytes even though we pretend nothing about the name.
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(detect(&png), MediaKind::Image);
        // Random binary is not text.
        assert_eq!(detect(&[0xFF, 0xFE, 0x00, 0x01]), MediaKind::Unknown);
    }
}
