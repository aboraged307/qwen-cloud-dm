//! Dropbox provider: PKCE authorization via `dropbox-sdk`, token lifecycle via
//! [`OAuthTokenManager`], and all data operations through an OpenDAL
//! `Operator` built with the current short-lived access token.
//!
//! OpenDAL's Dropbox backend, when given an access token only, treats it as
//! non-expiring and never refreshes internally. That lets *our* token manager
//! own the refresh discipline (60s margin, reactive 401, atomic rotation
//! persistence, revocation handling) and rebuild the operator with fresh
//! tokens.

use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};

use bytes::Bytes;
use dropbox_sdk::async_client_trait::{HttpClient, HttpRequest, HttpRequestResultRaw, NoauthClient};
use dropbox_sdk::oauth2::{Authorization, Oauth2Type, PkceCode};
use futures::{AsyncRead, StreamExt};
use opendal::Operator;
use opendal::services::Dropbox;
use qdm_core::{AuthState, ContentHash, InteractionKind, ProviderKind, RemoteFile};

use crate::CloudError;
use crate::credentials::{self, Credential};
use crate::error::{from_dropbox, from_opendal};
use crate::loopback::LoopbackRedirect;
use crate::provider::{AuthOutcome, ByteStream, CloudProvider};
use crate::token::{KeyringTokenStore, OAuthTokenManager, RefreshError, RefreshedTokens, TokenRefresher, TokenStore};

/// Dropbox short-lived access tokens live for 4 hours.
const ACCESS_TOKEN_LIFETIME_SECS: i64 = 14 * 3600;
const DROPBOX_API_BASE: &str = "https://api.dropboxapi.com";

/// A thin reqwest transport for the Dropbox OAuth endpoint. The SDK explicitly
/// supports pluggable HTTP clients; this lets tests route the *real* SDK token
/// exchange at a mock server. Data operations never use this — they go through
/// OpenDAL.
#[derive(Clone)]
pub struct DropboxHttpClient {
    base: String,
    inner: reqwest::Client,
}

impl DropboxHttpClient {
    pub fn new(base: impl Into<String>) -> Self {
        Self { base: base.into(), inner: reqwest::Client::new() }
    }

    pub fn production() -> Self {
        Self::new(DROPBOX_API_BASE)
    }
}

pub struct DropboxRequest {
    builder: reqwest::RequestBuilder,
}

impl HttpRequest for DropboxRequest {
    fn set_header(mut self, name: &str, value: &str) -> Self {
        self.builder = self.builder.header(name, value);
        self
    }
}

impl HttpClient for DropboxHttpClient {
    type Request = DropboxRequest;

    fn new_request(&self, url: &str) -> Self::Request {
        // The SDK passes an absolute Dropbox URL; keep only the path so we can
        // retarget the host (production or a mock server).
        let path = url::Url::parse(url)
            .map(|u| u.path().to_string())
            .unwrap_or_else(|_| "/oauth2/token".to_string());
        let target = format!("{}{}", self.base.trim_end_matches('/'), path);
        DropboxRequest { builder: self.inner.post(target) }
    }

    fn execute(
        &self,
        request: Self::Request,
        body: Bytes,
    ) -> impl Future<Output = Result<HttpRequestResultRaw, dropbox_sdk::Error>> + Send {
        let client = self.inner.clone();
        async move {
            let mut req = request.builder.build().map_err(|e| dropbox_sdk::Error::HttpClient(Box::new(e)))?;
            if !body.is_empty() {
                *req.body_mut() = Some(reqwest::Body::from(body));
            }
            let resp = client.execute(req).await.map_err(|e| dropbox_sdk::Error::HttpClient(Box::new(e)))?;
            let status = resp.status().as_u16();
            let result_header = resp
                .headers()
                .get("Dropbox-API-Result")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let content_length = resp
                .headers()
                .get("Content-Length")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            let bytes = resp.bytes().await.map_err(|e| dropbox_sdk::Error::HttpClient(Box::new(e)))?;
            let body: Box<dyn AsyncRead + Send + Unpin> = Box::new(futures::io::Cursor::new(bytes.to_vec()));
            Ok(HttpRequestResultRaw { status, result_header, content_length, body })
        }
    }
}

impl NoauthClient for DropboxHttpClient {}

/// Refresh exchange using the real `dropbox-sdk` PKCE refresh state machine.
pub struct DropboxRefresher {
    client_id: String,
    http: DropboxHttpClient,
}

#[async_trait::async_trait]
impl TokenRefresher for DropboxRefresher {
    async fn refresh(&self, refresh_token: &str) -> Result<RefreshedTokens, RefreshError> {
        let mut auth = Authorization::from_refresh_token(self.client_id.clone(), refresh_token.to_string());
        match auth.obtain_access_token_async(self.http.clone()).await {
            Ok(access_token) => {
                // After a refresh the SDK state is `2&{refresh_token}`; this
                // captures a rotated refresh token if the server issued one.
                let rotated = auth.save().and_then(|s| s.strip_prefix("2&").map(str::to_owned));
                Ok(RefreshedTokens {
                    access_token,
                    refresh_token: rotated,
                    expires_in: Some(ACCESS_TOKEN_LIFETIME_SECS),
                })
            }
            Err(e) => Err(map_refresh_error(e)),
        }
    }
}

