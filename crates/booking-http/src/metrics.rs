//! Minimal in-process Prometheus metrics for `bookingd`.

use axum::http::StatusCode;
use std::sync::atomic::{AtomicU64, Ordering};

/// Lock-free counters rendered by `GET /metrics` in Prometheus text exposition format.
#[derive(Debug, Default)]
pub struct Metrics {
    requests_total: AtomicU64,
    responses_2xx: AtomicU64,
    responses_4xx: AtomicU64,
    responses_5xx: AtomicU64,
    responses_other: AtomicU64,
}

impl Metrics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one completed HTTP response.
    pub fn record(&self, status: StatusCode) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        let counter = match status.as_u16() {
            200..=299 => &self.responses_2xx,
            400..=499 => &self.responses_4xx,
            500..=599 => &self.responses_5xx,
            _ => &self.responses_other,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn requests_total(&self) -> u64 {
        self.requests_total.load(Ordering::Relaxed)
    }

    /// Renders the counters in Prometheus text format (version 0.0.4).
    pub fn render_prometheus(&self) -> String {
        format!(
            "# HELP bookingd_http_requests_total Total HTTP requests handled.\n\
             # TYPE bookingd_http_requests_total counter\n\
             bookingd_http_requests_total {}\n\
             # HELP bookingd_http_responses_total HTTP responses by status class.\n\
             # TYPE bookingd_http_responses_total counter\n\
             bookingd_http_responses_total{{class=\"2xx\"}} {}\n\
             bookingd_http_responses_total{{class=\"4xx\"}} {}\n\
             bookingd_http_responses_total{{class=\"5xx\"}} {}\n\
             bookingd_http_responses_total{{class=\"other\"}} {}\n",
            self.requests_total.load(Ordering::Relaxed),
            self.responses_2xx.load(Ordering::Relaxed),
            self.responses_4xx.load(Ordering::Relaxed),
            self.responses_5xx.load(Ordering::Relaxed),
            self.responses_other.load(Ordering::Relaxed),
        )
    }
}
