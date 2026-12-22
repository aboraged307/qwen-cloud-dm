//! Phase 1 verification: a mocked OAuth server exercises the full Dropbox
//! PKCE exchange, token refresh, and a 401 recovery — all through the real
//! `dropbox-sdk` and OpenDAL code paths.

use std::sync::{Arc, Mutex};

use dropbox_sdk::oauth2::PkceCode;
use http::{Request, Response};
use opendal::{Buffer, HttpBody, HttpTransport, HttpTransporter, OperationContext};
use qdm_cloud::credentials::Credential;
use qdm_cloud::dropbox::{DropboxHttpClient, DropboxProvider};
use qdm_cloud::provider::{AuthOutcome, CloudProvider};
use qdm_cloud::token::TokenStore;
use qdm_cloud::CloudError;
use serde_json::json;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// In-memory store so refresh tests do not touch the real credential store.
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

fn oauth_credential(access: &str, refresh: &str, expires_at: i64) -> Credential {
    Credential::OAuth {
        access_token: access.into(),
        refresh_token: Some(refresh.into()),
        expires_at: Some(expires_at),
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[tokio::test]
async fn full_pkce_exchange_against_mock_server() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .and(body_string_contains("grant_type=authorization_code"))
        .and(body_string_contains("code_verifier="))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "access-1",
            "refresh_token": "refresh-1",
            "expires_in": 14400,
            "token_type": "bearer"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let http = DropboxHttpClient::new(server.uri());
    let store = Arc::new(MemStore(Mutex::new(None)));
    let provider = DropboxProvider::from_credential(
        "pkce-test",
        "client-id",
        oauth_credential("placeholder", "placeholder", now() + 3600),
        http,
        store,
    )
    .unwrap();

    let pkce = PkceCode::new();
    let verifier = pkce.code.clone();
    let credential = provider
        .exchange_code("the-auth-code", pkce, "http://127.0.0.1:4567/callback")
        .await
        .expect("PKCE exchange must succeed");

    match credential {
        Credential::OAuth { access_token, refresh_token, .. } => {
            assert_eq!(access_token, "access-1");
            assert_eq!(refresh_token.as_deref(), Some("refresh-1"));
        }
        _ => panic!("expected OAuth credential"),
    }

    // The real SDK must have sent our verifier and the authorization code.
    let requests = server.received_requests().await.unwrap();
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(body.contains(&format!("code_verifier={verifier}")), "verifier not sent: {body}");
    assert!(body.contains("code=the-auth-code"));
    assert!(body.contains("client_id=client-id"));
}

#[tokio::test]
async fn expired_token_refreshes_against_mock_server() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=refresh-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "access-2",
            "expires_in": 14400,
            "token_type": "bearer"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let store = Arc::new(MemStore(Mutex::new(None)));
    let provider = DropboxProvider::from_credential(
        "refresh-test",
        "client-id",
        oauth_credential("expired-access", "refresh-1", now() - 10),
        DropboxHttpClient::new(server.uri()),
        store.clone(),
    )
    .unwrap();

    let outcome = provider.authenticate().await.unwrap();
    assert!(matches!(outcome, AuthOutcome::Authenticated));

    // The refreshed token must have been persisted atomically.
    let persisted = store.load("refresh-test").unwrap();
    match persisted {
        Credential::OAuth { access_token, refresh_token, .. } => {
            assert_eq!(access_token, "access-2");
            assert_eq!(refresh_token.as_deref(), Some("refresh-1"));
        }
        _ => panic!("expected OAuth credential"),
    }
}

/// Mock OpenDAL transport: the data endpoint rejects the old token with 401
/// and accepts the refreshed token.
struct ListTransport;

fn http_response(status: u16, body: String) -> opendal::Result<Response<HttpBody>> {
    let len = body.len() as u64;
    Ok(Response::builder()
        .status(status)
        .header("content-length", len)
        .body(HttpBody::new(futures::stream::iter([Ok(Buffer::from(body))]), Some(len)))
        .unwrap())
}

impl HttpTransport for ListTransport {
    async fn fetch(&self, req: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        let path = req.uri().path().to_string();
        if path.ends_with("/files/list_folder") {
            let auth = req.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
            if auth == "Bearer access-2" {
                let body = json!({
                    "entries": [{
                        ".tag": "file",
                        "name": "a.txt",
                        "path_display": "/a.txt",
                        "path_lower": "/a.txt",
                        "id": "id:1",
                        "size": 10,
                        "client_modified": "2024-01-01T00:00:00Z"
                    }],
                    "cursor": "c",
                    "has_more": false
                })
                .to_string();
                http_response(200, body)
            } else {
                http_response(401, json!({"error_summary": "invalid_access_token/"}).to_string())
            }
        } else {
            panic!("unexpected OpenDAL request to {path}");
        }
    }
}

#[tokio::test]
async fn data_401_triggers_refresh_and_retry() {
    // OAuth refresh endpoint issues the new token.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "access-2",
            "expires_in": 14400,
            "token_type": "bearer"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let store = Arc::new(MemStore(Mutex::new(None)));
    // Token looks fresh (future expiry) so there is no proactive refresh, but
    // the server rejects it — forcing the reactive 401 path.
    let provider = DropboxProvider::from_credential(
        "recovery-test",
        "client-id",
        oauth_credential("old-token", "refresh-1", now() + 3600),
        DropboxHttpClient::new(server.uri()),
        store,
    )
    .unwrap()
    .with_operator_context(OperationContext::new().with_http_transport(HttpTransporter::new(ListTransport)));

    let files = provider.list("/").await.expect("list must recover from 401");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].name, "a.txt");
    assert_eq!(files[0].size, Some(10));
}
