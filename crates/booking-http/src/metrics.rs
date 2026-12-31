//! Minimal in-process Prometheus metrics for `bookingd`.

use axum::http::StatusCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[cfg(feature = "otel")]
use opentelemetry::KeyValue;
#[cfg(feature = "otel")]
use opentelemetry::metrics::{Counter, Histogram};

/// Upper bounds (seconds) of the HTTP request latency histogram buckets (`/metrics` and the
/// OpenTelemetry `bookingd.http.request.duration` histogram view).
pub const HTTP_LATENCY_BUCKETS_SECONDS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Lock-free counters and latency histogram rendered by `GET /metrics` in Prometheus text
/// exposition format.
#[derive(Debug)]
pub struct Metrics {
    requests_total: AtomicU64,
    responses_2xx: AtomicU64,
    responses_4xx: AtomicU64,
    responses_5xx: AtomicU64,
    responses_other: AtomicU64,
    latency_buckets: [AtomicU64; HTTP_LATENCY_BUCKETS_SECONDS.len()],
    latency_sum_micros: AtomicU64,
    latency_count: AtomicU64,
    /// OTLP mirrors of the counters and histogram above. They use the global OpenTelemetry meter
    /// provider (installed by `bookingd` when an OTLP metrics endpoint is configured); without a
    /// provider they are cheap no-op instruments.
    #[cfg(feature = "otel")]
    otel_requests: Counter<u64>,
    #[cfg(feature = "otel")]
    otel_responses: Counter<u64>,
    #[cfg(feature = "otel")]
    otel_latency: Histogram<f64>,
}

impl Default for Metrics {
    fn default() -> Self {
        #[cfg(feature = "otel")]
        let meter = opentelemetry::global::meter("bookingd");
        Self {
            requests_total: AtomicU64::new(0),
            responses_2xx: AtomicU64::new(0),
            responses_4xx: AtomicU64::new(0),
            responses_5xx: AtomicU64::new(0),
            responses_other: AtomicU64::new(0),
            latency_buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            latency_sum_micros: AtomicU64::new(0),
            latency_count: AtomicU64::new(0),
            #[cfg(feature = "otel")]
            otel_requests: meter
                .u64_counter("bookingd.http.requests")
                .with_description("Total HTTP requests handled.")
                .with_unit("{request}")
                .build(),
            #[cfg(feature = "otel")]
            otel_responses: meter
                .u64_counter("bookingd.http.responses")
                .with_description("HTTP responses by status class.")
                .with_unit("{response}")
                .build(),
            #[cfg(feature = "otel")]
            otel_latency: meter
                .f64_histogram("bookingd.http.request.duration")
                .with_description("HTTP request latency in seconds.")
                .with_unit("s")
                .build(),
        }
    }
}

