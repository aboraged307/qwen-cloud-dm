//! One-off generator for the RTL golden-image fixture. Run with:
//!   cargo run -p qdm-ui --example gen_golden
//! It renders Arabic text with the bundled font and writes the reference PNG
//! consumed by tests/rtl_golden.rs.

use qdm_ui::text::{bundled_font_system, glyph_count, render_rgba, shape_text};

fn main() {
    let mut fs = bundled_font_system();
    let text = "مرحبا بالعالم";
    let buffer = shape_text(&mut fs, text, 32.0, 600.0);
    eprintln!("chars={} glyphs={}", text.chars().count(), glyph_count(&buffer));
    let pixels = render_rgba(&mut fs, &buffer, 600, 80);
    let img = image::RgbaImage::from_raw(600, 80, pixels).expect("image");
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rtl_golden.png");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    img.save(&path).unwrap();
    println!("wrote {}", path.display());
}
