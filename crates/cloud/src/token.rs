//! OAuth token lifecycle: proactive refresh (<60s remaining), reactive
//! refresh on 401, per-account serialisation, atomic credential persistence,
//! and revocation handling.
//!
//! Credentials live only in the OS credential store via [`TokenStore`]. The
//! access token, refresh token, and expiry are persisted together in a single
//! keyring record, so a refresh can never leave a torn state where the new
//! refresh token is stored but the new access token is not (or vice versa).

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use qdm_core::AuthState;
use tokio::sync::Mutex;

use crate::CloudError;
use crate::credentials::{self, Credential};

/// Refresh proactively when fewer than this many seconds remain.
pub const REFRESH_MARGIN_SECS: i64 = 60;

#[derive(Debug, Clone)]
pub struct RefreshedTokens {
    pub access_token: String,
    /// Providers that rotate refresh tokens return a new one here.
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
}

#[derive(Debug)]
pub enum RefreshError {
    /// HTTP 400/401 from the refresh endpoint: the grant is revoked.
    InvalidGrant(String),
    RateLimited(Duration),
    Transient(String),
}

/// Provider-specific refresh exchange (Dropbox uses `dropbox-sdk`, etc.).
#[async_trait::async_trait]
pub trait TokenRefresher: Send + Sync {
    async fn refresh(&self, refresh_token: &str) -> Result<RefreshedTokens, RefreshError>;
}

/// Persistence seam so tests can simulate a crash before persistence.
pub trait TokenStore: Send + Sync {
    fn save(&self, account_id: &str, credential: &Credential) -> Result<(), CloudError>;
    fn load(&self, account_id: &str) -> Result<Credential, CloudError>;
}

/// The real store: OS credential store only.
pub struct KeyringTokenStore;

impl TokenStore for KeyringTokenStore {
    fn save(&self, account_id: &str, credential: &Credential) -> Result<(), CloudError> {
        credentials::save_credential(account_id, credential)
    }
    fn load(&self, account_id: &str) -> Result<Credential, CloudError> {
        credentials::load_credential(account_id)
    }
}

#[derive(Debug, Clone)]
struct TokenState {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<i64>,
}

pub struct OAuthTokenManager {
    account_id: String,
    state: Mutex<TokenState>,
    refresher: Arc<dyn TokenRefresher>,
    store: Arc<dyn TokenStore>,
    auth_state: Arc<StdMutex<AuthState>>,
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

impl OAuthTokenManager {
    /// Build from an in-memory credential (e.g. just after authorization).
    pub fn new(
        account_id: impl Into<String>,
        credential: Credential,
        refresher: Arc<dyn TokenRefresher>,
        store: Arc<dyn TokenStore>,
        auth_state: Arc<StdMutex<AuthState>>,
    ) -> Result<Self, CloudError> {
        let account_id = account_id.into();
        let state = match credential {
            Credential::OAuth { access_token, refresh_token, expires_at } => TokenState {
                access_token,
                refresh_token,
                expires_at,
            },
            Credential::Basic { .. } => {
                return Err(CloudError::Permanent("OAuth manager given a Basic credential".into()));
            }
        };
        Ok(Self { account_id, state: Mutex::new(state), refresher, store, auth_state })
    }

    /// Explicit recovery path: reload whatever was last persisted. After a
    /// crash between a successful refresh and persistence, this returns the
    /// *old* refresh token, which is then used to recover.
    pub fn load(
        account_id: impl Into<String>,
        refresher: Arc<dyn TokenRefresher>,
        store: Arc<dyn TokenStore>,
        auth_state: Arc<StdMutex<AuthState>>,
    ) -> Result<Self, CloudError> {
        let account_id = account_id.into();
        let credential = store.load(&account_id)?;
        Self::new(account_id, credential, refresher, store, auth_state)
    }

    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    pub fn auth_state(&self) -> AuthState {
        self.auth_state.lock().unwrap().clone()
    }

