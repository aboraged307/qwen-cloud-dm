//! Structured logging: daily-rotated files, `RUST_LOG` filtering, optional
//! OTLP export, and a spawn helper that makes background failures observable.

use std::path::Path;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

#[cfg(feature = "otlp")]
pub mod otlp;

/// Default filter: `info` for application crates, `warn` for dependencies.
const DEFAULT_FILTER: &str = "warn,qdm_app=info,qdm_core=info,qdm_cloud=info,qdm_download=info,qdm_media=info,qdm_ui=info,qdm_telemetry=info";

/// Holds the file-writer guard (flush on drop) and, when OTLP is active, the
/// tracer provider (shutdown on drop). Keep alive for the whole process.
pub struct TelemetryGuard {
    _file_guard: WorkerGuard,
    #[cfg(feature = "otlp")]
    provider: Option<opentelemetry_sdk::trace::SdkTracerProvider>,
}

impl Drop for TelemetryGuard {
    fn drop(&mut self) {
        #[cfg(feature = "otlp")]
        if let Some(provider) = self.provider.take() {
            let _ = provider.shutdown();
        }
    }
}

/// Initialise the global subscriber with a daily rolling file writer and,
/// when `OTLP_ENDPOINT` is set, a non-blocking OTLP trace layer.
///
/// Must be called from within a tokio runtime when OTLP is enabled (the
/// batch exporter uses the tokio runtime). An unreachable endpoint never
/// blocks startup: exports happen in the background with a short timeout.
pub fn init(log_dir: &Path) -> anyhow::Result<TelemetryGuard> {
    std::fs::create_dir_all(log_dir)?;
    let file_appender = tracing_appender::rolling::daily(log_dir, "qdm.log");
    let (writer, file_guard) = tracing_appender::non_blocking(file_appender);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));

    #[cfg(feature = "otlp")]
    let (otlp_layer, provider) = match std::env::var("OTLP_ENDPOINT") {
        Ok(endpoint) if !endpoint.is_empty() => {
            let (layer, provider) = otlp::layer(&endpoint)?;
            (Some(layer), Some(provider))
        }
        _ => (None, None),
    };
    #[cfg(not(feature = "otlp"))]
    let otlp_layer: Option<tracing_subscriber::layer::Identity> = None;

    tracing_subscriber::registry()
        .with(otlp_layer)
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(writer).with_ansi(false))
        .init();

    Ok(TelemetryGuard {
        _file_guard: file_guard,
        #[cfg(feature = "otlp")]
        provider,
    })
}

/// Spawn a background task whose failure is always logged.
///
/// Every `tokio::spawn` in the application must go through this helper so a
/// failing future can never disappear silently. `name` identifies the task
/// and `correlation_id` ties the log line to the account/task that caused it.
pub fn spawn_logged<F, T>(name: &'static str, correlation_id: String, fut: F) -> tokio::task::JoinHandle<()>
where
    F: Future<Output = anyhow::Result<T>> + Send + 'static,
    T: Send + 'static,
{
    tokio::spawn(async move {
        if let Err(err) = fut.await {
            tracing::error!(task = name, correlation_id = %correlation_id, error = %err, "background task failed");
        }
    })
}

/// Redact a header or query-parameter value for logging.
///
/// Never log tokens, refresh tokens, app-specific passwords, or client
/// secrets at any level; pass them through this formatter first.
pub fn redact(value: &str) -> String {
    match value.char_indices().nth(4) {
        Some((idx, _)) => format!("{}…[redacted {} chars]", &value[..idx], value.len() - idx),
        None => "[redacted]".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_never_reveals_full_secret() {
        let secret = "ya29.super-secret-access-token-value";
        let out = redact(secret);
        assert!(!out.contains("super-secret"));
        assert!(out.contains("redacted"));
        assert_eq!(redact("abc"), "[redacted]");
    }

    #[tokio::test]
    async fn spawn_logged_returns_handle_and_completes() {
        let handle = spawn_logged("test-task", "cid-1".into(), async { Ok::<_, anyhow::Error>(()) });
        handle.await.unwrap();
    }
}
