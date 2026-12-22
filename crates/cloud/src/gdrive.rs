//! Google Drive provider: OAuth 2.0 for Desktop Apps (authorization-code +
//! PKCE, loopback redirect) via the `oauth2` crate, with the device flow
//! (`oauth-device-flows`) as a secondary "sign in with a code" path.
//!
//! Google's desktop registration still returns a `client_secret`; Google
//! expects it in the token request even though PKCE provides the protection,
//! so it is included. Scope starts at `drive.readonly` (download-only).

use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};

use futures::StreamExt;

use oauth2::basic::BasicClient;
use oauth2::{
    AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, PkceCodeChallenge, PkceCodeVerifier,
    RedirectUrl, RefreshToken, Scope, TokenResponse, TokenUrl,
};
use opendal::Operator;
use opendal::services::Gdrive;
use qdm_core::{AuthState, ContentHash, InteractionKind, ProviderKind, RemoteFile};

use crate::CloudError;
use crate::credentials::{self, Credential};
use crate::error::from_opendal;
use crate::loopback::LoopbackRedirect;
use crate::provider::{AuthOutcome, ByteStream, CloudProvider};
use crate::token::{OAuthTokenManager, RefreshError, RefreshedTokens, TokenRefresher, TokenStore};

pub const DRIVE_READONLY_SCOPE: &str = "https://www.googleapis.com/auth/drive.readonly";
const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
/// Production token endpoint (pass this as `token_url` when wiring the app).
pub const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

fn map_token_err<E: std::fmt::Display + std::error::Error>(err: oauth2::RequestTokenError<E, oauth2::basic::BasicErrorResponse>) -> RefreshError {
    use oauth2::RequestTokenError::*;
    match err {
        ServerResponse(resp) => {
            let code = resp.error().as_ref();
            if code == "invalid_grant" || code == "invalid_client" {
                RefreshError::InvalidGrant(resp.error_description().cloned().unwrap_or_else(|| code.to_string()))
            } else {
                RefreshError::Transient(format!("{code}: {}", resp.error_description().cloned().unwrap_or_default()))
            }
        }
        other => RefreshError::Transient(other.to_string()),
    }
}

pub struct GoogleRefresher {
    client_id: String,
    client_secret: String,
    token_url: String,
}

#[async_trait::async_trait]
impl TokenRefresher for GoogleRefresher {
    async fn refresh(&self, refresh_token: &str) -> Result<RefreshedTokens, RefreshError> {
        let client = BasicClient::new(ClientId::new(self.client_id.clone()))
            .set_token_uri(TokenUrl::new(self.token_url.clone()).map_err(|e| RefreshError::Transient(e.to_string()))?)
            .set_client_secret(ClientSecret::new(self.client_secret.clone()));
        let result = client
            .exchange_refresh_token(&RefreshToken::new(refresh_token.to_string()))
            .request_async(&oauth2::reqwest::Client::new())
            .await
            .map_err(map_token_err)?;
        Ok(RefreshedTokens {
            access_token: result.access_token().secret().clone(),
            refresh_token: result.refresh_token().map(|t| t.secret().clone()),
            expires_in: result.expires_in().map(|d| d.as_secs() as i64),
        })
    }
}

pub struct GoogleProvider {
    account_id: String,
    client_id: String,
    client_secret: String,
    token_url: String,
    manager: Arc<OAuthTokenManager>,
    context: Option<opendal::OperationContext>,
}

impl GoogleProvider {
    pub fn from_credential(
        account_id: impl Into<String>,
        client_id: impl Into<String>,
        client_secret: impl Into<String>,
        credential: Credential,
        token_url: impl Into<String>,
        store: Arc<dyn TokenStore>,
    ) -> Result<Self, CloudError> {
        let account_id = account_id.into();
        let client_id = client_id.into();
        let client_secret = client_secret.into();
        let token_url = token_url.into();
        let auth_state = Arc::new(StdMutex::new(AuthState::Authenticated));
        let refresher = Arc::new(GoogleRefresher {
            client_id: client_id.clone(),
            client_secret: client_secret.clone(),
            token_url: token_url.clone(),
        });
        let manager = Arc::new(OAuthTokenManager::new(account_id.clone(), credential, refresher, store, auth_state)?);
        Ok(Self { account_id, client_id, client_secret, token_url, manager, context: None })
    }

