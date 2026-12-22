//! Queue scheduling above the engine: rate-limit pauses that honour
//! `Retry-After` without consuming a retry, time-window scheduling, and
//! disk-full handling that keeps tasks resumable.
//!
//! A [`Clock`] seam makes the timing deterministic in tests (a simulated
//! `Retry-After: 120` is verified against a fake clock rather than a real
//! 120-second wait).

use chrono::{DateTime, Duration, Timelike, Utc};

use qdm_cloud::CloudError;
use qdm_core::{DownloadState, PauseReason};

use crate::policy::{self, RetryAction, TimeWindow};

pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

impl<T: Clock> Clock for &T {
    fn now(&self) -> DateTime<Utc> {
        (**self).now()
    }
}

pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// A controllable clock for tests.
pub struct FakeClock(std::sync::Mutex<DateTime<Utc>>);
impl FakeClock {
    pub fn new(start: DateTime<Utc>) -> Self {
        Self(std::sync::Mutex::new(start))
    }
    pub fn advance(&self, d: Duration) {
        let mut g = self.0.lock().unwrap();
        *g = *g + d;
    }
}
impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

/// Per-task scheduling state tracked above the engine.
#[derive(Debug, Clone)]
pub struct ScheduledTask {
    pub id: String,
    pub state: DownloadState,
    pub retries: u32,
    pub paused_until: Option<DateTime<Utc>>,
}

impl ScheduledTask {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into(), state: DownloadState::Queued, retries: 0, paused_until: None }
    }
}

pub struct Scheduler<C: Clock> {
    clock: C,
    windows: Vec<TimeWindow>,
    max_retries: u32,
}

impl<C: Clock> Scheduler<C> {
    pub fn new(clock: C, windows: Vec<TimeWindow>, max_retries: u32) -> Self {
        Self { clock, windows, max_retries }
    }

    pub fn now(&self) -> DateTime<Utc> {
        self.clock.now()
    }

    /// Apply a failure classification. A `RateLimited` error pauses until
    /// `Retry-After` elapses and does NOT consume a retry; transient errors
    /// back off and consume a retry; permanent errors fail; auth errors pause.
    pub fn on_error(&self, task: &mut ScheduledTask, err: &CloudError) {
        let now = self.clock.now();
        match policy::classify(err, task.retries) {
            RetryAction::PauseUntil(d) => {
                task.paused_until = Some(now + Duration::from_std(d).unwrap());
                task.state = DownloadState::Paused { reason: PauseReason::RateLimited };
                // No retry consumed.
            }
            RetryAction::Backoff(d) => {
                task.retries += 1;
                if task.retries > self.max_retries {
                    task.state = DownloadState::Failed { message: err.to_string(), permanent: true };
                    task.paused_until = None;
                } else {
                    task.paused_until = Some(now + Duration::from_std(d).unwrap());
                    task.state = DownloadState::Paused { reason: PauseReason::User };
                }
            }
            RetryAction::Fail => {
                task.state = DownloadState::Failed { message: err.to_string(), permanent: true };
                task.paused_until = None;
            }
            RetryAction::PauseAuth => {
                task.state = DownloadState::Paused { reason: PauseReason::Auth };
                task.paused_until = None;
            }
        }
    }

    /// A disk-full condition mid-download is resumable, never terminal.
    pub fn on_disk_full(&self, task: &mut ScheduledTask) {
        task.state = DownloadState::Paused { reason: PauseReason::DiskSpace };
        task.paused_until = None;
    }

    /// Whether a paused task is eligible to run again at the current time.
    pub fn is_eligible(&self, task: &ScheduledTask) -> bool {
        let now = self.clock.now();
        if let Some(until) = task.paused_until {
            if now < until {
                return false;
            }
        }
        match task.state {
            DownloadState::Paused { reason: PauseReason::Auth } => false,
            DownloadState::Failed { permanent: true, .. } => false,
            _ => self.in_window(now),
        }
    }

    pub fn in_window(&self, now: DateTime<Utc>) -> bool {
        policy::in_window(now.hour() as u8, &self.windows)
    }

    /// Pause an active task that is outside the allowed window; restore it as
    /// paused (it is not lost). Returns true if the task was paused.
    pub fn apply_time_window(&self, task: &mut ScheduledTask) -> bool {
        let now = self.clock.now();
        let active = matches!(task.state, DownloadState::Connecting | DownloadState::Downloading { .. });
        if active && !self.in_window(now) {
            task.state = DownloadState::Paused { reason: PauseReason::OutsideTimeWindow };
            return true;
        }
        false
    }
}

