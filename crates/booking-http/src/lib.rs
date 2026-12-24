//! Reference HTTP server and reusable axum router for `booking-core`.

#![forbid(unsafe_code)]

mod backend;
mod dto;
mod error;
mod metrics;
mod routes;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};
use booking_core::BookingService;
use std::sync::Arc;

pub use backend::{Backend, CreatedApiKey, IdempotencyBegin, SweepReport};
pub use error::{ApiError, FieldError, ProblemDetails};
pub use metrics::Metrics;
pub use routes::{AuthTenant, openapi};

/// Shared state for the axum handlers: the booking service (and through it, the store) plus
/// in-process Prometheus counters.
#[derive(Clone)]
pub struct AppState {
    service: Arc<BookingService<Backend>>,
    metrics: Arc<Metrics>,
}

impl AppState {
    pub fn new(service: BookingService<Backend>) -> Self {
        Self {
            service: Arc::new(service),
            metrics: Arc::new(Metrics::new()),
        }
    }

    pub fn service(&self) -> &BookingService<Backend> {
        &self.service
    }

    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }
}

/// Builds the complete `bookingd` router (health endpoints, `/metrics`, `/v1` API, request size
/// limits and request metrics/logging middleware).
pub fn build_router(service: BookingService<Backend>) -> Router {
    let state = AppState::new(service);
    Router::new()
        .route("/healthz", get(routes::healthz))
        .route("/readyz", get(routes::readyz))
        .route("/metrics", get(routes::metrics))
        .route(
            "/v1/resources",
            post(routes::create_resource).get(routes::list_resources),
        )
        .route(
            "/v1/resources/{id}",
            get(routes::get_resource)
                .patch(routes::update_resource)
                .delete(routes::delete_resource),
        )
        .route(
            "/v1/resources/{id}/schedule",
            get(routes::get_schedule).put(routes::put_schedule),
        )
        .route("/v1/availability/slots", post(routes::find_slots))
        .route("/v1/availability/check", post(routes::check_availability))
        .route("/v1/holds", post(routes::create_hold))
        .route(
            "/v1/holds/{id}",
            get(routes::get_hold).delete(routes::release_hold),
        )
        .route("/v1/holds/{id}/confirm", post(routes::confirm_hold))
        .route(
            "/v1/bookings",
            post(routes::create_booking).get(routes::list_bookings),
        )
        .route("/v1/bookings/{id}", get(routes::get_booking))
        .route("/v1/bookings/{id}/cancel", post(routes::cancel_booking))
        .route(
            "/v1/bookings/{id}/reschedule",
            post(routes::reschedule_booking),
        )
        .route("/v1/bookings/{id}/complete", post(routes::complete_booking))
        .route("/v1/bookings/{id}/no-show", post(routes::no_show_booking))
        .route("/v1/events", get(routes::list_events))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            routes::track_metrics,
        ))
        .with_state(state)
}
