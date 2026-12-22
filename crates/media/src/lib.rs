//! Format detection (magic bytes), preview, and the `MediaPlayer` trait.
//! Engine decision: see docs/media-decision.md (alhazen-core).

pub mod detect;
pub mod player;
pub mod preview;

pub use detect::{detect, MediaKind};
pub use player::{AlhazenPlayer, MediaError, MediaPlayer, PlaybackState};
