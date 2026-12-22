//! Arabic/English text pipeline: contextual shaping, bidi resolution, and
//! line breaking via `cosmic-text` (HarfBuzz-equivalent shaping through swash).
//! A high-quality Arabic font (Noto Naskh Arabic) is bundled; system fonts are
//! used as a Fontconfig fallback.

use std::sync::Arc;

use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache};

/// Bundled Arabic font (SIL OFL 1.1; see assets/OFL.txt).
pub const ARABIC_FONT: &[u8] = include_bytes!("../assets/NotoNaskhArabic.ttf");
pub const ARABIC_FAMILY: &str = "Noto Naskh Arabic";

/// A font system with only the bundled font — deterministic for golden tests.
pub fn bundled_font_system() -> FontSystem {
    FontSystem::new_with_fonts([cosmic_text::fontdb::Source::Binary(Arc::new(ARABIC_FONT.to_vec()))])
}

/// A font system for the UI: system fonts (Fontconfig fallback) plus the
/// bundled Arabic font so Arabic renders even on systems without Arabic fonts.
pub fn font_system() -> FontSystem {
    let mut fs = FontSystem::new();
    fs.db_mut().load_font_source(cosmic_text::fontdb::Source::Binary(Arc::new(ARABIC_FONT.to_vec())));
    fs
}

/// Shape and lay out `text` at `font_size`, wrapping at `width`. Arabic is
/// shaped with full bidi resolution; the resulting glyphs are in visual order.
pub fn shape_text(fs: &mut FontSystem, text: &str, font_size: f32, width: f32) -> Buffer {
    let metrics = Metrics::new(font_size, font_size * 1.4);
    let mut buffer = Buffer::new(fs, metrics);
    buffer.set_size(fs, Some(width), None);
    let attrs = Attrs::new().family(Family::Name(ARABIC_FAMILY));
    buffer.set_text(fs, text, &attrs, Shaping::Advanced);
    buffer.shape_until_scroll(fs, false);
    buffer
}

/// Render a shaped buffer to an RGBA8 image (black text on white). Used by the
/// UI preview and the RTL golden-image test.
pub fn render_rgba(fs: &mut FontSystem, buffer: &Buffer, width: u32, height: u32) -> Vec<u8> {
    let mut pixels = vec![255u8; (width * height * 4) as usize];
    let mut cache = SwashCache::new();
    for run in buffer.layout_runs() {
        for glyph in run.glyphs.iter() {
            let phys = glyph.physical((0.0, 0.0), 1.0);
            cache.with_pixels(fs, phys.cache_key, Color::rgba(0, 0, 0, 255), |x, y, color| {
                let px = phys.x + x;
                let py = run.line_y as i32 + phys.y + y;
                if px >= 0 && py >= 0 && (px as u32) < width && (py as u32) < height {
                    let idx = ((py as u32 * width + px as u32) * 4) as usize;
                    let inv = 255u8.saturating_sub(color.a());
                    pixels[idx] = inv;
                    pixels[idx + 1] = inv;
                    pixels[idx + 2] = inv;
                    pixels[idx + 3] = 255;
                }
            });
        }
    }
    pixels
}

/// Number of shaped glyphs in the buffer (contextual shaping joins Arabic
/// letters, so this is typically fewer than the character count).
pub fn glyph_count(buffer: &Buffer) -> usize {
    buffer.layout_runs().map(|r| r.glyphs.len()).sum()
}

/// Whether the first line resolves to right-to-left (odd bidi level).
pub fn first_line_is_rtl(buffer: &Buffer) -> bool {
    buffer
        .layout_runs()
        .next()
        .and_then(|r| r.glyphs.first())
        .map(|g| g.level.is_rtl())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arabic_is_shaped_and_rtl() {
        let mut fs = bundled_font_system();
        let text = "مرحبا بالعالم";
        let buffer = shape_text(&mut fs, text, 32.0, 600.0);
        assert!(first_line_is_rtl(&buffer), "Arabic must resolve RTL");
        let glyphs = glyph_count(&buffer);
        assert!(glyphs > 0);
        // Contextual shaping (joined letter forms) is verified visually by the
        // RTL golden-image test; here we confirm bidi resolution and that the
        // text shaped into glyphs at all.
        assert!(glyphs <= text.chars().count());
    }

    #[test]
    fn english_is_ltr() {
        let mut fs = bundled_font_system();
        let buffer = shape_text(&mut fs, "Hello world", 32.0, 600.0);
        assert!(!first_line_is_rtl(&buffer));
        assert!(glyph_count(&buffer) > 0);
    }

    #[test]
    fn renders_nonempty_image() {
        let mut fs = bundled_font_system();
        let buffer = shape_text(&mut fs, "مرحبا", 32.0, 400.0);
        let pixels = render_rgba(&mut fs, &buffer, 400, 80);
        // Some pixel must be darker than white (a rendered glyph).
        assert!(pixels.chunks(4).any(|p| p[0] < 255));
    }
}
