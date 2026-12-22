//! Phase 3 verification (OneDrive): the registered redirect URI matches the
//! loopback port allocation strategy, graph-rs-sdk PKCE verifier bounds, and
//! exactly one refresh under three concurrent 401s.
//!
//! graph-rs-sdk's token endpoint is hardcoded to the Microsoft identity
//! platform, so the refresh-discipline test exercises the provider-agnostic
//! `OAuthTokenManager` (the same mechanism OneDrive uses) with a mock refresher.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use graph_rs_sdk::identity::{GenPkce, ProofKeyCodeExchange};
use qdm_core::AuthState;
use qdm_cloud::credentials::Credential;
use qdm_cloud::onedrive::OneDriveProvider;
use qdm_cloud::token::{OAuthTokenManager, RefreshError, RefreshedTokens, TokenRefresher, TokenStore};
use qdm_cloud::CloudError;

const CLIENT_ID: &str = "11111111-2222-3333-4444-555555555555";

struct MemStore(Mutex<Option<Credential>>);
impl TokenStore for MemStore {
    fn save(&self, _: &str, c: &Credential) -> Result<(), CloudError> {
        *self.0.lock().unwrap() = Some(c.clone());
        Ok(())
    }
    fn load(&self, _: &str) -> Result<Credential, CloudError> {
        self.0.lock().unwrap().clone().ok_or(CloudError::Auth("empty".into()))
    }
}

#[test]
fn redirect_uri_matches_loopback_port_strategy() {
    let store = Arc::new(MemStore(Mutex::new(None)));
    let provider = OneDriveProvider::from_credential(
        "onedrive-test",
        CLIENT_ID,
        Credential::OAuth { access_token: "a".into(), refresh_token: Some("r".into()), expires_at: Some(chrono::Utc::now().timestamp() + 3600) },
        store,
    )
    .unwrap();

    let (url, redirect, _pkce) = provider.begin_auth().unwrap();
    let parsed = url::Url::parse(&url).unwrap();
    let redirect_param = parsed
        .query_pairs()
        .find(|(k, _)| k == "redirect_uri")
        .map(|(_, v)| v.into_owned())
        .expect("redirect_uri present in authorization URL");
    assert_eq!(redirect_param, redirect.redirect_uri());
    assert!(redirect_param.starts_with("http://127.0.0.1:"));
    assert!(redirect_param.ends_with("/callback"));
    assert!(redirect_param.contains(&redirect.port().to_string()));
}

#[test]
fn graph_pkce_verifier_within_bounds() {
    for _ in 0..64 {
        let pkce = ProofKeyCodeExchange::oneshot().unwrap();
        let len = pkce.code_verifier.len();
        assert!((43..=128).contains(&len), "verifier length {len} out of bounds");
        assert_eq!(pkce.code_challenge_method, "S256");
    }
}

struct CountingRefresher(AtomicUsize);
#[async_trait::async_trait]
impl TokenRefresher for CountingRefresher {
    async fn refresh(&self, _rt: &str) -> Result<RefreshedTokens, RefreshError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(RefreshedTokens { access_token: "new".into(), refresh_token: Some("r2".into()), expires_in: Some(3600) })
    }
}

#[tokio::test]
async fn expired_token_triggers_exactly_one_refresh_under_concurrent_401s() {
    let refresher = Arc::new(CountingRefresher(AtomicUsize::new(0)));
    let store = Arc::new(MemStore(Mutex::new(None)));
    let auth_state = Arc::new(Mutex::new(AuthState::Authenticated));
    let cred = Credential::OAuth {
        access_token: "expired".into(),
        refresh_token: Some("r".into()),
        expires_at: Some(chrono::Utc::now().timestamp() - 10),
    };
    let manager = Arc::new(OAuthTokenManager::new("onedrive-test", cred, refresher.clone(), store, auth_state).unwrap());

    let mut handles = Vec::new();
    for _ in 0..3 {
        let m = manager.clone();
        handles.push(tokio::spawn(async move { m.access_token().await.unwrap() }));
    }
    for h in handles {
        assert_eq!(h.await.unwrap(), "new");
    }
    assert_eq!(refresher.0.load(Ordering::SeqCst), 1, "three concurrent 401s must trigger exactly one refresh");
}