impl Metrics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one completed HTTP response (counters only).
    pub fn record(&self, status: StatusCode) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        let class = status_class(status);
        let counter = match class {
            "2xx" => &self.responses_2xx,
            "4xx" => &self.responses_4xx,
            "5xx" => &self.responses_5xx,
            _ => &self.responses_other,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "otel")]
        {
            self.otel_requests.add(1, &[]);
            self.otel_responses.add(1, &[KeyValue::new("class", class)]);
        }
        #[cfg(not(feature = "otel"))]
        let _ = class;
    }

    /// Records one completed HTTP response together with its end-to-end latency.
    pub fn record_with_latency(&self, status: StatusCode, elapsed: Duration) {
        self.record(status);
        let seconds = elapsed.as_secs_f64();
        for (bucket, bound) in self
            .latency_buckets
            .iter()
            .zip(HTTP_LATENCY_BUCKETS_SECONDS)
        {
            if seconds <= bound {
                bucket.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.latency_sum_micros.fetch_add(
            u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        self.latency_count.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "otel")]
        self.otel_latency.record(seconds, &[]);
    }

    pub fn requests_total(&self) -> u64 {
        self.requests_total.load(Ordering::Relaxed)
    }

    /// Renders the counters and latency histogram in Prometheus text format (version 0.0.4).
    pub fn render_prometheus(&self) -> String {
        let mut out = format!(
            "# HELP bookingd_http_requests_total Total HTTP requests handled.\n\
             # TYPE bookingd_http_requests_total counter\n\
             bookingd_http_requests_total {}\n\
             # HELP bookingd_http_responses_total HTTP responses by status class.\n\
             # TYPE bookingd_http_responses_total counter\n\
             bookingd_http_responses_total{{class=\"2xx\"}} {}\n\
             bookingd_http_responses_total{{class=\"4xx\"}} {}\n\
             bookingd_http_responses_total{{class=\"5xx\"}} {}\n\
             bookingd_http_responses_total{{class=\"other\"}} {}\n\
             # HELP bookingd_http_request_duration_seconds HTTP request latency in seconds.\n\
             # TYPE bookingd_http_request_duration_seconds histogram\n",
            self.requests_total.load(Ordering::Relaxed),
            self.responses_2xx.load(Ordering::Relaxed),
            self.responses_4xx.load(Ordering::Relaxed),
            self.responses_5xx.load(Ordering::Relaxed),
            self.responses_other.load(Ordering::Relaxed),
        );
        for (bucket, bound) in self
            .latency_buckets
            .iter()
            .zip(HTTP_LATENCY_BUCKETS_SECONDS)
        {
            out.push_str(&format!(
                "bookingd_http_request_duration_seconds_bucket{{le=\"{bound}\"}} {}\n",
                bucket.load(Ordering::Relaxed)
            ));
        }
        let count = self.latency_count.load(Ordering::Relaxed);
        let sum_seconds = self.latency_sum_micros.load(Ordering::Relaxed) as f64 / 1_000_000.0;
        out.push_str(&format!(
            "bookingd_http_request_duration_seconds_bucket{{le=\"+Inf\"}} {count}\n\
             bookingd_http_request_duration_seconds_sum {sum_seconds:.6}\n\
             bookingd_http_request_duration_seconds_count {count}\n"
        ));
        out
    }
}

fn status_class(status: StatusCode) -> &'static str {
    match status.as_u16() {
        200..=299 => "2xx",
        400..=499 => "4xx",
        500..=599 => "5xx",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_histogram_buckets_are_cumulative() {
        let metrics = Metrics::new();
        metrics.record_with_latency(StatusCode::OK, Duration::from_millis(3));
        metrics.record_with_latency(StatusCode::NOT_FOUND, Duration::from_millis(20));
        metrics.record_with_latency(
            StatusCode::INTERNAL_SERVER_ERROR,
            Duration::from_millis(120),
        );
        let text = metrics.render_prometheus();

        assert!(text.contains("bookingd_http_request_duration_seconds_bucket{le=\"0.005\"} 1"));
        assert!(text.contains("bookingd_http_request_duration_seconds_bucket{le=\"0.01\"} 1"));
        assert!(text.contains("bookingd_http_request_duration_seconds_bucket{le=\"0.025\"} 2"));
        assert!(text.contains("bookingd_http_request_duration_seconds_bucket{le=\"0.25\"} 3"));
        assert!(text.contains("bookingd_http_request_duration_seconds_bucket{le=\"+Inf\"} 3"));
        assert!(text.contains("bookingd_http_request_duration_seconds_sum 0.143000"));
        assert!(text.contains("bookingd_http_request_duration_seconds_count 3"));
        assert!(text.contains("bookingd_http_responses_total{class=\"4xx\"} 1"));
        assert!(text.contains("bookingd_http_responses_total{class=\"5xx\"} 1"));
    }

    #[test]
    fn empty_metrics_render_zero_counts() {
        let metrics = Metrics::new();
        let text = metrics.render_prometheus();
        assert!(text.contains("bookingd_http_request_duration_seconds_bucket{le=\"+Inf\"} 0"));
        assert!(text.contains("bookingd_http_request_duration_seconds_sum 0.000000"));
        assert!(text.contains("bookingd_http_request_duration_seconds_count 0"));
    }
}
