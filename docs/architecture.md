# Architecture

## Workspace layout

A Cargo workspace of seven crates (directories under `crates/`). Package names
are prefixed `qdm-` and library names `qdm_` so the domain crate does not shadow
the built-in `core`:

| Crate | Role |
|---|---|
| `app` (`qdm-app`) | Binary entry point, lifecycle, startup checks, wiring. |
| `core` (`qdm-core`) | Domain models: `RemoteFile`, `DownloadTask`, `ProviderAccount`, and the download/auth state machines. |
| `cloud` (`qdm-cloud`) | Provider abstraction over OpenDAL, authentication orchestration, token lifecycle. |
| `download` (`qdm-download`) | Queue policy above `gosh-dl`. |
| `media` (`qdm-media`) | Format detection, preview, `MediaPlayer` trait. |
| `ui` (`qdm-ui`) | Native UI (egui + cosmic-text), i18n, fonts. |
| `telemetry` (`qdm-telemetry`) | `tracing` setup, daily rotation, optional OTLP, logged-spawn helper. |

## Provider abstraction

Every provider implements `cloud::provider::CloudProvider`:

```rust
trait CloudProvider {
    fn kind(&self) -> ProviderKind;
    fn account_id(&self) -> &str;
    async fn authenticate(&self) -> Result<AuthOutcome, CloudError>;
    async fn list(&self, path: &str) -> Result<Vec<RemoteFile>, CloudError>;
    async fn stat(&self, path: &str) -> Result<RemoteFile, CloudError>;
    async fn open_read(&self, path: &str) -> Result<ByteStream, CloudError>;
}
```

**All data operations go through an `opendal::Operator`.** No per-provider REST
clients are written for listing/stat/read. OpenDAL collapses the providers'
error models into one `opendal::Error`, which `cloud::error::from_opendal` maps
into the unified `CloudError` taxonomy:

- `Auth` — HTTP 401 (or permission denial); triggers reactive refresh / pause.
- `NotFound`
- `RateLimited { retry_after }` — pause until elapsed; never consumes a retry.
- `TransientNetwork` — exponential backoff.
- `Permanent` — immediate failure.

`AuthOutcome` is `Authenticated`, `NeedsUserInteraction(InteractionKind)`, or
`NeedsReauthentication`. `InteractionKind` distinguishes `BrowserRedirect`,
`DeviceCode { verification_url, user_code }`, and `AppSpecificPassword`.

## Credential model

Credentials live **only** in the OS credential store (Linux Secret Service via
`keyring` 3.6.x, `async-secret-service` + `crypto-rust` features). Nothing is
written to TOML/JSON/YAML config.

- `Credential::OAuth { access_token, refresh_token, expires_at }` for Google
  Drive, OneDrive, Dropbox.
- `Credential::Basic { username, password }` for iCloud (app-specific password).
  The OpenDAL `Operator` hides this difference from `core` and `download`.

A startup self-test writes a sentinel, reads it back, and deletes it. A
cross-process probe (`app/tests/keyring_persistence.rs`) reads the sentinel from
a *separate process* to prove the store is persistent, not `keyring`'s in-memory
mock. If the round-trip fails the app refuses to start.

### Token lifecycle (`cloud::token::OAuthTokenManager`)

- Proactive refresh when fewer than **60 seconds** remain.
- Reactive refresh on any 401 (`force_refresh`).
- A per-account `tokio::sync::Mutex` serialises refreshes so concurrent tasks
  observing a 401 trigger exactly one refresh.
- Access token, refresh token, and expiry are persisted **together in one
  keyring record**, so a refresh can never leave a torn state. Persistence
  happens *before* the new tokens are adopted in memory; a crash in that window
  leaves the previous credential intact, and `OAuthTokenManager::load` is the
  explicit recovery path that reuses the old refresh token.
- HTTP 400/401 from a refresh endpoint (`invalid_grant`) marks the account
  `NeedsReauthentication`; tasks stop scheduling and local files are never
  deleted.

### Dropbox specifics

