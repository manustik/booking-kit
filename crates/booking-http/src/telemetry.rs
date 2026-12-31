//! Tracing/logging/OpenTelemetry initialization for the `bookingd` binary.

use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::LogFormat;

/// OTLP/HTTP endpoints resolved at startup.
///
/// A non-empty string is used verbatim. An empty string means the standard environment variable
/// for that signal (`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`,
/// `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`, or the base `OTEL_EXPORTER_OTLP_ENDPOINT` for traces) is
/// set and the exporter resolves it. `None` disables that signal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OtelEndpoints {
    pub traces: Option<String>,
    pub metrics: Option<String>,
    pub logs: Option<String>,
}

/// Keeps the OpenTelemetry providers alive and flushes pending telemetry on shutdown.
pub struct TelemetryGuard {
    #[cfg(feature = "otel")]
    tracer_provider: Option<opentelemetry_sdk::trace::SdkTracerProvider>,
    #[cfg(feature = "otel")]
    meter_provider: Option<opentelemetry_sdk::metrics::SdkMeterProvider>,
    #[cfg(feature = "otel")]
    logger_provider: Option<opentelemetry_sdk::logs::SdkLoggerProvider>,
}

impl Drop for TelemetryGuard {
    fn drop(&mut self) {
        #[cfg(feature = "otel")]
        {
            const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
            if let Some(provider) = self.meter_provider.take() {
                let _ = provider.shutdown_with_timeout(TIMEOUT);
            }
            if let Some(provider) = self.logger_provider.take() {
                let _ = provider.shutdown_with_timeout(TIMEOUT);
            }
            if let Some(provider) = self.tracer_provider.take() {
                let _ = provider.shutdown_with_timeout(TIMEOUT);
            }
        }
    }
}

fn trimmed_non_empty(endpoint: Option<String>) -> Option<String> {
    endpoint
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn env_non_empty(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
}

/// Explicit endpoint (trimmed) wins; otherwise a present standard signal-specific environment
/// variable returns `Some("")` so the exporter resolves it; otherwise the signal stays disabled.
fn explicit_or_env(explicit: Option<String>, env_present: bool) -> Option<String> {
    match trimmed_non_empty(explicit) {
        Some(endpoint) => Some(endpoint),
        None if env_present => Some(String::new()),
        None => None,
    }
}

/// Resolves the OTLP traces target. Returns `Some(endpoint)` when `--otel-endpoint` (or
/// `BOOKING_OTEL_ENDPOINT`) is set, `Some("")` when only the standard `OTEL_*` endpoint
/// environment variables are set (the exporter then resolves them, including the `/v1/traces`
/// suffix for `OTEL_EXPORTER_OTLP_ENDPOINT`), and `None` when tracing export is disabled.
pub fn otel_endpoint(explicit: Option<String>) -> Option<String> {
    if let Some(endpoint) = trimmed_non_empty(explicit) {
        return Some(endpoint);
    }
    let env_configured = [
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
        "OTEL_EXPORTER_OTLP_ENDPOINT",
    ]
    .iter()
    .any(|name| env_non_empty(name));
    env_configured.then(String::new)
}

/// Metrics are opt-in: enabled by `--otel-metrics-endpoint` / `BOOKING_OTEL_METRICS_ENDPOINT`, or
/// by the standard signal-specific `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`. The shared
/// `OTEL_EXPORTER_OTLP_ENDPOINT` alone keeps enabling traces only.
pub fn otel_metrics_endpoint(explicit: Option<String>) -> Option<String> {
    explicit_or_env(
        explicit,
        env_non_empty("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT"),
    )
}

/// Logs are opt-in: enabled by `--otel-logs-endpoint` / `BOOKING_OTEL_LOGS_ENDPOINT`, or by the
/// standard signal-specific `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`. The shared
/// `OTEL_EXPORTER_OTLP_ENDPOINT` alone keeps enabling traces only.
pub fn otel_logs_endpoint(explicit: Option<String>) -> Option<String> {
    explicit_or_env(explicit, env_non_empty("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT"))
}

fn validate_endpoint(label: &str, endpoint: &str) -> Result<(), String> {
    if endpoint.is_empty() {
        // Standard environment variable: the exporter resolves and validates it.
        return Ok(());
    }
    if endpoint.chars().any(char::is_whitespace) {
        return Err(format!("{label} must not contain whitespace"));
    }
    let rest = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))
        .ok_or_else(|| format!("{label} must start with http:// or https://"))?;
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() {
        return Err(format!("{label} is missing a host"));
    }
    Ok(())
}

