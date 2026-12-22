//! Phase 2 verification: a download killed at 50% resumes from the correct
//! byte offset using ETag validation; a changed ETag forces a full restart.

mod common;

use std::process::Command;
use std::time::Duration;

use common::TestServer;
use gosh_dl::{DownloadState, EngineConfig};
use qdm_download::{DownloadManager, FinalOutcome};

fn make_data(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i % 251) as u8).collect()
}

fn config(save_dir: &std::path::Path, db: &std::path::Path) -> EngineConfig {
    let mut config = EngineConfig::default()
        .download_dir(save_dir)
        .database_path(db)
        .max_connections_per_download(4);
    config.min_segment_size = 256 * 1024;
    config
}

fn throttled_server(source: Vec<u8>, etag: &str) -> TestServer {
    TestServer::start_throttled(source, etag, 64 * 1024, Duration::from_millis(20))
}

fn kill_at_half(url: &str, save_dir: &std::path::Path, db: &std::path::Path, total: usize) {
    let stop_bytes = (total / 2).to_string();
    let status = Command::new(env!("CARGO_BIN_EXE_resume-probe"))
        .args([url, save_dir.to_str().unwrap(), db.to_str().unwrap(), &stop_bytes])
        .status()
        .expect("spawn probe");
    assert!(status.success(), "probe should exit cleanly at 50%");
}

#[tokio::test]
async fn resume_after_kill_continues_from_saved_offset() {
    let source = make_data(4 * 1024 * 1024);
    let server = throttled_server(source.clone(), "etag-v1");
    let tmp = tempfile::tempdir().unwrap();
    let save_dir = tmp.path().join("dl");
    std::fs::create_dir_all(&save_dir).unwrap();
    let db = tmp.path().join("state.db");
    let url = server.url("/data.bin");

    kill_at_half(&url, &save_dir, &db, source.len());

    // A fresh engine against the same persisted state restores the interrupted
    // download as paused.
    let mgr = DownloadManager::new(config(&save_dir, &db), tmp.path().join("meta.json")).await.unwrap();
    let downloads = mgr.engine().list();
    assert_eq!(downloads.len(), 1, "persisted download must be restored");
    let id = downloads[0].id;
    assert!(matches!(downloads[0].state, DownloadState::Paused), "interrupted download restored as paused");

    server.clear_requests();
    mgr.resume(id).await.unwrap();
    let status = mgr.await_terminal(id, Duration::from_secs(30)).await.unwrap();
    assert!(matches!(status.state, DownloadState::Completed));

    let outcome = mgr.finalize(id).await.unwrap();
    assert!(matches!(outcome, FinalOutcome::Verified(_)));

    let got = std::fs::read(save_dir.join("data.bin")).unwrap();
    assert_eq!(got, source, "resumed file must match the source");

    let max_start = server.max_range_start().unwrap_or(0);
    assert!(max_start > 0, "resume must continue from a saved offset, not restart (max range start {max_start})");
}

#[tokio::test]
async fn changed_etag_forces_full_restart() {
    let source = make_data(4 * 1024 * 1024);
    let server = throttled_server(source.clone(), "etag-v1");
    let tmp = tempfile::tempdir().unwrap();
    let save_dir = tmp.path().join("dl");
    std::fs::create_dir_all(&save_dir).unwrap();
    let db = tmp.path().join("state.db");
    let url = server.url("/data.bin");

    kill_at_half(&url, &save_dir, &db, source.len());

    // The remote file changed identity: ETag validation must discard the
    // partial state and restart from zero.
    server.set_etag("etag-v2");

    let mgr = DownloadManager::new(config(&save_dir, &db), tmp.path().join("meta.json")).await.unwrap();
    let id = mgr.engine().list()[0].id;
    server.clear_requests();
    mgr.resume(id).await.unwrap();
    let status = mgr.await_terminal(id, Duration::from_secs(30)).await.unwrap();
    assert!(matches!(status.state, DownloadState::Completed));
    assert!(matches!(mgr.finalize(id).await.unwrap(), FinalOutcome::Verified(_)));

    let got = std::fs::read(save_dir.join("data.bin")).unwrap();
    assert_eq!(got, source);

    let max_start = server.max_range_start().unwrap_or(0);
    assert_eq!(max_start, 0, "a changed ETag must restart from zero (max range start {max_start})");
}
