//! Domain models shared by every crate: remote files, provider accounts,
//! and the download/auth state machines.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    GoogleDrive,
    OneDrive,
    Dropbox,
    ICloud,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GoogleDrive => "gdrive",
            Self::OneDrive => "onedrive",
            Self::Dropbox => "dropbox",
            Self::ICloud => "icloud",
        }
    }
}

/// A content hash supplied by the provider, used for post-download
/// verification. Providers without a hash fall back to locally computed
/// SHA-256 stored in the metadata database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContentHash {
    Md5(String),
    Sha256(String),
    QuickXor(String),
    DropboxContentHash(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFile {
    pub provider: ProviderKind,
    pub account_id: String,
    /// Provider-stable identifier (path or opaque id depending on provider).
    pub id: String,
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<DateTime<Utc>>,
    pub etag: Option<String>,
    pub content_hash: Option<ContentHash>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InteractionKind {
    BrowserRedirect { url: String },
    DeviceCode { verification_url: String, user_code: String },
    AppSpecificPassword,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthState {
    Authenticated,
    NeedsUserInteraction(InteractionKind),
    /// Refresh failed with 400/401 (or iCloud Basic auth rejected). Tasks for
    /// this account are not scheduled; local files are never touched.
    NeedsReauthentication { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAccount {
    pub id: String,
    pub provider: ProviderKind,
    pub display_name: String,
    pub auth_state: AuthState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PauseReason {
    User,
    OutsideTimeWindow,
    RateLimited,
    Auth,
    DiskSpace,
}

/// Download task state machine. `Completed` is only reachable after
/// checksum verification succeeds ("download finished" != "file valid").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadState {
    Queued,
    Connecting,
    Downloading { bytes_done: u64 },
    Paused { reason: PauseReason },
    Verifying,
    Completed { verified_hash: String },
    Failed { message: String, permanent: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadTask {
    pub id: String,
    pub account_id: String,
    pub remote: RemoteFile,
    pub destination: String,
    pub priority: i8,
    pub state: DownloadState,
    /// Resume offset persisted across restarts.
    pub bytes_downloaded: u64,
    pub etag: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionError {
    InvalidTransition,
    CompletedRequiresVerification,
}

impl DownloadState {
    /// Validated transitions. Verification is a mandatory step between
    /// downloading and completion.
    pub fn transition(self, next: DownloadState) -> Result<DownloadState, TransitionError> {
        use DownloadState::*;
        let ok = match (&self, &next) {
            (Queued, Connecting) => true,
            (Connecting, Downloading { .. }) => true,
            (Connecting, Paused { .. }) => true,
            (Downloading { .. }, Downloading { .. }) => true,
            (Downloading { .. }, Paused { .. }) => true,
            (Downloading { .. }, Verifying) => true,
            (Paused { .. }, Connecting) => true,
            (Paused { .. }, Queued) => true,
            (Verifying, Completed { .. }) => true,
            (Verifying, Failed { .. }) => true,
            (Connecting | Downloading { .. }, Failed { .. }) => true,
            (Failed { permanent: false, .. }, Queued) => true,
            _ => false,
        };
        if !ok {
            return Err(TransitionError::InvalidTransition);
        }
        if matches!(next, Completed { .. }) && !matches!(self, Verifying) {
            return Err(TransitionError::CompletedRequiresVerification);
        }
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_requires_verification_step() {
        let downloading = DownloadState::Downloading { bytes_done: 10 };
        let completed = DownloadState::Completed { verified_hash: "abc".into() };
        assert!(downloading.clone().transition(completed.clone()).is_err());
        let verifying = downloading.transition(DownloadState::Verifying).unwrap();
        assert_eq!(verifying.transition(completed).unwrap(), DownloadState::Completed { verified_hash: "abc".into() });
    }

    #[test]
    fn pause_and_resume_round_trip() {
        let s = DownloadState::Downloading { bytes_done: 50 }
            .transition(DownloadState::Paused { reason: PauseReason::OutsideTimeWindow })
            .unwrap()
            .transition(DownloadState::Connecting)
            .unwrap();
        assert_eq!(s, DownloadState::Connecting);
    }

    #[test]
    fn permanent_failure_cannot_requeue() {
        let f = DownloadState::Failed { message: "gone".into(), permanent: true };
        assert!(f.transition(DownloadState::Queued).is_err());
        let t = DownloadState::Failed { message: "net".into(), permanent: false };
        assert!(t.transition(DownloadState::Queued).is_ok());
    }
}
