//! Phase 2 verification: a corrupted/mismatched final file is rejected by
//! checksum verification; a correct checksum verifies; a file without a
//! provider hash gets a computed SHA-256 stored for future integrity checks.

mod common;

use std::time::Duration;

use common::TestServer;
use gosh_dl::protocol::ExpectedChecksum;
use gosh_dl::{DownloadOptions, DownloadState, EngineConfig};
use qdm_download::{DownloadManager, FinalOutcome};
use sha2::{Digest, Sha256};

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

async fn setup(source: Vec<u8>) -> (TestServer, tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let server = TestServer::start(source, "etag");
    let tmp = tempfile::tempdir().unwrap();
    let save_dir = tmp.path().join("dl");
    std::fs::create_dir_all(&save_dir).unwrap();
    let db = tmp.path().join("state.db");
    (server, tmp, save_dir, db)
}

#[tokio::test]
async fn correct_checksum_verifies() {
    let source = b"hello checksum world".to_vec();
    let expected = sha256_hex(&source);
    let (server, tmp, save_dir, db) = setup(source.clone()).await;
    let mgr = DownloadManager::new(
        EngineConfig::default().download_dir(&save_dir).database_path(&db),
        tmp.path().join("meta.json"),
    )
    .await
    .unwrap();
    let id = mgr
        .add(
            &server.url("/f"),
            DownloadOptions::default().filename("f.bin").checksum(ExpectedChecksum::sha256(expected)),
            Some(source.len() as u64),
        )
        .await
        .unwrap();
    let status = mgr.await_terminal(id, Duration::from_secs(20)).await.unwrap();
    assert!(matches!(status.state, DownloadState::Completed));
    assert!(matches!(mgr.finalize(id).await.unwrap(), FinalOutcome::Verified(_)));
}

#[tokio::test]
async fn mismatched_checksum_is_rejected() {
    let source = b"the real content".to_vec();
    let wrong = sha256_hex(b"different content entirely");
    let (server, tmp, save_dir, db) = setup(source.clone()).await;
    let mgr = DownloadManager::new(
        EngineConfig::default().download_dir(&save_dir).database_path(&db),
        tmp.path().join("meta.json"),
    )
    .await
    .unwrap();
    let id = mgr
        .add(
            &server.url("/f"),
            DownloadOptions::default().filename("f.bin").checksum(ExpectedChecksum::sha256(wrong)),
            Some(source.len() as u64),
        )
        .await
        .unwrap();
    mgr.await_terminal(id, Duration::from_secs(20)).await.unwrap();
    // Verification must fail: the task is NOT marked completed/verified.
    let outcome = mgr.finalize(id).await.unwrap();
    assert!(matches!(outcome, FinalOutcome::ChecksumFailed(_)), "mismatched checksum must be rejected");
}

#[tokio::test]
async fn corrupted_final_file_is_rejected() {
    let source = b"important document bytes".to_vec();
    let expected = sha256_hex(&source);
    let (server, tmp, save_dir, db) = setup(source.clone()).await;
    let mgr = DownloadManager::new(
        EngineConfig::default().download_dir(&save_dir).database_path(&db),
        tmp.path().join("meta.json"),
    )
    .await
    .unwrap();
    let id = mgr
        .add(
            &server.url("/f"),
            DownloadOptions::default().filename("f.bin").checksum(ExpectedChecksum::sha256(expected)),
            Some(source.len() as u64),
        )
        .await
        .unwrap();
    mgr.await_terminal(id, Duration::from_secs(20)).await.unwrap();

    // Corrupt the finished file on disk, then re-verify.
    let path = save_dir.join("f.bin");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0] ^= 0xFF;
    std::fs::write(&path, &bytes).unwrap();

    let outcome = mgr.finalize(id).await.unwrap();
    assert!(matches!(outcome, FinalOutcome::ChecksumFailed(_)), "corrupted file must be rejected");
}

#[tokio::test]
async fn no_provider_hash_computes_and_stores_sha256() {
    let source = b"no hash provided by provider".to_vec();
    let expected = sha256_hex(&source);
    let (server, tmp, save_dir, db) = setup(source.clone()).await;
    let mgr = DownloadManager::new(
        EngineConfig::default().download_dir(&save_dir).database_path(&db),
        tmp.path().join("meta.json"),
    )
    .await
    .unwrap();
    let id = mgr
        .add(&server.url("/f"), DownloadOptions::default().filename("f.bin"), Some(source.len() as u64))
        .await
        .unwrap();
    mgr.await_terminal(id, Duration::from_secs(20)).await.unwrap();
    match mgr.finalize(id).await.unwrap() {
        FinalOutcome::Verified(hash) => assert_eq!(hash, expected),
        other => panic!("expected Verified, got {other:?}"),
    }
    // The computed hash is durably stored for future integrity checks.
    assert_eq!(mgr.computed_hash(&save_dir.join("f.bin")).as_deref(), Some(expected.as_str()));
}