fn map_refresh_error(err: dropbox_sdk::Error) -> RefreshError {
    use dropbox_sdk::Error::*;
    match err {
        BadRequest(body) => RefreshError::InvalidGrant(body),
        Authentication(e) => RefreshError::InvalidGrant(e.to_string()),
        RateLimited { retry_after_seconds, .. } => {
            RefreshError::RateLimited(std::time::Duration::from_secs(retry_after_seconds as u64))
        }
        ServerError(body) => RefreshError::Transient(body),
        HttpClient(e) => RefreshError::Transient(e.to_string()),
        other => RefreshError::Transient(other.to_string()),
    }
}

pub struct DropboxProvider {
    account_id: String,
    client_id: String,
    http: DropboxHttpClient,
    manager: Arc<OAuthTokenManager>,
    context: Option<opendal::OperationContext>,
}

impl DropboxProvider {
    /// Build a provider from an existing credential (already authorized).
    pub fn from_credential(
        account_id: impl Into<String>,
        client_id: impl Into<String>,
        credential: Credential,
        http: DropboxHttpClient,
        store: Arc<dyn TokenStore>,
    ) -> Result<Self, CloudError> {
        let account_id = account_id.into();
        let client_id = client_id.into();
        let auth_state = Arc::new(StdMutex::new(AuthState::Authenticated));
        let refresher = Arc::new(DropboxRefresher { client_id: client_id.clone(), http: http.clone() });
        let manager = Arc::new(OAuthTokenManager::new(
            account_id.clone(),
            credential,
            refresher,
            store,
            auth_state.clone(),
        )?);
        Ok(Self { account_id, client_id, http, manager, context: None })
    }

    /// Load a previously persisted account from the OS credential store.
    pub fn load(account_id: impl Into<String>, client_id: impl Into<String>, http: DropboxHttpClient) -> Result<Self, CloudError> {
        let account_id = account_id.into();
        let client_id = client_id.into();
        let store = Arc::new(KeyringTokenStore);
        let auth_state = Arc::new(StdMutex::new(AuthState::Authenticated));
        let refresher = Arc::new(DropboxRefresher { client_id: client_id.clone(), http: http.clone() });
        let manager = Arc::new(OAuthTokenManager::load(account_id.clone(), refresher, store, auth_state.clone())?);
        Ok(Self { account_id, client_id, http, manager, context: None })
    }

    /// Override the OpenDAL operation context (e.g. to inject a custom HTTP
    /// transport or layers). Used by integration tests to mock data responses.
    pub fn with_operator_context(mut self, context: opendal::OperationContext) -> Self {
        self.context = Some(context);
        self
    }

    /// Begin the PKCE authorization: returns the URL to open in the browser,
    /// the loopback listener that will receive the redirect, and the PKCE code.
    pub fn begin_auth(&self) -> Result<(String, LoopbackRedirect, PkceCode), CloudError> {
        let pkce = PkceCode::new();
        let state = random_state();
        let redirect = LoopbackRedirect::start(state.clone())?;
        let flow = Oauth2Type::PKCE(pkce.clone());
        let url = dropbox_sdk::oauth2::AuthorizeUrlBuilder::new(&self.client_id, &flow)
            .redirect_uri(&redirect.redirect_uri())
            .state(&state)
            .build();
        Ok((url.to_string(), redirect, pkce))
    }

    /// Exchange the authorization code for tokens and persist them.
    pub async fn exchange_code(&self, code: &str, pkce: PkceCode, redirect_uri: &str) -> Result<Credential, CloudError> {
        let flow = Oauth2Type::PKCE(pkce);
        let mut auth = Authorization::from_auth_code(
            self.client_id.clone(),
            flow,
            code.to_string(),
            Some(redirect_uri.to_string()),
        );
        let access_token = auth.obtain_access_token_async(self.http.clone()).await.map_err(from_dropbox)?;
        let refresh_token = auth.save().and_then(|s| s.strip_prefix("2&").map(str::to_owned));
        let credential = Credential::OAuth {
            access_token,
            refresh_token,
            expires_at: Some(chrono::Utc::now().timestamp() + ACCESS_TOKEN_LIFETIME_SECS),
        };
        credentials::save_credential(&self.account_id, &credential)?;
        Ok(credential)
    }

    async fn operator(&self) -> Result<Operator, CloudError> {
        let token = self.manager.access_token().await?;
        let op = Operator::new(Dropbox::default().access_token(&token).root("/"))
            .map_err(|e| CloudError::Permanent(format!("cannot build Dropbox operator: {e}")))?;
        Ok(match &self.context {
            Some(ctx) => op.with_context(ctx.clone()),
            None => op,
        })
    }

