//! Phase 3 verification (Google Drive): PKCE bounds + S256, full code exchange
//! yielding a refresh token, a successful silent refresh, and revocation
//! handling — against a mocked Google token endpoint.

use std::sync::{Arc, Mutex};

use base64::Engine;
use oauth2::PkceCodeChallenge;
use qdm_cloud::credentials::Credential;
use qdm_cloud::gdrive::GoogleProvider;
use qdm_cloud::provider::{AuthOutcome, CloudProvider};
use qdm_cloud::token::TokenStore;
use qdm_cloud::CloudError;
use serde_json::json;
use sha2::{Digest, Sha256};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn provider(server: &MockServer, store: Arc<MemStore>, expires_at: i64) -> GoogleProvider {
    GoogleProvider::from_credential(
        "gdrive-test",
        "client-id.apps.googleusercontent.com",
        "client-secret",
        Credential::OAuth { access_token: "old".into(), refresh_token: Some("refresh-1".into()), expires_at: Some(expires_at) },
        format!("{}/token", server.uri()),
        store,
    )
    .unwrap()
}

#[test]
fn pkce_verifier_bounds_and_s256() {
    for _ in 0..64 {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let v = verifier.secret();
        assert!((43..=128).contains(&v.len()), "verifier length {} out of bounds", v.len());
        assert!(v.chars().all(|c| c.is_ascii_alphanumeric() || "-._~".contains(c)));
        let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes()));
        assert_eq!(challenge.as_str(), expected);
    }
}

#[tokio::test]
async fn code_exchange_yields_refresh_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=authorization_code"))
        .and(body_string_contains("code_verifier="))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "access-1",
            "refresh_token": "refresh-1",
            "expires_in": 3600,
            "token_type": "Bearer"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let store = Arc::new(MemStore(Mutex::new(None)));
    let p = provider(&server, store, now() + 3600);
    let (_challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let cred = p.exchange_code("auth-code", verifier, "http://127.0.0.1:4567/callback").await.unwrap();

    // Google's desktop flow must include the client_secret (body or Basic auth).
    let reqs = server.received_requests().await.unwrap();
    let body = String::from_utf8_lossy(&reqs[0].body);
    let basic_secret = reqs[0]
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).contains(":client-secret"))
        .unwrap_or(false);
    assert!(body.contains("client_secret=client-secret") || basic_secret, "client_secret must be sent");

    match cred {
        Credential::OAuth { access_token, refresh_token, .. } => {
            assert_eq!(access_token, "access-1");
            assert_eq!(refresh_token.as_deref(), Some("refresh-1"));
        }
        _ => panic!("expected OAuth credential"),
    }
}

#[tokio::test]
async fn silent_refresh_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=refresh-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "access-2",
            "expires_in": 3600,
            "token_type": "Bearer"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let store = Arc::new(MemStore(Mutex::new(None)));
    let p = provider(&server, store.clone(), now() - 10);
    assert!(matches!(p.authenticate().await.unwrap(), AuthOutcome::Authenticated));
    match store.load("gdrive-test").unwrap() {
        Credential::OAuth { access_token, .. } => assert_eq!(access_token, "access-2"),
        _ => panic!("expected OAuth credential"),
    }
}

#[tokio::test]
async fn revoked_refresh_marks_needs_reauthentication() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": "invalid_grant",
            "error_description": "Token has been expired or revoked."
        })))
        .mount(&server)
        .await;

    let store = Arc::new(MemStore(Mutex::new(None)));
    let p = provider(&server, store, now() - 10);
    let outcome = p.authenticate().await.unwrap();
    assert!(matches!(outcome, AuthOutcome::NeedsReauthentication { .. }), "revoked grant must require reauth, got {outcome:?}");
}