impl OtelEndpoints {
    /// Resolves and validates all OTLP endpoints at startup so misconfiguration fails before the
    /// server binds or touches the database.
    pub fn resolve(
        traces: Option<String>,
        metrics: Option<String>,
        logs: Option<String>,
    ) -> Result<Self, String> {
        let endpoints = Self {
            traces: otel_endpoint(traces),
            metrics: otel_metrics_endpoint(metrics),
            logs: otel_logs_endpoint(logs),
        };
        if let Some(endpoint) = endpoints.traces.as_deref() {
            validate_endpoint(
                "OTLP traces endpoint (--otel-endpoint / BOOKING_OTEL_ENDPOINT)",
                endpoint,
            )?;
        }
        if let Some(endpoint) = endpoints.metrics.as_deref() {
            validate_endpoint(
                "OTLP metrics endpoint (--otel-metrics-endpoint / BOOKING_OTEL_METRICS_ENDPOINT)",
                endpoint,
            )?;
        }
        if let Some(endpoint) = endpoints.logs.as_deref() {
            validate_endpoint(
                "OTLP logs endpoint (--otel-logs-endpoint / BOOKING_OTEL_LOGS_ENDPOINT)",
                endpoint,
            )?;
        }
        Ok(endpoints)
    }
}

/// Installs the tracing subscriber (text or JSON logs to stdout, `RUST_LOG`/`LOG_FORMAT`) and,
/// when endpoints are configured, OpenTelemetry OTLP/HTTP exporters for traces, metrics and logs.
pub fn init(
    format: LogFormat,
    endpoints: OtelEndpoints,
) -> Result<TelemetryGuard, Box<dyn std::error::Error>> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let registry = tracing_subscriber::registry().with(filter);

    #[cfg(feature = "otel")]
    {
        use opentelemetry_otlp::{
            LogExporter, MetricExporter, Protocol, SpanExporter, WithExportConfig,
        };
        use opentelemetry_sdk::Resource;
        use opentelemetry_sdk::logs::SdkLoggerProvider;
        use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider};
        use opentelemetry_sdk::trace::SdkTracerProvider;

        let service_name =
            std::env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "bookingd".to_owned());
        let resource = Resource::builder().with_service_name(service_name).build();

        let tracer_provider = match endpoints.traces.as_deref() {
            Some(endpoint) => {
                let mut builder = SpanExporter::builder()
                    .with_http()
                    .with_protocol(Protocol::HttpBinary);
                if !endpoint.is_empty() {
                    builder = builder.with_endpoint(endpoint);
                }
                let exporter = builder.build()?;
                let provider = SdkTracerProvider::builder()
                    .with_batch_exporter(exporter)
                    .with_resource(resource.clone())
                    .build();
                Some(provider)
            }
            None => None,
        };

        let meter_provider = match endpoints.metrics.as_deref() {
            Some(endpoint) => {
                let mut builder = MetricExporter::builder()
                    .with_http()
                    .with_protocol(Protocol::HttpBinary);
                if !endpoint.is_empty() {
                    builder = builder.with_endpoint(endpoint);
                }
                let exporter = builder.build()?;
                let reader = PeriodicReader::builder(exporter)
                    .with_interval(std::time::Duration::from_secs(15))
                    .build();
                let provider = SdkMeterProvider::builder()
                    .with_reader(reader)
                    .with_resource(resource.clone())
                    .with_view(|instrument| {
                        if instrument.name() != "bookingd.http.request.duration" {
                            return None;
                        }
                        opentelemetry_sdk::metrics::Stream::builder()
                            .with_aggregation(
                                opentelemetry_sdk::metrics::Aggregation::ExplicitBucketHistogram {
                                    boundaries: booking_http::HTTP_LATENCY_BUCKETS_SECONDS.to_vec(),
                                    record_min_max: true,
                                },
                            )
                            .build()
                            .ok()
                    })
                    .build();
                opentelemetry::global::set_meter_provider(provider.clone());
                Some(provider)
            }
            None => None,
        };

        let logger_provider = match endpoints.logs.as_deref() {
            Some(endpoint) => {
                let mut builder = LogExporter::builder()
                    .with_http()
                    .with_protocol(Protocol::HttpBinary);
                if !endpoint.is_empty() {
                    builder = builder.with_endpoint(endpoint);
                }
                let exporter = builder.build()?;
                let provider = SdkLoggerProvider::builder()
                    .with_batch_exporter(exporter)
                    .with_resource(resource.clone())
                    .build();
                Some(provider)
            }
            None => None,
        };

        // Layers are built only for enabled signals; `Option<Layer>` implements `Layer`, so each
        // formatter branch stays a single expression for every combination of endpoints.
        let log_layer = logger_provider
            .as_ref()
            .map(opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge::new);

        match format {
            LogFormat::Text => {
                let trace_layer = tracer_provider.as_ref().map(|provider| {
                    use opentelemetry::trace::TracerProvider as _;
                    tracing_opentelemetry::layer().with_tracer(provider.tracer("bookingd"))
                });
                registry
                    .with(tracing_subscriber::fmt::layer())
                    .with(trace_layer)
                    .with(log_layer)
                    .try_init()?
            }
            LogFormat::Json => {
                let trace_layer = tracer_provider.as_ref().map(|provider| {
                    use opentelemetry::trace::TracerProvider as _;
                    tracing_opentelemetry::layer().with_tracer(provider.tracer("bookingd"))
                });
                registry
                    .with(tracing_subscriber::fmt::layer().json())
                    .with(trace_layer)
                    .with(log_layer)
                    .try_init()?
            }
        }

        Ok(TelemetryGuard {
            tracer_provider,
            meter_provider,
            logger_provider,
        })
    }

    #[cfg(not(feature = "otel"))]
    {
        if endpoints.traces.is_some() || endpoints.metrics.is_some() || endpoints.logs.is_some() {
            eprintln!(
                "warning: OpenTelemetry export requested but bookingd was built without the `otel` feature; OTLP traces, metrics and logs are disabled"
            );
        }
        let _ = endpoints;

        match format {
            LogFormat::Text => registry.with(tracing_subscriber::fmt::layer()).try_init()?,
            LogFormat::Json => registry
                .with(tracing_subscriber::fmt::layer().json())
                .try_init()?,
        }
        Ok(TelemetryGuard {})
    }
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

    #[test]
    fn signal_endpoint_resolution_prefers_explicit_then_environment() {
        assert_eq!(
            explicit_or_env(Some("  http://collector:4318/v1/metrics ".into()), false).as_deref(),
            Some("http://collector:4318/v1/metrics")
        );
        // Explicit flag/env wins over the standard environment variable.
        assert_eq!(
            explicit_or_env(Some("http://a:4318/v1/logs".into()), true).as_deref(),
            Some("http://a:4318/v1/logs")
        );
        // Explicit blank falls back to the standard environment variable.
        assert_eq!(
            explicit_or_env(Some("   ".into()), true).as_deref(),
            Some("")
        );
        assert_eq!(explicit_or_env(None, false), None);
    }

    #[test]
    fn endpoint_validation_accepts_http_urls_and_rejects_invalid_ones() {
        assert!(validate_endpoint("test", "http://collector:4318/v1/metrics").is_ok());
        assert!(validate_endpoint("test", "https://collector.example/v1/logs").is_ok());
        assert!(validate_endpoint("test", "").is_ok());

        for invalid in [
            "collector:4318/v1/metrics",
            "ftp://collector/v1/logs",
            "http://",
            "http:///v1/metrics",
            "http://collector:4318/v1/metrics with space",
        ] {
            assert!(
                validate_endpoint("test", invalid).is_err(),
                "expected {invalid:?} to be rejected"
            );
        }
    }

    #[test]
    fn endpoints_resolve_deterministically_for_explicit_values() {
        let endpoints = OtelEndpoints::resolve(
            Some("http://collector:4318/v1/traces".into()),
            Some("http://collector:4318/v1/metrics".into()),
            Some("http://collector:4318/v1/logs".into()),
        )
        .expect("valid endpoints");
        assert_eq!(
            endpoints,
            OtelEndpoints {
                traces: Some("http://collector:4318/v1/traces".into()),
                metrics: Some("http://collector:4318/v1/metrics".into()),
                logs: Some("http://collector:4318/v1/logs".into()),
            }
        );
        assert!(
            OtelEndpoints::resolve(None, Some("not-a-url".into()), None).is_err(),
            "invalid metrics endpoint must be rejected"
        );
    }
}
