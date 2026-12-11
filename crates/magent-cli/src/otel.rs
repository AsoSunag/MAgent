//! Week 6, design decision 14: `board serve` exports its spans over OTLP,
//! and only when `OTEL_EXPORTER_OTLP_ENDPOINT` is set. Unset (the
//! default), no exporter is built and the board records no span at all.
//!
//! The exporter speaks OTLP over HTTP with protobuf (port 4318 on a
//! collector or on Jaeger), and appends `/v1/traces` to the endpoint as the
//! OpenTelemetry environment variables say; the other `OTEL_EXPORTER_OTLP_*`
//! variables (headers, timeout) and `OTEL_SERVICE_NAME` work as usual. Spans
//! leave in batches from the SDK's own thread, so a slow or absent
//! collector never holds up a request.

use anyhow::Context;
use magent_server::attr;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::SpanExporter;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::{SdkTracer, SdkTracerProvider};

/// The variable that turns export on.
pub const ENDPOINT_VAR: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// The running exporter: flushed and stopped by [`Otel::shutdown`].
pub struct Otel {
    provider: SdkTracerProvider,
}

/// Whether the environment turns export on: the endpoint is set and not
/// blank.
pub fn enabled() -> bool {
    std::env::var(ENDPOINT_VAR).is_ok_and(|v| !v.trim().is_empty())
}

/// Start the exporter if [`enabled`], and hand back the board's tracer.
pub async fn start() -> anyhow::Result<Option<(Otel, SdkTracer)>> {
    if !enabled() {
        return Ok(None);
    }
    // The exporter's HTTP client is a blocking one, with a runtime of its
    // own: built off the async runtime, and later used only from the SDK's
    // batch thread.
    crate::net::install_crypto();
    let provider = tokio::task::spawn_blocking(|| -> anyhow::Result<SdkTracerProvider> {
        let exporter = SpanExporter::builder()
            .with_http()
            .build()
            .context("could not set up the OTLP span exporter (no system certificates? install ca-certificates)")?;
        let mut resource = Resource::builder();
        if std::env::var_os("OTEL_SERVICE_NAME").is_none() {
            resource = resource.with_service_name(attr::SERVICE);
        }
        Ok(SdkTracerProvider::builder()
            .with_batch_exporter(exporter)
            .with_resource(resource.build())
            .build())
    })
    .await
    .context("the OTLP exporter's setup stopped")??;
    let tracer = provider.tracer(attr::SCOPE);
    Ok(Some((Otel { provider }, tracer)))
}

impl Otel {
    /// Send the spans still waiting, then stop.
    pub async fn shutdown(self) {
        let provider = self.provider;
        let done = tokio::task::spawn_blocking(move || provider.shutdown()).await;
        if let Ok(Err(err)) = done {
            eprintln!("board: could not flush the last spans: {err}");
        }
    }
}