/// Classify an I/O error kind for the download path. Disk-full conditions are
/// resumable (the task pauses and can resume once space is freed).
pub fn io_error_is_resumable(kind: std::io::ErrorKind) -> bool {
    matches!(kind, std::io::ErrorKind::StorageFull)
}

/// Whether a raw OS error number is a disk-full / quota condition (ENOSPC,
/// EDQUOT) that should leave the task resumable.
pub fn os_error_is_disk_full(code: i32) -> bool {
    code == libc_enospc() || code == libc_edquot()
}

fn libc_enospc() -> i32 {
    28 // ENOSPC on Linux
}
fn libc_edquot() -> i32 {
    122 // EDQUOT on Linux
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-01-01T12:00:00Z").unwrap().with_timezone(&Utc)
    }

    #[test]
    fn retry_after_120_pauses_120s_without_consuming_retry() {
        let clock = FakeClock::new(start());
        let scheduler = Scheduler::new(&clock, vec![], 5);
        let mut task = ScheduledTask::new("t1");
        task.state = DownloadState::Downloading { bytes_done: 100 };

        let err = CloudError::RateLimited { retry_after: std::time::Duration::from_secs(120) };
        scheduler.on_error(&mut task, &err);

        assert_eq!(task.retries, 0, "rate-limit pause must not consume a retry");
        assert!(matches!(task.state, DownloadState::Paused { reason: PauseReason::RateLimited }));
        assert!(!scheduler.is_eligible(&task), "must stay paused before 120s");

        clock.advance(Duration::seconds(119));
        assert!(!scheduler.is_eligible(&task), "still paused at 119s");

        clock.advance(Duration::seconds(1));
        assert!(scheduler.is_eligible(&task), "eligible at exactly 120s");
        assert_eq!(task.retries, 0, "still no retry consumed after the pause");
    }

    #[test]
    fn transient_backoff_consumes_retry_but_rate_limit_does_not() {
        let clock = FakeClock::new(start());
        let scheduler = Scheduler::new(&clock, vec![], 5);
        let mut task = ScheduledTask::new("t2");

        scheduler.on_error(&mut task, &CloudError::TransientNetwork("x".into()));
        assert_eq!(task.retries, 1);
        scheduler.on_error(&mut task, &CloudError::RateLimited { retry_after: std::time::Duration::from_secs(1) });
        assert_eq!(task.retries, 1, "rate limit must not add a retry");
    }

    #[test]
    fn disk_full_mid_download_leaves_task_resumable() {
        let clock = FakeClock::new(start());
        let scheduler = Scheduler::new(&clock, vec![], 5);
        let mut task = ScheduledTask::new("t3");
        task.state = DownloadState::Downloading { bytes_done: 5_000_000 };

        assert!(io_error_is_resumable(std::io::ErrorKind::StorageFull));
        scheduler.on_disk_full(&mut task);

        assert!(matches!(task.state, DownloadState::Paused { reason: PauseReason::DiskSpace }));
        assert!(!matches!(task.state, DownloadState::Failed { .. }), "disk-full must not be terminal");
        // Once space is freed the task is eligible to resume.
        assert!(scheduler.is_eligible(&task));
    }

    #[test]
    fn time_window_pauses_active_task_and_restores_as_paused() {
        // Window 09:00-17:00; clock at 12:00 is inside.
        let clock = FakeClock::new(start());
        let window = TimeWindow { start_hour: 9, end_hour: 17 };
        let scheduler = Scheduler::new(&clock, vec![window], 5);
        let mut task = ScheduledTask::new("t4");
        task.state = DownloadState::Downloading { bytes_done: 10 };

        assert!(!scheduler.apply_time_window(&mut task), "inside window: not paused");

        // Move to 18:00 (outside the window).
        clock.advance(Duration::hours(6));
        assert!(scheduler.apply_time_window(&mut task), "outside window: paused");
        assert!(matches!(task.state, DownloadState::Paused { reason: PauseReason::OutsideTimeWindow }));
        assert!(!scheduler.is_eligible(&task), "not eligible outside the window");

        // Next day 10:00 (inside the window): eligible again, task not lost.
        clock.advance(Duration::hours(16));
        assert!(scheduler.is_eligible(&task), "restored inside the next window");
    }

    #[test]
    fn permanent_failure_is_not_eligible() {
        let clock = FakeClock::new(start());
        let scheduler = Scheduler::new(&clock, vec![], 5);
        let mut task = ScheduledTask::new("t5");
        scheduler.on_error(&mut task, &CloudError::Permanent("gone".into()));
        assert!(matches!(task.state, DownloadState::Failed { permanent: true, .. }));
        assert!(!scheduler.is_eligible(&task));
    }
}
