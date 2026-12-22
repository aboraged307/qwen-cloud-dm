//! Phase 3 verification (iCloud): the WebDAV client follows a partition-host
//! redirect and succeeds on the second request; a 401 produces
//! `NeedsReauthentication` with an app-specific-password message; a regular
//! Apple Account password is rejected with guidance.

use qdm_cloud::icloud::{is_app_specific_password_format, ICloudProvider};
use qdm_cloud::provider::{AuthOutcome, CloudProvider};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const APP_PASSWORD: &str = "abcd-efgh-ijkl-mnop";

#[tokio::test]
async fn follows_partition_host_redirect_and_caches() {
    let server = MockServer::start().await;
    let partition = format!("{}/partition/", server.uri());
    Mock::given(method("PROPFIND"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", partition.as_str()))
        .expect(1)
        .mount(&server)
        .await;

    let provider = ICloudProvider::new("icloud-redirect", "user@icloud.com", APP_PASSWORD, server.uri()).unwrap();

    // First request follows the redirect to the partition host.
    let resolved = provider.resolve_endpoint().await.unwrap();
    assert_eq!(resolved, partition);

    // Second resolution uses the cached host: no new probe (expect(1) above).
    let resolved_again = provider.resolve_endpoint().await.unwrap();
    assert_eq!(resolved_again, partition);
}

#[tokio::test]
async fn unauthorized_yields_app_specific_password_reauth() {
    let server = MockServer::start().await;
    Mock::given(method("PROPFIND"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;

    let provider = ICloudProvider::new("icloud-401", "user@icloud.com", APP_PASSWORD, server.uri()).unwrap();
    let outcome = provider.authenticate().await.unwrap();
    match outcome {
        AuthOutcome::NeedsReauthentication { message } => {
            assert!(message.contains("app-specific password"), "message must mention app-specific passwords: {message}");
        }
        other => panic!("expected NeedsReauthentication, got {other:?}"),
    }
}

#[test]
fn regular_password_is_rejected_with_guidance() {
    assert!(!is_app_specific_password_format("MyRegularPassword123"));
    assert!(is_app_specific_password_format(APP_PASSWORD));
    let err = ICloudProvider::new("icloud-bad", "user@icloud.com", "MyRegularPassword123", "https://webdav.icloud.com")
        .err()
        .unwrap();
    let msg = err.to_string();
    assert!(msg.contains("app-specific password"), "must instruct generating an app-specific password: {msg}");
}
