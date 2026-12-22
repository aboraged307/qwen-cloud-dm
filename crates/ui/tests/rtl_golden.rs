//! Phase 4 verification: a golden-image test for RTL text layout. Arabic text
//! is shaped with the bundled font (contextual joining + bidi) and rasterised;
//! the result must match the committed reference image pixel-for-pixel.

use qdm_ui::text::{bundled_font_system, first_line_is_rtl, render_rgba, shape_text};

const WIDTH: u32 = 600;
const HEIGHT: u32 = 80;
const TEXT: &str = "مرحبا بالعالم";

#[test]
fn rtl_layout_matches_golden_image() {
    let mut fs = bundled_font_system();
    let buffer = shape_text(&mut fs, TEXT, 32.0, WIDTH as f32);
    assert!(first_line_is_rtl(&buffer), "Arabic must resolve RTL");
    let rendered = render_rgba(&mut fs, &buffer, WIDTH, HEIGHT);

    let golden_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rtl_golden.png");
    let golden = image::open(&golden_path)
        .unwrap_or_else(|e| panic!("missing golden fixture (run `cargo run -p qdm-ui --example gen_golden`): {e}"))
        .to_rgba8();
    assert_eq!(golden.width(), WIDTH);
    assert_eq!(golden.height(), HEIGHT);
    assert_eq!(rendered.as_slice(), golden.as_raw(), "RTL rendering differs from the golden image");
}
