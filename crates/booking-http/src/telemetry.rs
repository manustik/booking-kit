//! Tracing/logging/OpenTelemetry initialization for the `bookingd` binary.

use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::LogFormat;

/// Keeps the OpenTelemetry tracer provider alive and flushes pending spans on shutdown.
pub struct TelemetryGuard {
    #[cfg(feature = "otel")]
    provider: Option<opentelemetry_sdk::trace::SdkTracerProvider>,
}

impl Drop for TelemetryGuard {
    fn drop(&mut self) {
        #[cfg(feature = "otel")]
        if let Some(provider) = self.provider.take() {
            let _ = provider.shutdown_with_timeout(std::time::Duration::from_secs(5));
        }
    }
}

/// Resolves the OTLP traces target. Returns `Some(endpoint)` when `--otel-endpoint` (or
/// `BOOKING_OTEL_ENDPOINT`) is set, `Some("")` when only the standard `OTEL_*` endpoint
/// environment variables are set (the exporter then resolves them, including the `/v1/traces`
/// suffix for `OTEL_EXPORTER_OTLP_ENDPOINT`), and `None` when tracing export is disabled.
pub fn otel_endpoint(explicit: Option<String>) -> Option<String> {
    let explicit = explicit
        .map(|endpoint| endpoint.trim().to_owned())
        .filter(|endpoint| !endpoint.is_empty());
    if explicit.is_some() {
        return explicit;
    }
    let env_configured = [
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
        "OTEL_EXPORTER_OTLP_ENDPOINT",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    env_configured.then(String::new)
}

/// Installs the tracing subscriber (text or JSON logs, `RUST_LOG`/`LOG_FORMAT`) and, when
/// configured, an OpenTelemetry OTLP/HTTP trace exporter.
pub fn init(
    format: LogFormat,
    endpoint: Option<String>,
) -> Result<TelemetryGuard, Box<dyn std::error::Error>> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let registry = tracing_subscriber::registry().with(filter);

    #[cfg(feature = "otel")]
    if let Some(endpoint) = endpoint {
        use opentelemetry::trace::TracerProvider as _;
        use opentelemetry_otlp::{Protocol, SpanExporter, WithExportConfig};
        use opentelemetry_sdk::Resource;
        use opentelemetry_sdk::trace::SdkTracerProvider;

        let mut builder = SpanExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary);
        if !endpoint.is_empty() {
            builder = builder.with_endpoint(endpoint);
        }
        let exporter = builder.build()?;
        let service_name =
            std::env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "bookingd".to_owned());
        let resource = Resource::builder().with_service_name(service_name).build();
        let provider = SdkTracerProvider::builder()
            .with_batch_exporter(exporter)
            .with_resource(resource)
            .build();
        // The OpenTelemetry layer is generic over the subscriber it wraps, so it is built fresh
        // for each concrete formatter stack.
        match format {
            LogFormat::Text => registry
                .with(tracing_subscriber::fmt::layer())
                .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("bookingd")))
                .try_init()?,
            LogFormat::Json => registry
                .with(tracing_subscriber::fmt::layer().json())
                .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("bookingd")))
                .try_init()?,
        }
        return Ok(TelemetryGuard {
            provider: Some(provider),
        });
    }

    #[cfg(not(feature = "otel"))]
    if endpoint.is_some() {
        eprintln!(
            "warning: OpenTelemetry tracing requested but bookingd was built without the `otel` feature; traces are disabled"
        );
    }
    let _ = endpoint;

    match format {
        LogFormat::Text => registry.with(tracing_subscriber::fmt::layer()).try_init()?,
        LogFormat::Json => registry
            .with(tracing_subscriber::fmt::layer().json())
            .try_init()?,
    }
    Ok(TelemetryGuard {
        #[cfg(feature = "otel")]
        provider: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_endpoint_is_trimmed_and_preferred() {
        assert_eq!(
            otel_endpoint(Some("  http://collector:4318/v1/traces  ".into())).as_deref(),
            Some("http://collector:4318/v1/traces")
        );
        assert_eq!(otel_endpoint(Some("   ".into())), None);
    }
}
