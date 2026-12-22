//! The provider abstraction. Every provider exposes the same verbs; all
//! data operations go through an `opendal::Operator`. Provider-specific
//! error types never escape this crate (see [`CloudError`]).

use qdm_core::{InteractionKind, ProviderKind, RemoteFile};

use crate::CloudError;

/// Result of an authentication attempt.
#[derive(Debug, Clone)]
pub enum AuthOutcome {
    Authenticated,
    NeedsUserInteraction(InteractionKind),
    NeedsReauthentication { message: String },
}

/// A streaming reader returned by `open_read`.
pub type ByteStream = futures::stream::BoxStream<'static, Result<bytes::Bytes, CloudError>>;

#[async_trait::async_trait]
pub trait CloudProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;
    fn account_id(&self) -> &str;

    /// Drive the provider's authentication flow to completion (or report the
    /// interaction the user must perform). Idempotent when already signed in.
    async fn authenticate(&self) -> Result<AuthOutcome, CloudError>;

    async fn list(&self, path: &str) -> Result<Vec<RemoteFile>, CloudError>;
    async fn stat(&self, path: &str) -> Result<RemoteFile, CloudError>;
    async fn open_read(&self, path: &str) -> Result<ByteStream, CloudError>;
}
