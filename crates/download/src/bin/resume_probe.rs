//! Test helper: download a URL, stop at a progress threshold, persist the
//! paused state, then exit. The parent test restarts a fresh engine against
//! the same persisted state and resumes — verifying cross-restart resume with
//! ETag validation.
//!
//! Usage: resume-probe <url> <save_dir> <db_path> <stop_bytes>

use gosh_dl::{DownloadEngine, DownloadOptions, EngineConfig};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: resume-probe <url> <save_dir> <db_path> <stop_bytes>");
        std::process::exit(2);
    }
    let url = args[1].clone();
    let save_dir = args[2].clone();
    let db = args[3].clone();
    let stop: u64 = args[4].parse().unwrap_or(0);

    let mut config = EngineConfig::default()
        .download_dir(save_dir)
        .database_path(db)
        .max_connections_per_download(4);
    config.min_segment_size = 256 * 1024;
    let engine = DownloadEngine::new(config).await.expect("engine");
    let id = engine
        .add_http(&url, DownloadOptions::default().filename("data.bin"))
        .await
        .expect("add_http");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if tokio::time::Instant::now() > deadline {
            eprintln!("probe timed out");
            std::process::exit(1);
        }
        if let Some(status) = engine.status(id) {
            let done = status.progress.completed_size;
            if done >= stop {
                // Persist a clean paused state at the threshold, then stop the
                // process. A new engine restores this as paused and resumes.
                let _ = engine.pause(id).await;
                eprintln!("probe paused at {done} bytes");
                std::process::exit(0);
            }
            if status.state.is_finished() {
                eprintln!("probe finished before threshold: {:?}", status.state);
                std::process::exit(0);
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}
