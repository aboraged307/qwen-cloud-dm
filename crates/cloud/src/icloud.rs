//! iCloud Drive provider: WebDAV with an app-specific password (HTTP Basic
//! over TLS) through an OpenDAL `Operator` (`services-webdav`).
//!
//! There is no public OAuth API for iCloud Drive. The user enables 2FA on
//! their Apple Account, generates an app-specific password at
//! account.apple.com, and pastes it here. A regular Apple Account password is
//! rejected with instructions to generate an app-specific password.
//!
//! Some accounts relocate to partition hosts after login: the client follows
//! the redirect, caches the resolved host for the session, and re-resolves on
//! 401. On auth failure it surfaces a "regenerate your app-specific password"
//! message rather than retrying indefinitely.

use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};

use futures::StreamExt;
use opendal::Operator;
use opendal::services::Webdav;
use qdm_core::{AuthState, ContentHash, InteractionKind, ProviderKind, RemoteFile};

use crate::CloudError;
use crate::credentials::{self, Credential};
use crate::error::from_opendal;
use crate::provider::{AuthOutcome, ByteStream, CloudProvider};

pub const ICLOUD_WEBDAV_ENDPOINT: &str = "https://webdav.icloud.com";
pub const APPLE_ACCOUNT_URL: &str = "https://account.apple.com";

const REAUTH_MESSAGE: &str =
    "iCloud sign-in failed. Generate a new app-specific password at account.apple.com (two-factor authentication must be enabled) and enter it here. A regular Apple Account password will not work.";

impl std::fmt::Debug for ICloudProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never expose the app-specific password in debug output.
        f.debug_struct("ICloudProvider")
            .field("account_id", &self.account_id)
            .field("base_endpoint", &self.base_endpoint)
            .field("password", &"[redacted]")
            .finish()
    }
}

/// App-specific passwords are 16 lowercase letters in four dash-separated
/// groups of four (xxxx-xxxx-xxxx-xxxx). Anything else is treated as a regular
/// password and rejected with guidance.
pub fn is_app_specific_password_format(password: &str) -> bool {
    let groups: Vec<&str> = password.split('-').collect();
    groups.len() == 4
        && groups.iter().all(|g| g.len() == 4 && g.chars().all(|c| c.is_ascii_lowercase()))
}

pub struct ICloudProvider {
    account_id: String,
    base_endpoint: String,
    username: String,
    password: String,
    resolved: Arc<StdMutex<Option<String>>>,
    auth_state: Arc<StdMutex<AuthState>>,
    http: reqwest::Client,
    context: Option<opendal::OperationContext>,
}

impl ICloudProvider {
    /// Create from an Apple ID and app-specific password. The credential is
    /// stored in the OS credential store (never a config file).
    pub fn new(
        account_id: impl Into<String>,
        apple_id: impl Into<String>,
        app_specific_password: impl Into<String>,
        base_endpoint: impl Into<String>,
    ) -> Result<Self, CloudError> {
        let account_id = account_id.into();
        let username = apple_id.into();
        let password = app_specific_password.into();
        if !is_app_specific_password_format(&password) {
            return Err(CloudError::Auth(format!(
                "That does not look like an app-specific password. {REAUTH_MESSAGE}"
            )));
        }
        let credential = Credential::Basic { username: username.clone(), password: password.clone() };
        credentials::save_credential(&account_id, &credential)?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| CloudError::Permanent(e.to_string()))?;
        Ok(Self {
            account_id,
            base_endpoint: base_endpoint.into(),
            username,
            password,
            resolved: Arc::new(StdMutex::new(None)),
            auth_state: Arc::new(StdMutex::new(AuthState::Authenticated)),
            http,
            context: None,
        })
    }

    pub fn with_operator_context(mut self, context: opendal::OperationContext) -> Self {
        self.context = Some(context);
        self
    }

    pub fn auth_state(&self) -> AuthState {
        self.auth_state.lock().unwrap().clone()
    }

    fn mark_reauth(&self) {
        tracing::info!(account = %self.account_id, "iCloud auth state -> NeedsReauthentication");
        *self.auth_state.lock().unwrap() = AuthState::NeedsReauthentication { message: REAUTH_MESSAGE.to_string() };
    }

    /// Resolve the partition host. Follows a 3xx redirect to the assigned host
    /// and caches it for the session; a 401 marks the account for reauth.
    pub async fn resolve_endpoint(&self) -> Result<String, CloudError> {
        if let Some(cached) = self.resolved.lock().unwrap().clone() {
            return Ok(cached);
        }
        let method = reqwest::Method::from_bytes(b"PROPFIND").map_err(|e| CloudError::Permanent(e.to_string()))?;
        let resp = self
            .http
            .request(method, &self.base_endpoint)
            .basic_auth(&self.username, Some(&self.password))
            .header("Depth", "0")
            .send()
            .await
            .map_err(|e| CloudError::TransientNetwork(format!("iCloud WebDAV probe: {e}")))?;

        let status = resp.status();
        if status.is_redirection() {
            if let Some(location) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) {
                let resolved = absolutize(&self.base_endpoint, location);
                *self.resolved.lock().unwrap() = Some(resolved.clone());
                tracing::info!(account = %self.account_id, "iCloud partition host resolved");
                return Ok(resolved);
            }
        }
        if status == reqwest::StatusCode::UNAUTHORIZED {
            self.mark_reauth();
            return Err(CloudError::Auth(REAUTH_MESSAGE.to_string()));
        }
        if status.is_success() {
            *self.resolved.lock().unwrap() = Some(self.base_endpoint.clone());
            return Ok(self.base_endpoint.clone());
        }
        Err(CloudError::TransientNetwork(format!("iCloud WebDAV probe returned HTTP {status}")))
    }

    /// Force re-resolution (used after a 401 during a data operation).
    fn invalidate_host(&self) {
        *self.resolved.lock().unwrap() = None;
    }

    async fn operator(&self) -> Result<Operator, CloudError> {
        let endpoint = self.resolve_endpoint().await?;
        let op = Operator::new(
            Webdav::default()
                .endpoint(&endpoint)
                .username(&self.username)
                .password(&self.password)
                .root("/"),
        )
        .map_err(|e| CloudError::Permanent(format!("cannot build WebDAV operator: {e}")))?;
        Ok(match &self.context { Some(ctx) => op.with_context(ctx.clone()), None => op })
    }

    async fn run_with_reauth<T, F, Fut>(&self, make: F) -> Result<T, CloudError>
    where
        F: Fn(Operator) -> Fut,
        Fut: Future<Output = Result<T, CloudError>>,
    {
        let op = self.operator().await?;
        match make(op).await {
            Err(CloudError::Auth(_)) => {
                // Re-resolve the partition host once, then retry.
                self.invalidate_host();
                let op = self.operator().await?;
                match make(op).await {
                    Err(CloudError::Auth(_)) => {
                        self.mark_reauth();
                        Err(CloudError::Auth(REAUTH_MESSAGE.to_string()))
                    }
                    other => other,
                }
            }
            other => other,
        }
    }
}

