//! Optional OTLP trace export, activated only by `OTLP_ENDPOINT`.
//!
//! Uses HTTP/proto with an async reqwest client (no gRPC stack). The batch
//! exporter runs in the background with a short export timeout, so an
//! unreachable collector cannot block application startup.

use std::time::Duration;

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::{Resource, trace::SdkTracerProvider};
use tracing_subscriber::Registry;

pub type OtlpLayer = tracing_opentelemetry::OpenTelemetryLayer<Registry, opentelemetry_sdk::trace::Tracer>;

pub fn layer(endpoint: &str) -> anyhow::Result<(OtlpLayer, SdkTracerProvider)> {
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_endpoint(endpoint)
        .with_timeout(Duration::from_secs(5))
        .build()?;
    let provider = SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(Resource::builder().with_service_name("qwen-cloud-dm").build())
        .build();
    let tracer = provider.tracer("qdm");
    Ok((tracing_opentelemetry::layer().with_tracer(tracer), provider))
}
