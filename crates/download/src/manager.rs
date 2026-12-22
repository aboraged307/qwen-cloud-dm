//! The download manager: policy layer above the `gosh-dl` engine.
//!
//! gosh-dl owns range requests, resume, ETag/Last-Modified validation, priority
//! queues, concurrency, and MD5/SHA-256 verification. This layer adds disk-space
//! preflight, the checksum policy (never mark `Completed` before verification),
//! and durable SHA-256 metadata for files without a provider hash.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gosh_dl::{DownloadEngine, DownloadId, DownloadOptions, DownloadState, DownloadStatus, EngineConfig};
use sha2::{Digest, Sha256};

use crate::metadata::MetadataStore;
use crate::policy;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalOutcome {
    /// Verification succeeded; carries the SHA-256 of the verified file.
    Verified(String),
    /// Verification failed; the task must not be marked completed.
    ChecksumFailed(String),
}

pub struct DownloadManager {
    engine: Arc<DownloadEngine>,
    metadata: MetadataStore,
    margin: u64,
}

impl DownloadManager {
    pub async fn new(config: EngineConfig, metadata_path: impl Into<PathBuf>) -> anyhow::Result<Arc<Self>> {
        let engine = DownloadEngine::new(config).await?;
        let metadata = MetadataStore::open(metadata_path)?;
        Ok(Arc::new(Self { engine, metadata, margin: policy::UNKNOWN_SIZE_MARGIN }))
    }

    pub fn engine(&self) -> &Arc<DownloadEngine> {
        &self.engine
    }

    /// Enqueue an HTTP download after a disk-space preflight.
    pub async fn add(&self, url: &str, options: DownloadOptions, remote_size: Option<u64>) -> anyhow::Result<DownloadId> {
        let dir = options.save_dir.clone().unwrap_or_else(|| self.engine_config_dir());
        let available = crate::space::available_bytes(&dir)?;
        policy::preflight(remote_size, available, self.margin)
            .map_err(|e| anyhow::anyhow!("disk-space preflight failed: {e:?}"))?;
        Ok(self.engine.add_http(url, options).await?)
    }

    fn engine_config_dir(&self) -> PathBuf {
        self.engine.list().first().map(|s| s.metadata.save_dir.clone()).unwrap_or_else(|| PathBuf::from("."))
    }

    /// Poll until the download reaches a terminal state (Completed or Error).
    pub async fn await_terminal(&self, id: DownloadId, timeout: Duration) -> anyhow::Result<DownloadStatus> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(status) = self.engine.status(id) {
                if status.state.is_finished() {
                    return Ok(status);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!("download {id} did not finish within {timeout:?}");
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Verify a finished download and apply the checksum policy. A task is only
    /// `Verified` after verification succeeds; otherwise `ChecksumFailed`.
    pub async fn finalize(&self, id: DownloadId) -> anyhow::Result<FinalOutcome> {
        let report = self.engine.verify(id).await?;
        if !report.valid {
            return Ok(FinalOutcome::ChecksumFailed(report.detail));
        }
        let status = self.engine.status(id).ok_or_else(|| anyhow::anyhow!("download vanished"))?;
        let path = file_path(&status);
        let hash = sha256_file(&path).await?;
        self.metadata.record(&path, &hash)?;
        Ok(FinalOutcome::Verified(hash))
    }

    pub async fn pause(&self, id: DownloadId) -> anyhow::Result<()> {
        Ok(self.engine.pause(id).await?)
    }

    pub async fn resume(&self, id: DownloadId) -> anyhow::Result<()> {
        Ok(self.engine.resume(id).await?)
    }

    pub fn computed_hash(&self, path: &Path) -> Option<String> {
        self.metadata.lookup(path)
    }
}

pub fn file_path(status: &DownloadStatus) -> PathBuf {
    status
        .metadata
        .save_dir
        .join(status.metadata.filename.as_deref().unwrap_or(&status.metadata.name))
}

pub async fn sha256_file(path: &Path) -> anyhow::Result<String> {
    let bytes = tokio::fs::read(path).await?;
    let digest = Sha256::digest(&bytes);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// Whether a gosh-dl state should be restored as paused after a restart.
pub fn restored_as_paused(state: &DownloadState) -> bool {
    matches!(state, DownloadState::Connecting | DownloadState::Downloading)
}
