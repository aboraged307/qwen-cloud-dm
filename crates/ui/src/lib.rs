//! Native UI (egui + cosmic-text), i18n catalogues (ar/en), font loading.
//! Isolated behind a renderer trait so the backend can be swapped.

pub mod i18n;
pub mod renderer;
pub mod text;

pub use i18n::{detect_locale, I18n, Locale};
pub use renderer::{AppState, EguiRenderer, UiRenderer};
