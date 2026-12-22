//! Unified error classification. Provider-specific errors never leak past
//! this crate; the download queue policy depends on this taxonomy.

use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum CloudError {
    /// Authentication failed or was revoked. Pause tasks; never delete files.
    #[error("authentication required: {0}")]
    Auth(String),
    #[error("not found: {0}")]
    NotFound(String),
    /// Honour `Retry-After`: pause until elapsed, do not consume a retry.
    #[error("rate limited, retry after {retry_after:?}")]
    RateLimited { retry_after: Duration },
    #[error("transient network error: {0}")]
    TransientNetwork(String),
    #[error("permanent error: {0}")]
    Permanent(String),
    /// The OS credential store is unavailable or not persistent.
    #[error("credential store unavailable: {0}")]
    CredentialStore(String),
}

impl CloudError {
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::TransientNetwork(_) | Self::RateLimited { .. })
    }
}

/// Extract the HTTP status code that OpenDAL attached to an error's response
/// context. OpenDAL renders the response `Parts` (including `status: NNN`)
/// into the error's `Display` output; there is no public context getter.
pub(crate) fn opendal_response_status(err: &opendal::Error) -> Option<u16> {
    let rendered = err.to_string();
    let idx = rendered.find("status: ")?;
    let digits: String = rendered[idx + "status: ".len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// Map an OpenDAL error into the unified taxonomy. A 401 is surfaced as
/// `Auth` so the provider can trigger a reactive token refresh.
pub(crate) fn from_opendal(err: opendal::Error) -> CloudError {
    use opendal::ErrorKind::*;
    if let Some(401) = opendal_response_status(&err) {
        return CloudError::Auth("access token rejected (HTTP 401)".into());
    }
    match err.kind() {
        NotFound => CloudError::NotFound(err.message().to_string()),
        RateLimited => CloudError::RateLimited { retry_after: std::time::Duration::from_secs(30) },
        PermissionDenied => CloudError::Auth(format!("permission denied: {}", err.message())),
        _ if err.is_temporary() => CloudError::TransientNetwork(err.message().to_string()),
        _ => CloudError::Permanent(format!("{}: {}", err.kind(), err.message())),
    }
}

/// Map a Dropbox SDK error into the unified taxonomy. `BadRequest` /
/// `Authentication` from a refresh exchange mean the grant is revoked.
pub(crate) fn from_dropbox(err: dropbox_sdk::Error) -> CloudError {
    use dropbox_sdk::Error::*;
    match err {
        BadRequest(body) => CloudError::Auth(format!("invalid grant: {body}")),
        Authentication(e) => CloudError::Auth(format!("authentication error: {e}")),
        RateLimited { retry_after_seconds, .. } => CloudError::RateLimited {
            retry_after: std::time::Duration::from_secs(retry_after_seconds as u64),
        },
        ServerError(body) => CloudError::TransientNetwork(format!("dropbox server error: {body}")),
        HttpClient(e) => CloudError::TransientNetwork(format!("http client error: {e}")),
        AccessDenied(e) => CloudError::Permanent(format!("access denied: {e}")),
        other => CloudError::Permanent(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_classification() {
        assert!(CloudError::TransientNetwork("x".into()).is_retryable());
        assert!(CloudError::RateLimited { retry_after: std::time::Duration::from_secs(1) }.is_retryable());
        assert!(!CloudError::Permanent("x".into()).is_retryable());
        assert!(!CloudError::Auth("x".into()).is_retryable());
    }
}