    pub fn with_operator_context(mut self, context: opendal::OperationContext) -> Self {
        self.context = Some(context);
        self
    }

    fn client(&self, redirect_uri: &str) -> Result<BasicClient<oauth2::EndpointSet, oauth2::EndpointNotSet, oauth2::EndpointNotSet, oauth2::EndpointNotSet, oauth2::EndpointSet>, CloudError> {
        Ok(BasicClient::new(ClientId::new(self.client_id.clone()))
            .set_auth_uri(AuthUrl::new(GOOGLE_AUTH_URL.to_string()).map_err(|e| CloudError::Permanent(e.to_string()))?)
            .set_token_uri(TokenUrl::new(self.token_url.clone()).map_err(|e| CloudError::Permanent(e.to_string()))?)
            .set_redirect_uri(RedirectUrl::new(redirect_uri.to_string()).map_err(|e| CloudError::Permanent(e.to_string()))?)
            .set_client_secret(ClientSecret::new(self.client_secret.clone())))
    }

    /// Begin PKCE authorization: returns the browser URL, the loopback
    /// listener, and the PKCE verifier needed for the code exchange.
    pub fn begin_auth(&self) -> Result<(String, LoopbackRedirect, PkceCodeVerifier), CloudError> {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let state = CsrfToken::new_random();
        let redirect = LoopbackRedirect::start(state.secret().clone())?;
        let client = self.client(&redirect.redirect_uri())?;
        let (url, _csrf) = client
            .authorize_url(|| state)
            .add_scope(Scope::new(DRIVE_READONLY_SCOPE.to_string()))
            .set_pkce_challenge(challenge)
            .url();
        Ok((url.to_string(), redirect, verifier))
    }

    pub async fn exchange_code(&self, code: &str, verifier: PkceCodeVerifier, redirect_uri: &str) -> Result<Credential, CloudError> {
        let client = self.client(redirect_uri)?;
        let result = client
            .exchange_code(AuthorizationCode::new(code.to_string()))
            .set_pkce_verifier(verifier)
            .request_async(&oauth2::reqwest::Client::new())
            .await
            .map_err(|e| CloudError::Auth(format!("google code exchange failed: {e}")))?;
        let credential = Credential::OAuth {
            access_token: result.access_token().secret().clone(),
            refresh_token: result.refresh_token().map(|t| t.secret().clone()),
            expires_at: result.expires_in().map(|d| chrono::Utc::now().timestamp() + d.as_secs() as i64),
        };
        credentials::save_credential(&self.account_id, &credential)?;
        Ok(credential)
    }

    /// Secondary device-flow path for headless environments. Returns the
    /// verification URL and user code the user enters in their browser.
    pub async fn begin_device_flow(&self) -> Result<InteractionKind, CloudError> {
        use oauth_device_flows::{DeviceFlow, DeviceFlowConfig, Provider};
        let config = DeviceFlowConfig::new()
            .client_id(self.client_id.clone())
            .client_secret(self.client_secret.clone())
            .scopes(vec![DRIVE_READONLY_SCOPE.to_string()]);
        let mut flow = DeviceFlow::new(Provider::Google, config)
            .map_err(|e| CloudError::Permanent(format!("device flow config: {e}")))?;
        let resp = flow.initialize().await.map_err(|e| CloudError::TransientNetwork(format!("device flow init: {e}")))?;
        Ok(InteractionKind::DeviceCode {
            verification_url: resp.verification_uri.to_string(),
            user_code: resp.user_code.clone(),
        })
    }

    async fn operator(&self) -> Result<Operator, CloudError> {
        let token = self.manager.access_token().await?;
        let op = Operator::new(Gdrive::default().access_token(&token).root("/"))
            .map_err(|e| CloudError::Permanent(format!("cannot build Gdrive operator: {e}")))?;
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
impl CloudProvider for GoogleProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::GoogleDrive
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
                let (url, _redirect, _verifier) = self.begin_auth()?;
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
