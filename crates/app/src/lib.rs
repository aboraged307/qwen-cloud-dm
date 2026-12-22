//! Application wiring: lifecycle, startup checks, and (from Phase 4) the UI.

use qdm_telemetry::TelemetryGuard;

pub fn log_dir() -> std::path::PathBuf {
    dirs::state_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("qwen-cloud-dm")
        .join("logs")
}

/// Startup sequence. Returns an error (after logging it) when the credential
/// store self-test fails: the app must refuse to run without a persistent
/// Secret Service backend. The returned guard must be held until exit.
pub fn startup() -> anyhow::Result<TelemetryGuard> {
    let guard = qdm_telemetry::init(&log_dir())?;
    qdm_cloud::credentials::startup_self_test()
        .map_err(|e| anyhow::anyhow!("refusing to start: {e}"))?;
    tracing::info!("startup checks passed");
    Ok(guard)
}
