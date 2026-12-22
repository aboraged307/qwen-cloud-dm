//! Queue policy above `gosh-dl`: disk-space preflight, retry classification,
//! time-window scheduling, adaptive concurrency, and checksum selection.
//!
//! These are pure functions/structs so they can be verified without network
//! access; [`crate::manager::DownloadManager`] wires them to the engine.

use std::time::Duration;

use gosh_dl::protocol::ExpectedChecksum;
use qdm_cloud::CloudError;
use qdm_core::ContentHash;

/// Safety margin reserved when the remote size is unknown.
pub const UNKNOWN_SIZE_MARGIN: u64 = 64 * 1024 * 1024;
/// Files above this size get a periodic space re-check during download.
pub const RECHECK_THRESHOLD: u64 = 256 * 1024 * 1024;
/// Per-provider-account connection cap.
pub const MAX_CONNECTIONS_PER_ACCOUNT: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyError {
    InsufficientSpace { needed: u64, available: u64 },
}

/// Disk-space preflight. `needed` is the remote size, or the safety margin
/// when the size is unknown.
pub fn preflight(needed: Option<u64>, available: u64, margin: u64) -> Result<(), PolicyError> {
    let needed = needed.unwrap_or(margin);
    if needed > available {
        Err(PolicyError::InsufficientSpace { needed, available })
    } else {
        Ok(())
    }
}

/// What the queue should do with a failed task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryAction {
    /// Exponential backoff, then retry (consumes a retry).
    Backoff(Duration),
    /// Pause until `Retry-After` elapses; does NOT consume a retry.
    PauseUntil(Duration),
    /// Immediate, permanent failure.
    Fail,
    /// Pause for reauthentication; do not schedule.
    PauseAuth,
}

/// Exponential backoff capped at 60s.
pub fn backoff(attempt: u32) -> Duration {
    let secs = 1u64.checked_shl(attempt.min(6)).unwrap_or(60).min(60);
    Duration::from_secs(secs)
}

pub fn classify(err: &CloudError, attempt: u32) -> RetryAction {
    match err {
        CloudError::RateLimited { retry_after } => RetryAction::PauseUntil(*retry_after),
        CloudError::TransientNetwork(_) => RetryAction::Backoff(backoff(attempt)),
        CloudError::Auth(_) => RetryAction::PauseAuth,
        CloudError::NotFound(_) | CloudError::Permanent(_) | CloudError::CredentialStore(_) => RetryAction::Fail,
    }
}

/// An allowed download window expressed in whole hours `[start, end)`.
/// `start > end` denotes an overnight window (e.g. 22..6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeWindow {
    pub start_hour: u8,
    pub end_hour: u8,
}

impl TimeWindow {
    pub fn contains(&self, hour: u8) -> bool {
        if self.start_hour <= self.end_hour {
            hour >= self.start_hour && hour < self.end_hour
        } else {
            hour >= self.start_hour || hour < self.end_hour
        }
    }
}

/// Empty windows means "always allowed".
pub fn in_window(hour: u8, windows: &[TimeWindow]) -> bool {
    windows.is_empty() || windows.iter().any(|w| w.contains(hour))
}

/// Adaptive concurrency: start at one connection, increase only while
/// throughput improves, never exceeding the per-account cap.
#[derive(Debug, Clone)]
pub struct AdaptiveController {
    current: usize,
    cap: usize,
    last_throughput: f64,
}

impl AdaptiveController {
    pub fn new(cap: usize) -> Self {
        Self { current: 1, cap: cap.max(1), last_throughput: 0.0 }
    }

    pub fn current(&self) -> usize {
        self.current
    }

    /// Feed the latest measured throughput (bytes/sec). Returns the connection
    /// count to use next.
    pub fn observe(&mut self, throughput: f64) -> usize {
        if throughput > self.last_throughput && self.current < self.cap {
            self.current += 1;
        } else if throughput < self.last_throughput && self.current > 1 {
            self.current -= 1;
        }
        self.last_throughput = throughput;
        self.current
    }
}

/// Map a provider content hash to a gosh-dl checksum expectation. gosh-dl
/// verifies MD5 and SHA-256; other provider hashes (QuickXor, Dropbox
/// content_hash) fall back to a locally computed SHA-256.
pub fn expected_checksum(hash: &ContentHash) -> Option<ExpectedChecksum> {
    match hash {
        ContentHash::Md5(v) => Some(ExpectedChecksum::md5(v.clone())),
        ContentHash::Sha256(v) => Some(ExpectedChecksum::sha256(v.clone())),
        ContentHash::QuickXor(_) | ContentHash::DropboxContentHash(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_rejects_when_space_short() {
        assert!(preflight(Some(1000), 500, 0).is_err());
        assert!(preflight(Some(1000), 1000, 0).is_ok());
        // Unknown size reserves the margin.
        assert!(preflight(None, 100, 200).is_err());
        assert!(preflight(None, 300, 200).is_ok());
    }

    #[test]
    fn rate_limit_pauses_without_consuming_retry() {
        let err = CloudError::RateLimited { retry_after: Duration::from_secs(120) };
        assert_eq!(classify(&err, 0), RetryAction::PauseUntil(Duration::from_secs(120)));
        // Same action regardless of attempt count: no retry consumed.
        assert_eq!(classify(&err, 5), RetryAction::PauseUntil(Duration::from_secs(120)));
    }

    #[test]
    fn transient_backs_off_permanent_fails_auth_pauses() {
        assert!(matches!(classify(&CloudError::TransientNetwork("x".into()), 0), RetryAction::Backoff(_)));
        assert_eq!(classify(&CloudError::Permanent("x".into()), 0), RetryAction::Fail);
        assert_eq!(classify(&CloudError::Auth("x".into()), 0), RetryAction::PauseAuth);
    }

    #[test]
    fn backoff_is_exponential_and_capped() {
        assert_eq!(backoff(0), Duration::from_secs(1));
        assert_eq!(backoff(1), Duration::from_secs(2));
        assert_eq!(backoff(2), Duration::from_secs(4));
        assert_eq!(backoff(20), Duration::from_secs(60));
    }

    #[test]
    fn time_windows_including_overnight() {
        let day = TimeWindow { start_hour: 9, end_hour: 17 };
        assert!(in_window(10, &[day]));
        assert!(!in_window(17, &[day]));
        assert!(!in_window(8, &[day]));
        let night = TimeWindow { start_hour: 22, end_hour: 6 };
        assert!(in_window(23, &[night]));
        assert!(in_window(2, &[night]));
        assert!(!in_window(12, &[night]));
        assert!(in_window(12, &[])); // empty = always
    }

    #[test]
    fn adaptive_concurrency_rises_only_while_improving_and_caps() {
        let mut c = AdaptiveController::new(4);
        assert_eq!(c.current(), 1);
        assert_eq!(c.observe(100.0), 2); // improving
        assert_eq!(c.observe(200.0), 3); // improving
        assert_eq!(c.observe(300.0), 4); // improving, hits cap
        assert_eq!(c.observe(400.0), 4); // still improving but capped
        assert_eq!(c.observe(50.0), 3); // worse -> back off
    }

    #[test]
    fn checksum_mapping() {
        assert!(expected_checksum(&ContentHash::Md5("abc".into())).is_some());
        assert!(expected_checksum(&ContentHash::Sha256("abc".into())).is_some());
        assert!(expected_checksum(&ContentHash::QuickXor("abc".into())).is_none());
        assert!(expected_checksum(&ContentHash::DropboxContentHash("abc".into())).is_none());
    }
}