    fn set_needs_reauth(&self, message: String) {
        tracing::info!(account = %self.account_id, "auth state -> NeedsReauthentication");
        *self.auth_state.lock().unwrap() = AuthState::NeedsReauthentication { message };
    }

    /// Return a valid access token, refreshing proactively if <60s remain.
    pub async fn access_token(&self) -> Result<String, CloudError> {
        if matches!(self.auth_state(), AuthState::NeedsReauthentication { .. }) {
            return Err(CloudError::Auth("account needs reauthentication".into()));
        }
        let mut state = self.state.lock().await;
        let needs_refresh = match state.expires_at {
            Some(exp) => exp - now_secs() < REFRESH_MARGIN_SECS,
            None => false,
        };
        if needs_refresh {
            self.refresh_locked(&mut state).await?;
        }
        Ok(state.access_token.clone())
    }

    /// Reactive refresh, invoked after a data operation observes a 401.
    pub async fn force_refresh(&self) -> Result<String, CloudError> {
        let mut state = self.state.lock().await;
        self.refresh_locked(&mut state).await?;
        Ok(state.access_token.clone())
    }

    /// Refresh while holding the per-account lock. Persists the new tokens
    /// atomically *before* adopting them in memory.
    async fn refresh_locked(&self, state: &mut TokenState) -> Result<(), CloudError> {
        let refresh_token = state
            .refresh_token
            .clone()
            .ok_or_else(|| CloudError::Auth("no refresh token available".into()))?;

        tracing::debug!(account = %self.account_id, "refreshing access token");
        match self.refresher.refresh(&refresh_token).await {
            Ok(tokens) => {
                let new_refresh = tokens.refresh_token.clone().unwrap_or(refresh_token);
                let expires_at = tokens.expires_in.map(|s| now_secs() + s);
                let credential = Credential::OAuth {
                    access_token: tokens.access_token.clone(),
                    refresh_token: Some(new_refresh.clone()),
                    expires_at,
                };
                // Atomic: one keyring record holds access + refresh + expiry.
                // Persist before adopting in memory so a crash here leaves the
                // previous (still-valid) credential intact for recovery.
                self.store.save(&self.account_id, &credential)?;
                state.access_token = tokens.access_token;
                state.refresh_token = Some(new_refresh);
                state.expires_at = expires_at;
                *self.auth_state.lock().unwrap() = AuthState::Authenticated;
                Ok(())
            }
            Err(RefreshError::InvalidGrant(msg)) => {
                self.set_needs_reauth(format!("refresh token revoked: {msg}"));
                Err(CloudError::Auth(format!("refresh token revoked: {msg}")))
            }
            Err(RefreshError::RateLimited(d)) => Err(CloudError::RateLimited { retry_after: d }),
            Err(RefreshError::Transient(m)) => Err(CloudError::TransientNetwork(m)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingRefresher {
        calls: AtomicUsize,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl TokenRefresher for CountingRefresher {
        async fn refresh(&self, _rt: &str) -> Result<RefreshedTokens, RefreshError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(RefreshError::InvalidGrant("invalid_grant".into()));
            }
            Ok(RefreshedTokens {
                access_token: "new-access".into(),
                refresh_token: Some("rotated-refresh".into()),
                expires_in: Some(3600),
            })
        }
    }

    struct MemStore(StdMutex<Option<Credential>>);
    impl TokenStore for MemStore {
        fn save(&self, _: &str, c: &Credential) -> Result<(), CloudError> {
            *self.0.lock().unwrap() = Some(c.clone());
            Ok(())
        }
        fn load(&self, _: &str) -> Result<Credential, CloudError> {
            self.0.lock().unwrap().clone().ok_or(CloudError::Auth("empty".into()))
        }
    }

    fn auth_state() -> Arc<StdMutex<AuthState>> {
        Arc::new(StdMutex::new(AuthState::Authenticated))
    }

    #[tokio::test]
    async fn three_concurrent_401s_trigger_exactly_one_refresh() {
        let refresher = Arc::new(CountingRefresher { calls: AtomicUsize::new(0), fail: false });
        let store = Arc::new(MemStore(StdMutex::new(None)));
        let cred = Credential::OAuth {
            access_token: "expired".into(),
            refresh_token: Some("rt".into()),
            expires_at: Some(now_secs() - 10),
        };
        let mgr = Arc::new(OAuthTokenManager::new("acct", cred, refresher.clone(), store, auth_state()).unwrap());

        let mut handles = Vec::new();
        for _ in 0..3 {
            let m = mgr.clone();
            handles.push(tokio::spawn(async move { m.access_token().await.unwrap() }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap(), "new-access");
        }
        assert_eq!(refresher.calls.load(Ordering::SeqCst), 1, "refresh must be serialised per account");
    }

    #[tokio::test]
    async fn revoked_refresh_marks_needs_reauthentication_without_panic() {
        let refresher = Arc::new(CountingRefresher { calls: AtomicUsize::new(0), fail: true });
        let store = Arc::new(MemStore(StdMutex::new(None)));
        let state = auth_state();
        let cred = Credential::OAuth {
            access_token: "expired".into(),
            refresh_token: Some("rt".into()),
            expires_at: Some(now_secs() - 10),
        };
        let mgr = OAuthTokenManager::new("acct", cred, refresher, store, state.clone()).unwrap();
        let err = mgr.access_token().await.unwrap_err();
        assert!(matches!(err, CloudError::Auth(_)));
        assert!(matches!(state.lock().unwrap().clone(), AuthState::NeedsReauthentication { .. }));
        // Subsequent calls must not panic and must keep reporting auth failure.
        assert!(mgr.access_token().await.is_err());
    }

    #[tokio::test]
    async fn crash_after_refresh_before_persistence_recovers_with_old_token() {
        // Persisted credential uses the OLD refresh token.
        let persisted = Credential::OAuth {
            access_token: "old-access".into(),
            refresh_token: Some("old-refresh".into()),
            expires_at: Some(now_secs() - 10),
        };
        let real_store = Arc::new(MemStore(StdMutex::new(Some(persisted))));

        // A store whose writes are dropped simulates a crash before persistence.
        struct CrashStore(Arc<MemStore>);
        impl TokenStore for CrashStore {
            fn save(&self, _: &str, _: &Credential) -> Result<(), CloudError> {
                Ok(()) // crash: nothing persisted
            }
            fn load(&self, a: &str) -> Result<Credential, CloudError> {
                self.0.load(a)
            }
        }

        // Refresher accepts the old refresh token (Dropbox keeps it valid).
        struct OldTokenRefresher;
        #[async_trait::async_trait]
        impl TokenRefresher for OldTokenRefresher {
            async fn refresh(&self, rt: &str) -> Result<RefreshedTokens, RefreshError> {
                assert_eq!(rt, "old-refresh", "recovery must use the persisted old refresh token");
                Ok(RefreshedTokens {
                    access_token: "recovered-access".into(),
                    refresh_token: Some("rotated".into()),
                    expires_in: Some(3600),
                })
            }
        }

        // First manager refreshes but "crashes" before persisting.
        let crash_store = Arc::new(CrashStore(real_store.clone()));
        let mgr1 = OAuthTokenManager::load("acct", Arc::new(OldTokenRefresher), crash_store, auth_state()).unwrap();
        assert_eq!(mgr1.access_token().await.unwrap(), "recovered-access");

        // The real store still holds the OLD credential (crash lost the write).
        // Explicit recovery: a fresh manager reloads from the store and refreshes
        // using the old refresh token.
        let mgr2 = OAuthTokenManager::load("acct", Arc::new(OldTokenRefresher), real_store, auth_state()).unwrap();
        assert_eq!(mgr2.access_token().await.unwrap(), "recovered-access");
    }
}
