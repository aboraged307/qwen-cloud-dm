//! The queue ties the policies to the engine: disk-space preflight on enqueue,
//! the scheduler for retry/rate-limit/time-window decisions, and adaptive
//! concurrency capped per provider account.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use gosh_dl::{DownloadId, DownloadOptions};
use qdm_cloud::CloudError;

use crate::manager::DownloadManager;
use crate::policy::{AdaptiveController, TimeWindow, MAX_CONNECTIONS_PER_ACCOUNT};
use crate::scheduler::{Scheduler, ScheduledTask, SystemClock};

pub struct Queue {
    manager: Arc<DownloadManager>,
    scheduler: Scheduler<SystemClock>,
    concurrency: Mutex<HashMap<String, AdaptiveController>>,
}

impl Queue {
    pub fn new(manager: Arc<DownloadManager>, windows: Vec<TimeWindow>, max_retries: u32) -> Self {
        Self {
            manager,
            scheduler: Scheduler::new(SystemClock, windows, max_retries),
            concurrency: Mutex::new(HashMap::new()),
        }
    }

    pub fn manager(&self) -> &Arc<DownloadManager> {
        &self.manager
    }

    /// Enqueue with a disk-space preflight (delegates to the manager).
    pub async fn enqueue(&self, url: &str, options: DownloadOptions, remote_size: Option<u64>) -> anyhow::Result<DownloadId> {
        self.manager.add(url, options, remote_size).await
    }

    pub fn record_error(&self, task: &mut ScheduledTask, err: &CloudError) {
        self.scheduler.on_error(task, err);
    }

    pub fn record_disk_full(&self, task: &mut ScheduledTask) {
        self.scheduler.on_disk_full(task);
    }

    pub fn is_eligible(&self, task: &ScheduledTask) -> bool {
        self.scheduler.is_eligible(task)
    }

    pub fn apply_time_window(&self, task: &mut ScheduledTask) -> bool {
        self.scheduler.apply_time_window(task)
    }

    /// Adaptive connection count for an account, never exceeding the
    /// per-account cap. Feed measured throughput; returns the count to use.
    pub fn next_connections(&self, account_id: &str, throughput: f64) -> usize {
        let mut map = self.concurrency.lock().unwrap();
        let controller = map
            .entry(account_id.to_string())
            .or_insert_with(|| AdaptiveController::new(MAX_CONNECTIONS_PER_ACCOUNT));
        controller.observe(throughput)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_concurrency_capped_per_account() {
        // Build a queue with a real manager (memory storage) to exercise wiring.
        let rt = tokio::runtime::Runtime::new().unwrap();
        let manager = rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("qdm-queue-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let config = gosh_dl::EngineConfig::default().download_dir(&dir);
            DownloadManager::new(config, dir.join("meta.json")).await.unwrap()
        });
        let queue = Queue::new(manager, vec![], 5);

        // Throughput keeps improving; connections rise but never exceed the cap.
        let mut last = 1;
        for i in 1..=20 {
            let n = queue.next_connections("acct-a", i as f64 * 100.0);
            assert!(n <= MAX_CONNECTIONS_PER_ACCOUNT, "cap exceeded: {n}");
            assert!(n >= last || n == MAX_CONNECTIONS_PER_ACCOUNT);
            last = n;
        }
        assert_eq!(last, MAX_CONNECTIONS_PER_ACCOUNT);

        // A different account starts independently at 1.
        assert_eq!(queue.next_connections("acct-b", 100.0), 2);
    }
}