OpenDAL's Dropbox backend, given an **access token only**, treats it as
non-expiring (`expires_at = Timestamp::MAX`) and never refreshes internally.
This lets `OAuthTokenManager` own refresh discipline and rebuild the Operator
with fresh tokens. The initial PKCE authorization and the refresh exchange use
`dropbox-sdk` (`Oauth2Type::PKCE`, `Authorization`, `PkceCode`). A thin pluggable
reqwest transport (`DropboxHttpClient`) carries the SDK's OAuth calls; the SDK
explicitly supports custom HTTP clients, and this seam lets integration tests
route the real SDK exchange at a mock server.

> Note: OpenDAL's Dropbox metadata does not surface Dropbox's `content_hash`,
> so checksum verification falls back to locally computed SHA-256 (see the
> download checksum policy).

## OpenDAL feature gap (reported, not silently replaced)

The brief lists `services-icloud`; **OpenDAL 0.60 has no such feature**. iCloud
Drive is WebDAV with an app-specific password, so the OpenDAL-native path is
`services-webdav` with HTTP Basic credentials. Every iCloud operation still goes
through an `opendal::Operator`; no handwritten REST client is introduced.

## Telemetry

`telemetry::init` installs a daily rolling file writer (`tracing-appender`), an
`EnvFilter` from `RUST_LOG` (default `info` for app crates, `warn` for deps), and
— only when `OTLP_ENDPOINT` is set — an OTLP trace layer (HTTP/proto, async
reqwest, 5s export timeout) that never blocks startup. `telemetry::spawn_logged`
wraps every background task so a failing future is always logged with a task
name and correlation ID. Secrets are never logged; `telemetry::redact` formats
sensitive header/query values.

## Download policy layer (`download`)

`gosh-dl` owns range requests, resume, ETag/Last-Modified validation, priority
queues, concurrency, and MD5/SHA-256 verification. The crate adds policy above
it:

- `manager::DownloadManager` wraps the engine. `add` runs a **disk-space
  preflight** (`space::available_bytes` via `statvfs`, reserving a margin for
  unknown sizes). `finalize` enforces the **checksum policy**: a task is only
  `Verified` after `engine.verify` succeeds; otherwise `ChecksumFailed`. Files
  without a provider hash get a computed SHA-256 stored in a durable local
  metadata store (`metadata::MetadataStore`) for future integrity checks.
- `policy` holds pure, unit-tested logic: retry classification
  (`RateLimited` → pause until `Retry-After`, **no retry consumed**;
  `TransientNetwork` → exponential backoff; `Permanent` → fail; `Auth` → pause),
  time windows (including overnight), adaptive concurrency (start at 1, rise
  only while throughput improves, cap 4 per account), and checksum mapping.
- `scheduler::Scheduler<C: Clock>` applies those decisions to per-task state
  with a `Clock` seam (`SystemClock` / `FakeClock`) so timing is deterministic in
  tests. Disk-full (`ENOSPC`/`StorageFull`) pauses the task as resumable, never
  terminal.
- `queue::Queue` ties the manager, scheduler, and per-account adaptive
  concurrency together.

OpenDAL's Dropbox metadata does not surface Dropbox's `content_hash`, so
verification falls back to locally computed SHA-256.

## Media (`media`)

- `detect` classifies by **magic bytes** (`infer`), never by extension.
- `preview` decodes image thumbnails (`image`) and extracts text documents; no
  embedded browser.
- `player::MediaPlayer` exposes only `open/play/pause/seek/stop` (plus read-only
  state) so the engine is swappable. `AlhazenPlayer` adapts alhazen-core; `stop`
  is pause-then-drop (alhazen has no explicit stop). See
  [media-decision.md](media-decision.md).

## UI (`ui`)

- `renderer::UiRenderer` isolates the backend behind a trait (the brief's
  fallback clause for pre-alpha renderers). `EguiRenderer` is the default —
  native widgets, no webview. Panels switch to right-to-left layout for Arabic.
- `i18n` provides `ar`/`en` catalogues with runtime switching and locale
  detection; a completeness test guarantees every key has both languages.
- `text` is the Arabic/English pipeline: `cosmic-text` (swash) provides
  contextual shaping, bidi resolution, and line breaking. Noto Naskh Arabic is
  bundled (`assets/`, OFL 1.1) with Fontconfig system fallback. A golden-image
  test pins the RTL rendering pixel-for-pixel.
