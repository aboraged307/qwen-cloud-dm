//! Microsoft OneDrive provider: authorization-code + PKCE via `graph-rs-sdk`
//! (`ProofKeyCodeExchange`, `AuthorizationCodeSpaCredential`), loopback
//! redirect, and data operations through an OpenDAL `Operator`.
//!
//! MFA is handled entirely inside Microsoft's browser sign-in experience; the
//! app never intercepts it. `invalid_grant` (conditional access / password
//! change) moves the account to `NeedsReauthentication`.
//!
//! Note: graph-rs-sdk's token endpoint is hardcoded to the Microsoft identity
//! platform (no custom-host seam), so the refresh *discipline* (one refresh
//! under concurrent 401s) is verified at the provider-agnostic
//! [`OAuthTokenManager`] layer with a mock refresher; the real exchange uses
//! graph-rs-sdk in production.

use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};

use futures::StreamExt;
use graph_rs_sdk::identity::{
    AuthorizationCodeSpaCredential, AuthCodeAuthorizationUrlParameterBuilder, GenPkce, ProofKeyCodeExchange,
    PublicClientApplication, Token, TokenCredentialExecutor,
};
use opendal::Operator;
use opendal::services::Onedrive;
use qdm_core::{AuthState, ContentHash, InteractionKind, ProviderKind, RemoteFile};
use url::Url;

use crate::CloudError;
use crate::credentials::{self, Credential};
use crate::error::from_opendal;
use crate::loopback::LoopbackRedirect;
use crate::provider::{AuthOutcome, ByteStream, CloudProvider};
use crate::token::{OAuthTokenManager, RefreshError, RefreshedTokens, TokenRefresher, TokenStore};

const ONEDRIVE_SCOPES: [&str; 2] = ["Files.Read", "offline_access"];

pub struct OneDriveRefresher {
    client_id: String,
}

#[async_trait::async_trait]
impl TokenRefresher for OneDriveRefresher {
    async fn refresh(&self, refresh_token: &str) -> Result<RefreshedTokens, RefreshError> {
        let mut builder = AuthorizationCodeSpaCredential::builder("", &self.client_id);
        builder.with_refresh_token(refresh_token).with_scope(ONEDRIVE_SCOPES);
        let mut app: PublicClientApplication<AuthorizationCodeSpaCredential> = builder.build();
        let response = app.execute_async().await.map_err(|e| {
            let msg = e.to_string();
            if msg.contains("invalid_grant") { RefreshError::InvalidGrant(msg) } else { RefreshError::Transient(msg) }
        })?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(if body.contains("invalid_grant") {
                RefreshError::InvalidGrant(body)
            } else {
                RefreshError::Transient(format!("HTTP {status}: {body}"))
            });
        }
        let token: Token = response.json().await.map_err(|e| RefreshError::Transient(e.to_string()))?;
        Ok(RefreshedTokens {
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_in: Some(token.expires_in),
        })
    }
}

pub struct OneDriveProvider {
    account_id: String,
    client_id: String,
    manager: Arc<OAuthTokenManager>,
    context: Option<opendal::OperationContext>,
}

impl OneDriveProvider {
    pub fn from_credential(
        account_id: impl Into<String>,
        client_id: impl Into<String>,
        credential: Credential,
        store: Arc<dyn TokenStore>,
    ) -> Result<Self, CloudError> {
        let account_id = account_id.into();
        let client_id = client_id.into();
        let auth_state = Arc::new(StdMutex::new(AuthState::Authenticated));
        let refresher = Arc::new(OneDriveRefresher { client_id: client_id.clone() });
        let manager = Arc::new(OAuthTokenManager::new(account_id.clone(), credential, refresher, store, auth_state)?);
        Ok(Self { account_id, client_id, manager, context: None })
    }

    pub fn with_operator_context(mut self, context: opendal::OperationContext) -> Self {
        self.context = Some(context);
        self
    }

    /// Begin PKCE authorization. Returns the browser URL, the loopback
    /// listener, and the PKCE proof needed for the code exchange.
    pub fn begin_auth(&self) -> Result<(String, LoopbackRedirect, ProofKeyCodeExchange), CloudError> {
        let pkce = ProofKeyCodeExchange::oneshot().map_err(|e| CloudError::Permanent(e.to_string()))?;
        let state = random_state();
        let redirect = LoopbackRedirect::start(state)?;
        let redirect_url = Url::parse(&redirect.redirect_uri()).map_err(|e| CloudError::Permanent(e.to_string()))?;
        let mut builder = AuthCodeAuthorizationUrlParameterBuilder::new(self.client_id.as_str());
        builder.with_redirect_uri(redirect_url).with_pkce(&pkce).with_scope(ONEDRIVE_SCOPES);
        let url = builder.url().map_err(|e| CloudError::Permanent(e.to_string()))?;
        Ok((url.to_string(), redirect, pkce))
    }

    /// Exchange the authorization code (with PKCE) for tokens via graph-rs-sdk.
    pub async fn exchange_code(&self, code: &str, pkce: &ProofKeyCodeExchange, redirect_uri: &str) -> Result<Credential, CloudError> {
        let redirect_url = Url::parse(redirect_uri).map_err(|e| CloudError::Permanent(e.to_string()))?;
        let mut builder = AuthorizationCodeSpaCredential::builder(code, &self.client_id);
        builder.with_pkce(pkce).with_redirect_uri(redirect_url).with_scope(ONEDRIVE_SCOPES);
        let mut app: PublicClientApplication<AuthorizationCodeSpaCredential> = builder.build();
        let response = app.execute_async().await.map_err(|e| CloudError::Auth(format!("onedrive code exchange failed: {e}")))?;
        if !response.status().is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(CloudError::Auth(format!("onedrive code exchange rejected: {body}")));
        }
        let token: Token = response.json().await.map_err(|e| CloudError::Auth(format!("onedrive token parse: {e}")))?;
        let credential = Credential::OAuth {
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_at: Some(chrono::Utc::now().timestamp() + token.expires_in),
        };
        credentials::save_credential(&self.account_id, &credential)?;
        Ok(credential)
    }

    async fn operator(&self) -> Result<Operator, CloudError> {
        let token = self.manager.access_token().await?;
        let op = Operator::new(Onedrive::default().access_token(&token).root("/"))
            .map_err(|e| CloudError::Permanent(format!("cannot build Onedrive operator: {e}")))?;
        Ok(match &self.context { Some(ctx) => op.with_context(ctx.clone()), None => op })
    }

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

fn md_to_remote(provider: ProviderKind, account: &str, path: &str, md: &opendal::Metadata) -> RemoteFile {
    let modified = md.last_modified().and_then(|ts| {
        chrono::DateTime::parse_from_rfc3339(&ts.to_string()).ok().map(|dt| dt.with_timezone(&chrono::Utc))
    });
    RemoteFile {
        provider,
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
impl CloudProvider for OneDriveProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OneDrive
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
                Ok(entries.iter().map(|e| {
                    let mut rf = md_to_remote(provider, &account, e.path(), e.metadata());
                    rf.name = e.name().to_string();
                    rf
                }).collect())
            }
        }).await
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
                Ok(md_to_remote(provider, &account, &path, &md))
            }
        }).await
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
        }).await
    }
}