fn absolutize(base: &str, location: &str) -> String {
    if location.starts_with("http://") || location.starts_with("https://") {
        location.to_string()
    } else if let Ok(base_url) = url::Url::parse(base) {
        base_url.join(location).map(|u| u.to_string()).unwrap_or_else(|_| location.to_string())
    } else {
        location.to_string()
    }
}

fn md_to_remote(account: &str, path: &str, md: &opendal::Metadata) -> RemoteFile {
    let modified = md.last_modified().and_then(|ts| {
        chrono::DateTime::parse_from_rfc3339(&ts.to_string()).ok().map(|dt| dt.with_timezone(&chrono::Utc))
    });
    RemoteFile {
        provider: ProviderKind::ICloud,
        account_id: account.to_string(),
        id: path.to_string(),
        name: path.rsplit('/').next().unwrap_or(path).to_string(),
        path: path.to_string(),
        is_dir: md.is_dir(),
        size: if md.is_dir() { None } else { Some(md.content_length()) },
        modified,
        etag: md.etag().map(str::to_owned),
        content_hash: md.content_md5().map(|h| ContentHash::Md5(h.to_string())),
    }
}

#[async_trait::async_trait]
impl CloudProvider for ICloudProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::ICloud
    }
    fn account_id(&self) -> &str {
        &self.account_id
    }

    async fn authenticate(&self) -> Result<AuthOutcome, CloudError> {
        if let AuthState::NeedsReauthentication { message } = self.auth_state() {
            return Ok(AuthOutcome::NeedsReauthentication { message });
        }
        match self.resolve_endpoint().await {
            Ok(_) => Ok(AuthOutcome::Authenticated),
            Err(CloudError::Auth(message)) => Ok(AuthOutcome::NeedsReauthentication { message }),
            Err(e) => Err(e),
        }
    }

    async fn list(&self, path: &str) -> Result<Vec<RemoteFile>, CloudError> {
        let account = self.account_id.clone();
        let path = path.to_string();
        self.run_with_reauth(move |op| {
            let path = path.clone();
            let account = account.clone();
            async move {
                let entries = op.list(&path).await.map_err(from_opendal)?;
                Ok(entries.iter().map(|e| {
                    let mut rf = md_to_remote(&account, e.path(), e.metadata());
                    rf.name = e.name().to_string();
                    rf
                }).collect())
            }
        }).await
    }

    async fn stat(&self, path: &str) -> Result<RemoteFile, CloudError> {
        let account = self.account_id.clone();
        let path = path.to_string();
        self.run_with_reauth(move |op| {
            let path = path.clone();
            let account = account.clone();
            async move {
                let md = op.stat(&path).await.map_err(from_opendal)?;
                Ok(md_to_remote(&account, &path, &md))
            }
        }).await
    }

    async fn open_read(&self, path: &str) -> Result<ByteStream, CloudError> {
        let path = path.to_string();
        self.run_with_reauth(move |op| {
            let path = path.clone();
            async move {
                let buffer = op.read(&path).await.map_err(from_opendal)?;
                let bytes = buffer.to_bytes();
                Ok(futures::stream::once(async move { Ok(bytes) }).boxed())
            }
        }).await
    }
}

/// The interaction kind iCloud requires (no OAuth): an app-specific password.
pub fn interaction_kind() -> InteractionKind {
    InteractionKind::AppSpecificPassword
}
