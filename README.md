# qwen-cloud-dm

[![CI](https://github.com/aboraged307/qwen-cloud-dm/actions/workflows/ci.yml/badge.svg)](https://github.com/aboraged307/qwen-cloud-dm/actions/workflows/ci.yml)

A lightweight, native Linux desktop application (Rust) that synchronises with
and downloads files from **Google Drive, Microsoft OneDrive, Dropbox, and
iCloud**. No embedded browser/Electron/WebKit is used for the main UI; the
interface is native (egui) with full Arabic (RTL) and English text.

## Highlights

- **Unified storage layer** — every provider operation goes through an
  [Apache OpenDAL](https://opendal.apache.org/) `Operator`.
- **Resumable downloads** — [gosh-dl](https://crates.io/crates/gosh-dl) provides
  HTTP-range resume with ETag/Last-Modified validation, priority queues,
  bandwidth limits, and MD5/SHA-256 verification. A policy layer adds disk-space
  preflight, adaptive concurrency, time-window scheduling, and retry
  classification.
- **Secure authentication** — PKCE for every OAuth flow that supports it,
  loopback redirects, and tokens stored **only** in the OS credential store
  (Linux Secret Service via `keyring`). A startup self-test refuses to run if
  the store is unavailable or mocked.
- **Observability** — structured `tracing` logs with daily rotation and optional
  OTLP export; every background task failure is logged.
- **Media** — magic-byte format detection, image previews, and audio/video
  playback via [alhazen-core](https://crates.io/crates/alhazen-core) (pure Rust,
  no bundled FFmpeg). See [docs/media-decision.md](docs/media-decision.md).

## Build prerequisites (Linux, x86_64 or aarch64)

- **Rust 1.95+** (edition 2024). Install via [rustup](https://rustup.rs).
- **nasm** — required by the rav1d AV1 decoder on x86_64.
  `sudo apt-get install nasm` (or build it locally into `~/.local`).
- **ALSA headers** — `sudo apt-get install libasound2-dev` (audio output).
- **D-Bus + a Secret Service provider** — e.g. `gnome-keyring` or KWallet, running
  and unlocked in your session. The app refuses to start without a persistent
  credential store.
- **Fontconfig** — `libfontconfig1-dev` (system font fallback).

```bash
# Build everything
cargo build --workspace

# Run the app (launches the native UI after startup checks)
cargo run -p qdm-app

# Run the full verification suite (all phases)
cargo test --workspace
```

> If `nasm` is installed in a non-standard location (e.g. `~/.local/bin`), make
> sure it is on `PATH` when building: `export PATH="$HOME/.local/bin:$PATH"`.

## Registering OAuth applications

The app needs a *client ID* (and for Google, a *client secret*) from each
provider. These are public identifiers for your app registration — **not** your
personal password. The app stores the resulting tokens in your OS credential
store, never in a config file.

### Google Drive

1. Go to <https://console.cloud.google.com/> and sign in.
2. Create a project (top bar → project picker → **New Project**).
3. **APIs & Services → Library** → search **Google Drive API** → **Enable**.
4. **APIs & Services → OAuth consent screen**: choose **External**, fill in the
   app name and your email, and add the scope
   `https://www.googleapis.com/auth/drive.readonly` (download-only). Add your
   own Google account as a test user while the app is unverified.
5. **APIs & Services → Credentials → Create Credentials → OAuth client ID**:
   - Application type: **Desktop app**.
   - Click **Create**, then **Download JSON**. This file contains the
     `client_id` and `client_secret`.
6. In the app, choose **Sign in** for Google Drive and provide the downloaded
   client configuration. The app opens your browser for consent (PKCE + a
   loopback redirect), then stores the tokens in the credential store.

The app requests only `drive.readonly` for the first release. A **"Sign in with
a code"** device-flow option is available for headless machines.

### Microsoft OneDrive

1. Go to <https://entra.microsoft.com/> (or <https://portal.azure.com>) and sign
   in.
2. **App registrations → New registration**:
   - Name: anything (e.g. `qwen-cloud-dm`).
   - Supported account types: **Accounts in any organizational directory and
     personal Microsoft accounts** (so personal OneDrive works).
   - Redirect URI: platform **Public client/native (mobile & desktop)**, value
     `http://127.0.0.1/callback` (the app uses an ephemeral loopback port; see
     note below).
3. After creation, copy the **Application (client) ID**.
4. **Authentication** → ensure **Allow public client flows** is **Yes** (this
   enables the device-code/PKCE paths used on desktop).
5. **API permissions** → add **Microsoft Graph → Delegated → Files.Read** and
   **offline_access**.
6. In the app, choose **Sign in** for OneDrive and enter the client ID. Sign-in
   happens in your browser (including any multi-factor prompt); the app never
   sees your password or MFA code.

> Loopback ports: desktop OAuth uses `http://127.0.0.1:{port}/callback` with a
> fresh ephemeral port. Microsoft's app registration accepts the loopback host
> `http://127.0.0.1` regardless of port for public clients.

### Dropbox

1. Go to <https://www.dropbox.com/developers/apps> and sign in.
2. **Create app**:
   - API: **Scoped access**.
   - Access type: **Full Dropbox** (or App folder if you prefer a sandbox).
   - Name: a unique app name.
3. In the app's **Settings** tab, note the **App key** (this is the client ID).
4. Under **OAuth 2 → Redirect URIs**, add `http://127.0.0.1/callback`.
5. In the **Permissions** tab, enable `files.metadata.read` and
   `files.content.read`, then **Submit**.
6. In the app, choose **Sign in** for Dropbox and enter the App key. The app uses
   the PKCE flow (no client secret) and stores the refresh token securely.

### iCloud (app-specific password)

iCloud Drive has **no public OAuth API**. The app uses WebDAV with an
**app-specific password**:

1. Your Apple Account must have **two-factor authentication enabled**.
2. Visit <https://account.apple.com/> and sign in.
3. Go to **Sign-In and Security → App-Specific Passwords** (or
   <https://appleid.apple.com/account/manage> → **App-Specific Passwords**).
4. Click **Generate an app-specific password**, name it (e.g. `qwen-cloud-dm`),
   and copy the generated `xxxx-xxxx-xxxx-xxxx` password.
5. In the app's iCloud settings, enter your **Apple ID email** and the
   **app-specific password**.

> A regular Apple Account password **will not work** and is rejected with a
> prompt to generate an app-specific password. Apple limits app-specific
> passwords (~25) and revokes them all if you change your primary password — if
> sign-in fails, generate a new one. The app stores this password only in the
> OS credential store.

## Where credentials live

All access tokens, refresh tokens, client secrets, and the iCloud app-specific
password are stored in the **Linux Secret Service** (gnome-keyring/KWallet) via
`keyring`, under per-account keys. **Nothing is written to TOML/JSON/YAML config
files.** At startup the app writes a sentinel, reads it back, deletes it, and
verifies cross-process persistence; it refuses to start if the store is mocked
or unavailable.

## Project layout

```
crates/
  app/        binary entry point, lifecycle, wiring
  core/       domain models + download/auth state machines
  cloud/      OpenDAL provider abstraction, auth orchestration, token lifecycle
  download/   gosh-dl policy layer (queue, scheduler, preflight, checksums)
  media/      magic-byte detection, previews, MediaPlayer trait (alhazen-core)
  ui/         egui renderer, ar/en i18n, cosmic-text Arabic shaping, fonts
  telemetry/  tracing setup, daily rotation, optional OTLP, logged-spawn helper
docs/
  architecture.md     provider abstraction + credential model
  authentication.md   per-provider flows, scopes, redirects, 2FA handling
  media-decision.md   media engine trade-off (alhazen-core vs media-pp)
```

## Verification

Each implementation phase has a passing verification gate (run
`cargo test --workspace`):

- **Phase 0** — Secret Service persistence proof (cross-process sentinel),
  telemetry, OTLP non-blocking startup.
- **Phase 1** — Dropbox PKCE exchange, refresh, 401 recovery, revocation,
  crash-recovery, CSRF state validation.
- **Phase 2** — resume after a mid-download process kill from the correct byte
  offset (ETag validated); corrupted/mismatched files rejected by checksum.
- **Phase 3** — Google Drive, OneDrive, and iCloud auth tests (PKCE bounds,
  redirect strategy, single-refresh-under-concurrency, partition-host redirect,
  app-specific-password reauth messaging).
- **Phase 4** — magic-byte detection, alhazen playback state machine, RTL
  golden-image test, i18n completeness (every string has `ar` + `en`).
- **Phase 5** — `Retry-After: 120` pauses 120s without consuming a retry;
  disk-full leaves the task resumable; time-window pause/restore; adaptive
  concurrency capped per account.

## Logging

Logs are written to `$XDG_STATE_HOME/qwen-cloud-dm/logs/` with daily rotation.
Control verbosity with `RUST_LOG` (default: `info` for the app, `warn` for
dependencies). Set `OTLP_ENDPOINT` to enable OTLP trace export (off by default;
an unreachable endpoint never blocks startup). Tokens and passwords are never
logged.

## License

Apache-2.0. Bundled Noto Naskh Arabic font is SIL OFL 1.1 (see
`crates/ui/assets/OFL.txt`).
