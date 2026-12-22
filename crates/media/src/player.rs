//! Playback abstraction. Only `open`, `play`, `pause`, `seek`, `stop` (plus
//! read-only state) are exposed so the engine can be swapped. The default
//! engine is `alhazen-core` (see docs/media-decision.md); `stop` is
//! pause-then-drop because alhazen has no explicit stop.

use std::time::Duration;

use alhazen_core::{Player, PlayerConfig, PlayerState, Source};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Idle,
    Loading,
    Buffering,
    Playing,
    Paused,
    Ended,
    Error,
}

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("media engine error: {0}")]
    Engine(String),
    #[error("no media open")]
    NotOpen,
}

pub trait MediaPlayer: Send {
    fn open(&mut self, source: &str) -> Result<(), MediaError>;
    fn play(&mut self);
    fn pause(&mut self);
    fn seek(&mut self, position: Duration);
    fn stop(&mut self);
    fn state(&self) -> PlaybackState;
    fn position(&self) -> Duration;
    fn duration(&self) -> Option<Duration>;
}

/// `MediaPlayer` backed by alhazen-core.
pub struct AlhazenPlayer {
    inner: Option<Player>,
}

impl AlhazenPlayer {
    pub fn new() -> Self {
        Self { inner: None }
    }
}

impl Default for AlhazenPlayer {
    fn default() -> Self {
        Self::new()
    }
}

fn map_state(state: PlayerState) -> PlaybackState {
    match state {
        PlayerState::Loading => PlaybackState::Loading,
        PlayerState::Buffering => PlaybackState::Buffering,
        PlayerState::Playing => PlaybackState::Playing,
        PlayerState::Paused => PlaybackState::Paused,
        PlayerState::Ended => PlaybackState::Ended,
        PlayerState::Error(_) => PlaybackState::Error,
    }
}

impl MediaPlayer for AlhazenPlayer {
    fn open(&mut self, source: &str) -> Result<(), MediaError> {
        let source = Source::parse(source).map_err(|e| MediaError::Engine(e.to_string()))?;
        let config = PlayerConfig { autoplay: false, ..PlayerConfig::default() };
        let player = Player::open(source, config).map_err(|e| MediaError::Engine(e.to_string()))?;
        self.inner = Some(player);
        Ok(())
    }

    fn play(&mut self) {
        if let Some(p) = &self.inner {
            p.play();
        }
    }

    fn pause(&mut self) {
        if let Some(p) = &self.inner {
            p.pause();
        }
    }

    fn seek(&mut self, position: Duration) {
        if let Some(p) = &self.inner {
            p.seek(position);
        }
    }

    fn stop(&mut self) {
        if let Some(p) = &self.inner {
            p.pause();
        }
        // Dropping the player tears down decode/audio threads.
        self.inner = None;
    }

    fn state(&self) -> PlaybackState {
        match &self.inner {
            Some(p) => map_state(p.state()),
            None => PlaybackState::Idle,
        }
    }

    fn position(&self) -> Duration {
        self.inner.as_ref().map(|p| p.position()).unwrap_or_default()
    }

    fn duration(&self) -> Option<Duration> {
        self.inner.as_ref().and_then(|p| p.duration())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal valid WAV (PCM, 8 kHz mono, 16-bit, a few silent samples).
    fn silent_wav() -> Vec<u8> {
        let samples: Vec<i16> = vec![0; 800];
        let data_len = (samples.len() * 2) as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&8000u32.to_le_bytes());
        out.extend_from_slice(&16000u32.to_le_bytes()); // byte rate
        out.extend_from_slice(&2u16.to_le_bytes()); // block align
        out.extend_from_slice(&16u16.to_le_bytes()); // bits
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    #[test]
    fn state_machine_open_pause_stop() {
        let dir = std::env::temp_dir().join(format!("qdm-media-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.wav");
        std::fs::write(&path, silent_wav()).unwrap();

        let mut player = AlhazenPlayer::new();
        assert_eq!(player.state(), PlaybackState::Idle);
        player.open(path.to_str().unwrap()).expect("open WAV");
        assert_ne!(player.state(), PlaybackState::Idle);
        player.pause();
        assert_eq!(player.state(), PlaybackState::Paused);
        player.seek(Duration::from_millis(10));
        player.stop();
        assert_eq!(player.state(), PlaybackState::Idle);

        std::fs::remove_dir_all(&dir).ok();
    }
}
