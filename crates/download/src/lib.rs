//! Download queue policy above `gosh-dl`.

pub mod manager;
pub mod metadata;
pub mod policy;
pub mod queue;
pub mod scheduler;
pub mod space;

pub use manager::{DownloadManager, FinalOutcome};
pub use queue::Queue;
pub use scheduler::{Clock, FakeClock, Scheduler, ScheduledTask, SystemClock};