    /// Run a data operation; on a 401, refresh once and retry.
    async fn run_with_refresh<T, F, Fut>(&self, make: F) -> Result<T, CloudError>
    where
        F: Fn(Operator) -> Fut,
        Fut: Future<Output = Result<T, CloudError>>,
    {
        let op = self.operator().await?;
        match make(op).await {
            Err(CloudError::Auth(_)) => {
                self.manager.force_refresh().await?;
                let op = self.operator().await?;
                make(op).await
            }
            other => other,
        }
    }
}

fn random_state() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn entry_to_remote(provider: ProviderKind, account_id: &str, entry: &opendal::Entry) -> RemoteFile {
    let md = entry.metadata();
    let modified = md.last_modified().and_then(|ts| {
        chrono::DateTime::parse_from_rfc3339(&ts.to_string()).ok().map(|dt| dt.with_timezone(&chrono::Utc))
    });
    RemoteFile {
        provider,
        account_id: account_id.to_string(),
        id: entry.path().to_string(),
        name: entry.name().to_string(),
        path: entry.path().to_string(),
        is_dir: md.is_dir(),
        size: if md.is_dir() { None } else { Some(md.content_length()) },
        modified,
        etag: md.etag().map(str::to_owned),
        content_hash: md.content_md5().map(|h| ContentHash::Md5(h.to_string())),
    }
}

#[async_trait::async_trait]
impl CloudProvider for DropboxProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Dropbox
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }

    async fn authenticate(&self) -> Result<AuthOutcome, CloudError> {
        if let AuthState::NeedsReauthentication { message } = self.manager.auth_state() {
            return Ok(AuthOutcome::NeedsReauthentication { message });
        }
        match self.manager.access_token().await {
            Ok(_) => Ok(AuthOutcome::Authenticated),
            Err(CloudError::Auth(_)) => {
                if let AuthState::NeedsReauthentication { message } = self.manager.auth_state() {
                    return Ok(AuthOutcome::NeedsReauthentication { message });
                }
                let (url, _redirect, _pkce) = self.begin_auth()?;
                Ok(AuthOutcome::NeedsUserInteraction(InteractionKind::BrowserRedirect { url }))
            }
            Err(e) => Err(e),
        }
    }

    async fn list(&self, path: &str) -> Result<Vec<RemoteFile>, CloudError> {
        let provider = self.kind();
        let account = self.account_id.clone();
        let path = path.to_string();
        self.run_with_refresh(move |op| {
            let path = path.clone();
            let account = account.clone();
            async move {
                let entries = op.list(&path).await.map_err(from_opendal)?;
                Ok(entries.iter().map(|e| entry_to_remote(provider, &account, e)).collect())
            }
        })
        .await
    }

    async fn stat(&self, path: &str) -> Result<RemoteFile, CloudError> {
        let provider = self.kind();
        let account = self.account_id.clone();
        let path = path.to_string();
        self.run_with_refresh(move |op| {
            let path = path.clone();
            let account = account.clone();
            async move {
                let md = op.stat(&path).await.map_err(from_opendal)?;
                let modified = md.last_modified().and_then(|ts| {
                    chrono::DateTime::parse_from_rfc3339(&ts.to_string()).ok().map(|dt| dt.with_timezone(&chrono::Utc))
                });
                Ok(RemoteFile {
                    provider,
                    account_id: account,
                    id: path.clone(),
                    name: path.rsplit('/').next().unwrap_or(&path).to_string(),
                    path,
                    is_dir: md.is_dir(),
                    size: if md.is_dir() { None } else { Some(md.content_length()) },
                    modified,
                    etag: md.etag().map(str::to_owned),
                    content_hash: md.content_md5().map(|h| ContentHash::Md5(h.to_string())),
                })
            }
        })
        .await
    }

    async fn open_read(&self, path: &str) -> Result<ByteStream, CloudError> {
        let path = path.to_string();
        self.run_with_refresh(move |op| {
            let path = path.clone();
            async move {
                let buffer = op.read(&path).await.map_err(from_opendal)?;
                let bytes = buffer.to_bytes();
                Ok(futures::stream::once(async move { Ok(bytes) }).boxed())
            }
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use sha2::{Digest, Sha256};

    #[test]
    fn pkce_verifier_within_bounds_and_s256_matches() {
        for _ in 0..64 {
            let pkce = PkceCode::new();
            let len = pkce.code.len();
            assert!((43..=128).contains(&len), "verifier length {len} out of bounds");
            assert!(pkce.code.chars().all(|c| c.is_ascii_alphanumeric() || "-._~".contains(c)));
            // S256 challenge must equal base64url-nopad(SHA256(verifier)).
            let digest = Sha256::digest(pkce.code.as_bytes());
            let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
            assert_eq!(pkce.s256(), expected);
        }
    }
}
