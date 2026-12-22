# Authentication

Authentication is the highest-risk area. Every flow below uses PKCE where the
provider supports it, a loopback redirect with a one-shot local listener, and
stores all tokens in the OS credential store. MFA/2FA is always delegated to the
provider's own web page or device-flow page; the application never implements
TOTP/SMS and only polls for completion.

## Common requirements

1. **PKCE** for every OAuth flow that supports it. A fresh `code_verifier`
   (43–128 chars, unreserved set) per request; `code_challenge` = S256; never
   reused. Dropbox uses `dropbox_sdk::oauth2::PkceCode` (125-char verifier);
   Google uses the `oauth2` crate's `PkceCodeVerifier::new_random()`.
2. **Loopback redirect**: `http://127.0.0.1:{ephemeral_port}/callback` with a
   one-shot listener (`cloud::loopback::LoopbackRedirect`). No custom URI scheme
   unless required; no implicit flow.
3. **Token storage**: keyring only. Startup sentinel self-test plus a
   cross-process persistence probe; refuse to start if the store is mocked or
   unavailable.
4. **Refresh discipline**: proactive at <60s remaining, reactive on 401,
   serialised per account with a mutex.
5. **Revocation**: HTTP 400/401 from a refresh endpoint →
   `NeedsReauthentication`, non-blocking banner, stop scheduling. Never delete
   local files on auth failure.
6. **CSRF**: the loopback listener validates the returned `state` against the
   value sent. The SDKs pass `state` through but do not validate it; we do.

## Google Drive

- OAuth 2.0 for Desktop Apps, authorization-code + PKCE, loopback redirect.
- Google's desktop registration still returns a `client_secret`; Google expects
  it in the token request even though PKCE provides the protection, so it is
  included from the downloaded client configuration (stored in keyring).
- Scope: start with `https://www.googleapis.com/auth/drive.readonly`
  (download-only). Add write scopes only when upload/two-way sync lands. Do not
  request the full `drive` scope unless strictly required.
- Device flow (`oauth-device-flows`) is a secondary "sign in with a code" path
  for headless/locked-down environments; it also requires the `client_secret`.
- Library: the `oauth2` crate for the code+PKCE exchange (no specified crate
  provides Google's desktop code flow; using a mature library is not a
  handwritten OAuth client). Data operations go through OpenDAL `services-gdrive`.
- Tests: fresh authorization yields a refresh token and a later refresh succeeds
  without interaction; a revoked refresh token → `NeedsReauthentication`
  without panic; PKCE verifier bounds and S256 challenge correctness.

## Microsoft OneDrive

- `graph-rs-sdk` authorization-code + PKCE for interactive desktop sign-in
  (Entra and personal accounts). MFA happens in the browser sign-in experience;
  we never intercept or automate it.
- If the `interactive-auth` feature is used, its `wry`/`tao` webview is an
  **authentication-only** window created for sign-in and torn down immediately
  after; it never renders the main UI. The default path uses the system browser
  + loopback redirect instead.
- `invalid_grant` (conditional access / password change) →
  `NeedsReauthentication`.
- Tests: the registered redirect URI matches the loopback port allocation
  strategy; an expired access token triggers exactly one refresh even when three
  concurrent tasks observe the 401.

## Dropbox

- `dropbox-sdk` PKCE flow (`Oauth2Type::PKCE(PkceCode)`), not the legacy
  client-secret refresh path.
- Short-lived access tokens (4h). Refresh at <60s and on 401. Dropbox may rotate
  refresh tokens; the new refresh token is persisted atomically (single keyring
  record with the access token) before the new access token is used.
- Tests: a simulated crash after refresh but before persistence recovers using
  the old refresh token via the explicit `OAuthTokenManager::load` path; the
  OAuth `state` parameter is validated on callback (CSRF).

## iCloud

There is no general-purpose public OAuth API for iCloud Drive. The reliable path
is **WebDAV with an app-specific password**:

- The user must enable two-factor authentication on their Apple Account, visit
  `account.apple.com`, generate an app-specific password, and paste it into the
  app. The settings screen explains this in plain Arabic and English with a link
  to Apple's account page. A regular Apple Account password is rejected with a
  message instructing the user to generate an app-specific password.
- The app-specific password is stored in keyring (`Credential::Basic`), never in
  a config file.
- WebDAV authenticates with HTTP Basic over TLS (Apple ID + app-specific
  password) through OpenDAL `services-webdav`.
- Apple limits app-specific passwords (~25) and revokes them all when the
  primary password changes. On auth failure we do not retry indefinitely; we
  surface "regenerate your app-specific password".
- Some accounts relocate to partition hosts after login. The client follows
  redirects to the assigned host, caches the resolved host for the session, and
  re-resolves on 401.
- iCloud has no OAuth token to refresh; the app-specific password is the
  credential.
- Tests: the WebDAV client follows a partition-host redirect and succeeds on the
  second request; a 401 produces `NeedsReauthentication` with a message that
  specifically mentions app-specific passwords.
