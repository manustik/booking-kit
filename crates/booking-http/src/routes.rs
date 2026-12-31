//! Axum handlers, authentication extractor, idempotency and OpenAPI document.

use crate::AppState;
use crate::backend::IdempotencyBegin;
use crate::dto::{
    AvailabilityCheckRequest, AvailabilityCheckResponse, CancelBookingRequest, ConfirmHoldRequest,
    CreateBookingRequest, CreateHoldRequest, CreateResourceRequest, EventsResponse, PageResponse,
    RescheduleBookingRequest, ResourceListResponse, ScheduleRequest, SlotQueryRequest,
    SlotsResponse, UpdateResourceRequest,
};
use crate::error::{ApiError, ProblemDetails};
use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use booking_core::{
    AvailabilityQuery, Booking, BookingFilter, BookingId, BookingStatus, CancelBooking,
    ConfirmHold, CreateBooking, CreateHold, CreateResource, EventSeq, Hold, HoldId,
    RescheduleBooking, Resource, ResourceFilter, ResourceId, ResourceKind, Schedule, SetSchedule,
    SlotQuery, TenantId, TimeRange, Timestamp, UpdateResource,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::future::Future;
use std::num::NonZeroU32;
use std::str::FromStr;
use std::time::Duration;

const IDEMPOTENCY_KEY_HEADER: &str = "idempotency-key";

// ---------------------------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------------------------

/// Extractor that resolves `Authorization: Bearer <api-key>` to its tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthTenant(pub TenantId);

impl FromRequestParts<AppState> for AuthTenant {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // The rate-limit middleware resolves and caches the tenant before the handler runs.
        if let Some(tenant) = parts.extensions.get::<AuthTenant>() {
            return Ok(*tenant);
        }
        let Some(header_value) = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
        else {
            return Err(ApiError::unauthorized(
                "missing Authorization: Bearer <api-key> header",
            ));
        };
        let Some(token) = header_value.strip_prefix("Bearer ") else {
            return Err(ApiError::unauthorized(
                "Authorization header must use the Bearer scheme",
            ));
        };
        let token = token.trim();
        if token.is_empty() {
            return Err(ApiError::unauthorized("empty bearer token"));
        }
        match state.service().store().lookup_api_key(token).await {
            Ok(Some(tenant)) => {
                if let Some(limiter) = state.rate_limiter() {
                    let decision = limiter.check(tenant);
                    if !decision.allowed {
                        return Err(ApiError::rate_limited(decision.retry_after));
                    }
                }
                Ok(AuthTenant(tenant))
            }
            Ok(None) => Err(ApiError::unauthorized("invalid API key")),
            Err(err) => {
                tracing::error!(error = %err, "API key lookup failed");
                Err(ApiError::internal("authentication backend unavailable"))
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Small parsing / response helpers
// ---------------------------------------------------------------------------------------------

/// Request body extractor that renders body-limit and read failures as RFC 9457 problems.
pub(crate) struct ApiBody(pub Bytes);

impl<S> FromRequest<S> for ApiBody
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Bytes::from_request(req, state).await {
            Ok(bytes) => Ok(Self(bytes)),
            Err(rejection) => {
                let status = rejection.status();
                if status == StatusCode::PAYLOAD_TOO_LARGE {
                    Err(ApiError::new(
                        status,
                        "payload_too_large",
                        "Payload too large",
                        "Request body must not exceed 64 KiB.",
                    ))
                } else {
                    Err(ApiError::invalid_body(rejection.body_text()))
                }
            }
        }
    }
}

fn parse_body<T: DeserializeOwned>(body: &Bytes) -> Result<T, ApiError> {
    serde_json::from_slice::<T>(body)
        .map_err(|err| ApiError::invalid_body(format!("invalid JSON body: {err}")))
}

/// Parses the body, treating an empty body as `{}` (for endpoints whose fields are all optional).
fn parse_body_or_default<T: DeserializeOwned>(body: &Bytes) -> Result<T, ApiError> {
    if body.iter().all(|byte| byte.is_ascii_whitespace()) {
        serde_json::from_str("{}")
            .map_err(|err| ApiError::invalid_body(format!("invalid JSON body: {err}")))
    } else {
        parse_body(body)
    }
}

fn parse_query<T: DeserializeOwned>(
    query: Result<Query<T>, QueryRejection>,
) -> Result<T, ApiError> {
    query
        .map(|Query(value)| value)
        .map_err(|err| ApiError::invalid_query(err.body_text()))
}

fn parse_id<T: FromStr>(raw: &str, field: &str) -> Result<T, ApiError>
where
    T::Err: std::fmt::Display,
{
    raw.parse::<T>()
        .map_err(|err| ApiError::validation(field, format!("invalid id: {err}")))
}

fn parse_units(raw: Option<u32>, field: &str) -> Result<NonZeroU32, ApiError> {
    NonZeroU32::new(raw.unwrap_or(1))
        .ok_or_else(|| ApiError::validation(field, "must be greater than zero"))
}

fn parse_timestamp(raw: &str, field: &str) -> Result<Timestamp, ApiError> {
    raw.parse::<Timestamp>()
        .map_err(|err| ApiError::validation(field, format!("invalid RFC 3339 timestamp: {err}")))
}

fn parse_booking_status(raw: &str) -> Result<BookingStatus, ApiError> {
    match raw {
        "confirmed" => Ok(BookingStatus::Confirmed),
        "cancelled" => Ok(BookingStatus::Cancelled),
        "completed" => Ok(BookingStatus::Completed),
        "no_show" => Ok(BookingStatus::NoShow),
        other => Err(ApiError::validation(
            "status",
            format!("unknown booking status: {other}"),
        )),
    }
}

fn to_json_body<T: Serialize>(value: &T) -> Result<String, ApiError> {
    serde_json::to_string(value)
        .map_err(|err| ApiError::internal(format!("response serialization failed: {err}")))
}

fn json_response(status: StatusCode, body: String, replayed: bool) -> Response {
    let mut response = Response::new(axum::body::Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if replayed {
        response.headers_mut().insert(
            HeaderName::from_static("idempotency-replayed"),
            HeaderValue::from_static("true"),
        );
    }
    response
}

fn idempotency_key(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    let Some(value) = headers.get(IDEMPOTENCY_KEY_HEADER) else {
        return Ok(None);
    };
    let raw = value
        .to_str()
        .map_err(|_| ApiError::validation("Idempotency-Key", "must be visible ASCII"))?;
    if raw.is_empty() || raw.len() > 255 || !raw.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
        return Err(ApiError::validation(
            "Idempotency-Key",
            "must be 1..=255 printable ASCII characters without spaces",
        ));
    }
    Ok(Some(raw.to_string()))
}

/// Runs `operation` under an optional `Idempotency-Key`.
///
/// Replays the stored response for a completed key with the same request body hash, rejects a
/// different body hash with `409 idempotency_conflict`, and a concurrent request with
/// `409 idempotency_in_progress`.
async fn run_idempotent<T, F, Fut>(
    state: &AppState,
    tenant: TenantId,
    scope: &str,
    key: Option<&str>,
    body_bytes: &[u8],
    success_status: StatusCode,
    operation: F,
) -> Result<Response, ApiError>
where
    T: Serialize,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, ApiError>>,
{
    let Some(key) = key else {
        let value = operation().await?;
        let body = to_json_body(&value)?;
        return Ok(json_response(success_status, body, false));
    };

    let backend = state.service().store();
    let now = state.service().now();
    let request_hash = crate::backend::hash_bytes(body_bytes);
    match backend
        .begin_idempotency(tenant, scope, key, &request_hash, now)
        .await
        .map_err(|err| ApiError::from(booking_core::Error::Store(err)))?
    {
        IdempotencyBegin::Conflict => Err(ApiError::conflict(
            "idempotency_conflict",
            "Idempotency conflict",
            "The Idempotency-Key was already used with a different request body.",
        )),
        IdempotencyBegin::InProgress => Err(ApiError::conflict(
            "idempotency_in_progress",
            "Idempotency request in progress",
            "A request with this Idempotency-Key is still in progress; retry shortly.",
        )),
        IdempotencyBegin::Replay { status, body } => Ok(json_response(
            StatusCode::from_u16(status).unwrap_or(success_status),
            body,
            true,
        )),
        IdempotencyBegin::Proceed => match operation().await {
            Ok(value) => {
                let body = to_json_body(&value)?;
                backend
                    .complete_idempotency(tenant, scope, key, success_status.as_u16(), &body)
                    .await
                    .map_err(|err| ApiError::from(booking_core::Error::Store(err)))?;
                Ok(json_response(success_status, body, false))
            }
            Err(error) => {
                let _ = backend.abort_idempotency(tenant, scope, key).await;
                Err(error)
            }
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Health
// ---------------------------------------------------------------------------------------------

/// Liveness probe: the process is running.
#[utoipa::path(
    get,
    path = "/healthz",
    tag = "health",
    responses((status = 200, description = "Process is alive", body = Object))
)]
pub(crate) async fn healthz() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

/// Readiness probe: the database answers a trivial query.
#[utoipa::path(
    get,
    path = "/readyz",
    tag = "health",
    responses(
        (status = 200, description = "Ready", body = Object),
        (status = 503, description = "Database not reachable", body = ProblemDetails)
    )
)]
pub(crate) async fn readyz(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    state.service().store().ping().await.map_err(|err| {
        tracing::error!(error = %err, "readiness check failed");
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "Not ready",
            "The database is not reachable.",
        )
    })?;
    Ok(Json(json!({ "status": "ready" })))
}

// ---------------------------------------------------------------------------------------------
// Cross-cutting middleware and metrics
// ---------------------------------------------------------------------------------------------

/// Maximum accepted length of a client-supplied `x-request-id` header.
const MAX_REQUEST_ID_LEN: usize = 128;

/// Accepts a client-supplied request id only when it is short and safe to echo in logs/headers.
fn valid_request_id(value: &str) -> Option<String> {
    if value.is_empty() || value.len() > MAX_REQUEST_ID_LEN {
        return None;
    }
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        .then(|| value.to_owned())
}

/// Parsed W3C `traceparent` header (version-format `trace-id-parent-id-flags`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct TraceParent {
    trace_id: String,
    span_id: String,
    flags: u8,
}

fn is_lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Parses a W3C `traceparent` value. Version `00` is parsed strictly (exactly four fields);
/// higher versions (`01`..=`fe`) accept and ignore trailing fields, as required by the spec.
/// All-zero trace/span ids, uppercase hex, wrong lengths and version `ff` are rejected.
fn parse_traceparent(raw: &str) -> Option<TraceParent> {
    let mut parts = raw.split('-');
    let version = parts.next()?;
    let trace_id = parts.next()?;
    let span_id = parts.next()?;
    let flags = parts.next()?;
    if version.len() != 2 || !is_lower_hex(version) || version == "ff" {
        return None;
    }
    if version == "00" && parts.next().is_some() {
        return None;
    }
    if trace_id.len() != 32 || span_id.len() != 16 || flags.len() != 2 {
        return None;
    }
    if !is_lower_hex(trace_id) || !is_lower_hex(span_id) || !is_lower_hex(flags) {
        return None;
    }
    if trace_id.bytes().all(|byte| byte == b'0') || span_id.bytes().all(|byte| byte == b'0') {
        return None;
    }
    Some(TraceParent {
        trace_id: trace_id.to_owned(),
        span_id: span_id.to_owned(),
        flags: u8::from_str_radix(flags, 16).ok()?,
    })
}

/// Makes the incoming W3C trace context the parent of the request span (only effective when the
/// OpenTelemetry tracing layer is installed).
#[cfg(feature = "otel")]
fn attach_trace_parent(span: &tracing::Span, parent: &TraceParent) {
    use opentelemetry::trace::{
        SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState,
    };
    use tracing_opentelemetry::OpenTelemetrySpanExt;

    let Ok(trace_id) = TraceId::from_hex(&parent.trace_id) else {
        return;
    };
    let Ok(span_id) = SpanId::from_hex(&parent.span_id) else {
        return;
    };
    let flags = if parent.flags & 0x01 != 0 {
        TraceFlags::SAMPLED
    } else {
        TraceFlags::default()
    };
    let span_context = SpanContext::new(trace_id, span_id, flags, true, TraceState::default());
    let _ = span.set_parent(opentelemetry::Context::new().with_remote_span_context(span_context));
}

/// Returns the W3C trace context id (`32 hex chars`) for a span when an OpenTelemetry layer is
/// active, or `None` otherwise.
#[cfg(feature = "otel")]
fn trace_context(span: &tracing::Span) -> Option<(String, String)> {
    use opentelemetry::trace::TraceContextExt;
    use tracing_opentelemetry::OpenTelemetrySpanExt;

    let context = span.context();
    let span_context = context.span().span_context().clone();
    if !span_context.is_valid() {
        return None;
    }
    let flags = if span_context.is_sampled() {
        "01"
    } else {
        "00"
    };
    let trace_id = span_context.trace_id().to_string();
    let traceparent = format!("00-{trace_id}-{}-{flags}", span_context.span_id());
    Some((trace_id, traceparent))
}

#[cfg(not(feature = "otel"))]
fn trace_context(_span: &tracing::Span) -> Option<(String, String)> {
    None
}

/// Extracts the bearer token from `Authorization` when the header uses the `Bearer` scheme.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ")?.trim();
    (!token.is_empty()).then_some(token)
}

fn apply_rate_limit_headers(
    headers: &mut HeaderMap,
    snapshot: &crate::rate_limit::RateLimitSnapshot,
) {
    let reset_seconds =
        snapshot.reset_after.as_secs() + u64::from(snapshot.reset_after.subsec_nanos() > 0);
    let values = [
        ("ratelimit-limit", snapshot.limit.to_string()),
        ("ratelimit-remaining", snapshot.remaining.to_string()),
        ("ratelimit-reset", reset_seconds.to_string()),
    ];
    for (name, value) in values {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(HeaderName::from_static(name), value);
        }
    }
}

/// Per-tenant rate-limit middleware for `/v1` routes. It resolves the API key once, consumes a
/// token, exposes the tenant to [`AuthTenant`] through request extensions and adds
/// `RateLimit-Limit`, `RateLimit-Remaining` and `RateLimit-Reset` headers to allowed and rejected
/// responses. Unauthenticated requests fall through to the normal 401 path without consuming a
/// token; health endpoints and `/metrics` are not wrapped by this middleware.
pub(crate) async fn enforce_rate_limit(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(limiter) = state.rate_limiter() else {
        return next.run(request).await;
    };
    let Some(token) = bearer_token(request.headers()).map(str::to_owned) else {
        return next.run(request).await;
    };
    match state.service().store().lookup_api_key(&token).await {
        Ok(Some(tenant)) => {
            let snapshot = limiter.check_snapshot(tenant);
            if !snapshot.allowed {
                let mut response = ApiError::rate_limited(snapshot.retry_after).into_response();
                apply_rate_limit_headers(response.headers_mut(), &snapshot);
                return response;
            }
            request.extensions_mut().insert(AuthTenant(tenant));
            let mut response = next.run(request).await;
            apply_rate_limit_headers(response.headers_mut(), &snapshot);
            response
        }
        Ok(None) => next.run(request).await,
        Err(err) => {
            tracing::error!(error = %err, "API key lookup failed");
            ApiError::internal("authentication backend unavailable").into_response()
        }
    }
}

/// Middleware that records Prometheus counters/latency, propagates request and trace ids and
/// emits one structured log line per request inside an `http_request` span.
pub(crate) async fn track_metrics(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    use tracing::Instrument;

    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let request_id = request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .and_then(valid_request_id)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let incoming_traceparent = request
        .headers()
        .get("traceparent")
        .and_then(|value| value.to_str().ok())
        .and_then(parse_traceparent);
    let span = tracing::info_span!(
        "http_request",
        "otel.kind" = "server",
        "http.request.method" = %method,
        "url.path" = %path,
        "request_id" = %request_id,
        "http.response.status_code" = tracing::field::Empty,
        "otel.status_code" = tracing::field::Empty,
    );
    #[cfg(feature = "otel")]
    if let Some(parent) = incoming_traceparent.as_ref() {
        attach_trace_parent(&span, parent);
    }
    #[cfg(not(feature = "otel"))]
    let _ = &incoming_traceparent;
    let started = std::time::Instant::now();
    let mut response = next.run(request).instrument(span.clone()).await;
    let elapsed = started.elapsed();
    let status = response.status();
    span.record("http.response.status_code", i64::from(status.as_u16()));
    if status.is_server_error() {
        span.record("otel.status_code", "ERROR");
    }
    state.metrics().record_with_latency(status, elapsed);

    let trace = trace_context(&span);
    let trace_id = trace
        .as_ref()
        .map(|(trace_id, _)| trace_id.as_str())
        .unwrap_or("");
    span.in_scope(|| {
        tracing::info!(
            request_id = %request_id,
            trace_id = %trace_id,
            method = %method,
            path = %path,
            status = status.as_u16(),
            elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            "http_request"
        );
    });

    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        headers.insert(HeaderName::from_static("x-request-id"), value);
    }
    if let Some((_, traceparent)) = trace
        && let Ok(value) = HeaderValue::from_str(&traceparent)
    {
        headers.insert(HeaderName::from_static("traceparent"), value);
    }
    response
}

/// Prometheus metrics in text exposition format (no authentication; expose it on a private
/// network or scrape it from inside the deployment).
#[utoipa::path(
    get,
    path = "/metrics",
    tag = "health",
    responses((status = 200, description = "Prometheus text exposition format", body = String, content_type = "text/plain"))
)]
pub(crate) async fn metrics(State(state): State<AppState>) -> Response {
    let body = state.metrics().render_prometheus();
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

// ---------------------------------------------------------------------------------------------
// Resources and schedules
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct ListResourcesQuery {
    kind: Option<String>,
    active: Option<bool>,
}

/// Create a resource.
#[utoipa::path(
    post,
    path = "/v1/resources",
    tag = "resources",
    request_body = CreateResourceRequest,
    responses(
        (status = 201, description = "Resource created", body = Object),
        (status = 401, description = "Unauthorized", body = ProblemDetails),
        (status = 413, description = "Payload too large", body = ProblemDetails),
        (status = 422, description = "Validation error", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn create_resource(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    body: ApiBody,
) -> Result<(StatusCode, Json<Resource>), ApiError> {
    let body = body.0;
    let request: CreateResourceRequest = parse_body(&body)?;
    let kind = ResourceKind::new(request.kind).map_err(ApiError::from)?;
    let resource = state
        .service()
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind,
            name: request.name,
            policy: request.policy,
            metadata: request.metadata,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(resource)))
}

/// List resources of the authenticated tenant.
#[utoipa::path(
    get,
    path = "/v1/resources",
    tag = "resources",
    params(
        ("kind" = Option<String>, Query, description = "Filter by resource kind"),
        ("active" = Option<bool>, Query, description = "Filter by active flag")
    ),
    responses(
        (status = 200, description = "Resources", body = Object),
        (status = 401, description = "Unauthorized", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn list_resources(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    query: Result<Query<ListResourcesQuery>, QueryRejection>,
) -> Result<Json<ResourceListResponse>, ApiError> {
    let query = parse_query(query)?;
    let kind = query
        .kind
        .map(ResourceKind::new)
        .transpose()
        .map_err(ApiError::from)?;
    let items = state
        .service()
        .list_resources(ResourceFilter {
            tenant_id: tenant,
            kind,
            active: query.active,
        })
        .await?;
    Ok(Json(ResourceListResponse { items }))
}

/// Get a resource by id.
#[utoipa::path(
    get,
    path = "/v1/resources/{id}",
    tag = "resources",
    params(("id" = String, Path, description = "Resource id")),
    responses(
        (status = 200, description = "Resource", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 401, description = "Unauthorized", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn get_resource(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
) -> Result<Json<Resource>, ApiError> {
    let id = parse_id::<ResourceId>(&raw_id, "id")?;
    Ok(Json(state.service().get_resource(tenant, id).await?))
}

/// Partially update a resource (name, policy, active, metadata).
#[utoipa::path(
    patch,
    path = "/v1/resources/{id}",
    tag = "resources",
    params(("id" = String, Path, description = "Resource id")),
    request_body = UpdateResourceRequest,
    responses(
        (status = 200, description = "Updated resource", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 413, description = "Payload too large", body = ProblemDetails),
        (status = 422, description = "Validation error", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn update_resource(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
    body: ApiBody,
) -> Result<Json<Resource>, ApiError> {
    let body = body.0;
    let id = parse_id::<ResourceId>(&raw_id, "id")?;
    let request: UpdateResourceRequest = parse_body(&body)?;
    let resource = state
        .service()
        .update_resource(UpdateResource {
            tenant_id: tenant,
            resource_id: id,
            name: request.name,
            policy: request.policy,
            active: request.active,
            metadata: request.metadata,
        })
        .await?;
    Ok(Json(resource))
}

/// Soft-delete a resource (`active = false`, idempotent). Existing holds and bookings stay
/// valid; new holds/bookings are rejected with `resource_inactive`. Resources are never
/// hard-deleted through the API.
#[utoipa::path(
    delete,
    path = "/v1/resources/{id}",
    tag = "resources",
    params(("id" = String, Path, description = "Resource id")),
    responses(
        (status = 200, description = "Deactivated resource", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 401, description = "Unauthorized", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn delete_resource(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
) -> Result<Json<Resource>, ApiError> {
    let id = parse_id::<ResourceId>(&raw_id, "id")?;
    let resource = state
        .service()
        .update_resource(UpdateResource {
            tenant_id: tenant,
            resource_id: id,
            name: None,
            policy: None,
            active: Some(false),
            metadata: None,
        })
        .await?;
    Ok(Json(resource))
}

/// Replace the schedule of a resource.
#[utoipa::path(
    put,
    path = "/v1/resources/{id}/schedule",
    tag = "schedules",
    params(("id" = String, Path, description = "Resource id")),
    request_body = ScheduleRequest,
    responses(
        (status = 200, description = "Stored schedule", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 413, description = "Payload too large", body = ProblemDetails),
        (status = 422, description = "Validation error", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn put_schedule(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
    body: ApiBody,
) -> Result<Json<Schedule>, ApiError> {
    let body = body.0;
    let id = parse_id::<ResourceId>(&raw_id, "id")?;
    let request: ScheduleRequest = parse_body(&body)?;
    let schedule = Schedule {
        resource_id: id,
        timezone: request.timezone,
        windows: request.windows,
        exceptions: request.exceptions,
    };
    Ok(Json(
        state
            .service()
            .set_schedule(SetSchedule {
                tenant_id: tenant,
                schedule,
            })
            .await?,
    ))
}

/// Get the schedule of a resource.
#[utoipa::path(
    get,
    path = "/v1/resources/{id}/schedule",
    tag = "schedules",
    params(("id" = String, Path, description = "Resource id")),
    responses(
        (status = 200, description = "Schedule", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn get_schedule(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
) -> Result<Json<Schedule>, ApiError> {
    let id = parse_id::<ResourceId>(&raw_id, "id")?;
    state
        .service()
        .get_schedule(tenant, id)
        .await?
        .map(Json)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "not_found",
                "Not found",
                "The resource has no schedule.",
            )
        })
}

// ---------------------------------------------------------------------------------------------
// Availability
// ---------------------------------------------------------------------------------------------

/// Search fixed-duration slots.
#[utoipa::path(
    post,
    path = "/v1/availability/slots",
    tag = "availability",
    request_body = SlotQueryRequest,
    responses(
        (status = 200, description = "Candidate slots", body = Object),
        (status = 404, description = "Unknown resource", body = ProblemDetails),
        (status = 413, description = "Payload too large", body = ProblemDetails),
        (status = 422, description = "Validation error", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn find_slots(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    body: ApiBody,
) -> Result<Json<SlotsResponse>, ApiError> {
    let body = body.0;
    let request: SlotQueryRequest = parse_body(&body)?;
    let units = parse_units(request.units, "units")?;
    let limit = request
        .limit
        .map(|value| {
            usize::try_from(value)
                .map_err(|_| ApiError::validation("limit", "limit is out of range"))
        })
        .transpose()?;
    let slots = state
        .service()
        .find_slots(SlotQuery {
            tenant_id: tenant,
            resource_ids: request.resource_ids,
            from: request.from,
            to: request.to,
            duration: Duration::from_millis(request.duration_ms),
            step: Duration::from_millis(request.step_ms),
            units,
            limit,
        })
        .await?;
    Ok(Json(SlotsResponse { slots }))
}

/// Batch exact-interval availability checks.
#[utoipa::path(
    post,
    path = "/v1/availability/check",
    tag = "availability",
    request_body = AvailabilityCheckRequest,
    responses(
        (status = 200, description = "Availability results", body = Object),
        (status = 404, description = "Unknown resource", body = ProblemDetails),
        (status = 413, description = "Payload too large", body = ProblemDetails),
        (status = 422, description = "Validation error", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn check_availability(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    body: ApiBody,
) -> Result<Json<AvailabilityCheckResponse>, ApiError> {
    let body = body.0;
    let request: AvailabilityCheckRequest = parse_body(&body)?;
    let results = state
        .service()
        .check_availability(tenant, request.items)
        .await?;
    Ok(Json(AvailabilityCheckResponse { results }))
}

// ---------------------------------------------------------------------------------------------
// Holds
// ---------------------------------------------------------------------------------------------

/// Create a hold (supports `Idempotency-Key`).
#[utoipa::path(
    post,
    path = "/v1/holds",
    tag = "holds",
    request_body = CreateHoldRequest,
    responses(
        (status = 201, description = "Hold created", body = Object),
        (status = 409, description = "Insufficient capacity, idempotency conflict or in progress", body = ProblemDetails),
        (status = 413, description = "Payload too large", body = ProblemDetails),
        (status = 422, description = "Validation error", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn create_hold(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    headers: HeaderMap,
    body: ApiBody,
) -> Result<Response, ApiError> {
    let body = body.0;
    let key = idempotency_key(&headers)?;
    let operation = || async {
        let request: CreateHoldRequest = parse_body(&body)?;
        state
            .service()
            .create_hold(CreateHold {
                tenant_id: tenant,
                allocations: request.allocations,
                ttl: request.ttl_ms.map(Duration::from_millis),
                allow_outside_schedule: request.allow_outside_schedule,
                metadata: request.metadata,
            })
            .await
            .map_err(ApiError::from)
    };
    run_idempotent(
        &state,
        tenant,
        "POST /v1/holds",
        key.as_deref(),
        &body,
        StatusCode::CREATED,
        operation,
    )
    .await
}

/// Get a hold by id.
#[utoipa::path(
    get,
    path = "/v1/holds/{id}",
    tag = "holds",
    params(("id" = String, Path, description = "Hold id")),
    responses(
        (status = 200, description = "Hold", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn get_hold(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
) -> Result<Json<Hold>, ApiError> {
    let id = parse_id::<HoldId>(&raw_id, "id")?;
    Ok(Json(state.service().get_hold(tenant, id).await?))
}

/// Release a hold (idempotent).
#[utoipa::path(
    delete,
    path = "/v1/holds/{id}",
    tag = "holds",
    params(("id" = String, Path, description = "Hold id")),
    responses(
        (status = 200, description = "Released (or already released/expired) hold", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 409, description = "Hold already confirmed", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn release_hold(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
) -> Result<Json<Hold>, ApiError> {
    let id = parse_id::<HoldId>(&raw_id, "id")?;
    Ok(Json(state.service().release_hold(tenant, id).await?))
}

/// Confirm a hold into a booking (supports `Idempotency-Key`).
#[utoipa::path(
    post,
    path = "/v1/holds/{id}/confirm",
    tag = "holds",
    params(("id" = String, Path, description = "Hold id")),
    request_body = ConfirmHoldRequest,
    responses(
        (status = 201, description = "Booking confirmed", body = Object),
        (status = 409, description = "Hold expired / not active / idempotency conflict", body = ProblemDetails),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 413, description = "Payload too large", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn confirm_hold(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
    body: ApiBody,
) -> Result<Response, ApiError> {
    let body = body.0;
    let hold_id = parse_id::<HoldId>(&raw_id, "id")?;
    let key = idempotency_key(&headers)?;
    let scope = format!("POST /v1/holds/{hold_id}/confirm");
    let operation = || async {
        let request: ConfirmHoldRequest = parse_body_or_default(&body)?;
        state
            .service()
            .confirm_hold(ConfirmHold {
                tenant_id: tenant,
                hold_id,
                metadata: request.metadata,
            })
            .await
            .map_err(ApiError::from)
    };
    run_idempotent(
        &state,
        tenant,
        &scope,
        key.as_deref(),
        &body,
        StatusCode::CREATED,
        operation,
    )
    .await
}

// ---------------------------------------------------------------------------------------------
// Bookings
// ---------------------------------------------------------------------------------------------

/// Create a booking directly (supports `Idempotency-Key`).
#[utoipa::path(
    post,
    path = "/v1/bookings",
    tag = "bookings",
    request_body = CreateBookingRequest,
    responses(
        (status = 201, description = "Booking created", body = Object),
        (status = 409, description = "Insufficient capacity or idempotency conflict", body = ProblemDetails),
        (status = 413, description = "Payload too large", body = ProblemDetails),
        (status = 422, description = "Validation error", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn create_booking(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    headers: HeaderMap,
    body: ApiBody,
) -> Result<Response, ApiError> {
    let body = body.0;
    let key = idempotency_key(&headers)?;
    let operation = || async {
        let request: CreateBookingRequest = parse_body(&body)?;
        state
            .service()
            .create_booking(CreateBooking {
                tenant_id: tenant,
                allocations: request.allocations,
                allow_outside_schedule: request.allow_outside_schedule,
                metadata: request.metadata,
            })
            .await
            .map_err(ApiError::from)
    };
    run_idempotent(
        &state,
        tenant,
        "POST /v1/bookings",
        key.as_deref(),
        &body,
        StatusCode::CREATED,
        operation,
    )
    .await
}

/// Get a booking by id.
#[utoipa::path(
    get,
    path = "/v1/bookings/{id}",
    tag = "bookings",
    params(("id" = String, Path, description = "Booking id")),
    responses(
        (status = 200, description = "Booking", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn get_booking(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
) -> Result<Json<Booking>, ApiError> {
    let id = parse_id::<BookingId>(&raw_id, "id")?;
    Ok(Json(state.service().get_booking(tenant, id).await?))
}

#[derive(Debug, Deserialize)]
pub(crate) struct ListBookingsQuery {
    resource_id: Option<String>,
    status: Option<String>,
    from: Option<String>,
    to: Option<String>,
    cursor: Option<String>,
    limit: Option<u32>,
}

/// List bookings with filters and cursor pagination (descending by creation time).
#[utoipa::path(
    get,
    path = "/v1/bookings",
    tag = "bookings",
    params(
        ("resource_id" = Option<String>, Query, description = "Bookings with an allocation on this resource"),
        ("status" = Option<String>, Query, description = "Comma-separated statuses: confirmed,cancelled,completed,no_show"),
        ("from" = Option<String>, Query, description = "RFC 3339 lower bound for allocation overlap (requires to)"),
        ("to" = Option<String>, Query, description = "RFC 3339 upper bound for allocation overlap (requires from)"),
        ("limit" = Option<u32>, Query, description = "Page size (default 50, max 200)"),
        ("cursor" = Option<String>, Query, description = "Opaque cursor from a previous page")
    ),
    responses(
        (status = 200, description = "Bookings page", body = Object),
        (status = 422, description = "Validation error", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn list_bookings(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    query: Result<Query<ListBookingsQuery>, QueryRejection>,
) -> Result<Json<PageResponse<Booking>>, ApiError> {
    let query = parse_query(query)?;
    let resource_id = query
        .resource_id
        .as_deref()
        .map(|raw| parse_id::<ResourceId>(raw, "resource_id"))
        .transpose()?;
    let statuses = match query.status.as_deref() {
        Some(raw) => raw
            .split(',')
            .map(|part| parse_booking_status(part.trim()))
            .collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    let overlapping = match (query.from.as_deref(), query.to.as_deref()) {
        (None, None) => None,
        (Some(from), Some(to)) => Some(
            TimeRange::new(parse_timestamp(from, "from")?, parse_timestamp(to, "to")?)
                .map_err(ApiError::from)?,
        ),
        _ => {
            return Err(ApiError::validation(
                "from",
                "from and to must be provided together",
            ));
        }
    };
    let page = state
        .service()
        .list_bookings(BookingFilter {
            tenant_id: tenant,
            resource_id,
            statuses,
            overlapping,
            cursor: query.cursor,
            limit: query.limit,
        })
        .await?;
    Ok(Json(PageResponse {
        items: page.items,
        next_cursor: page.next_cursor,
    }))
}

/// Cancel a booking (idempotent; supports `Idempotency-Key`).
#[utoipa::path(
    post,
    path = "/v1/bookings/{id}/cancel",
    tag = "bookings",
    params(("id" = String, Path, description = "Booking id")),
    request_body = CancelBookingRequest,
    responses(
        (status = 200, description = "Cancelled booking", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 409, description = "Invalid transition or idempotency conflict", body = ProblemDetails),
        (status = 413, description = "Payload too large", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn cancel_booking(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
    body: ApiBody,
) -> Result<Response, ApiError> {
    let body = body.0;
    let booking_id = parse_id::<BookingId>(&raw_id, "id")?;
    let key = idempotency_key(&headers)?;
    let scope = format!("POST /v1/bookings/{booking_id}/cancel");
    let operation = || async {
        let request: CancelBookingRequest = parse_body_or_default(&body)?;
        state
            .service()
            .cancel_booking(CancelBooking {
                tenant_id: tenant,
                booking_id,
                reason: request.reason,
            })
            .await
            .map_err(ApiError::from)
    };
    run_idempotent(
        &state,
        tenant,
        &scope,
        key.as_deref(),
        &body,
        StatusCode::OK,
        operation,
    )
    .await
}

/// Atomically reschedule a confirmed booking (keeps its id and metadata; supports
/// `Idempotency-Key`).
#[utoipa::path(
    post,
    path = "/v1/bookings/{id}/reschedule",
    tag = "bookings",
    params(("id" = String, Path, description = "Booking id")),
    request_body = RescheduleBookingRequest,
    responses(
        (status = 200, description = "Rescheduled booking", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 409, description = "Insufficient capacity, invalid transition or idempotency conflict", body = ProblemDetails),
        (status = 413, description = "Payload too large", body = ProblemDetails),
        (status = 422, description = "Validation error", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn reschedule_booking(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
    body: ApiBody,
) -> Result<Response, ApiError> {
    let body = body.0;
    let booking_id = parse_id::<BookingId>(&raw_id, "id")?;
    let key = idempotency_key(&headers)?;
    let scope = format!("POST /v1/bookings/{booking_id}/reschedule");
    let operation = || async {
        let request: RescheduleBookingRequest = parse_body(&body)?;
        state
            .service()
            .reschedule_booking(RescheduleBooking {
                tenant_id: tenant,
                booking_id,
                allocations: request.allocations,
                allow_outside_schedule: request.allow_outside_schedule,
            })
            .await
            .map_err(ApiError::from)
    };
    run_idempotent(
        &state,
        tenant,
        &scope,
        key.as_deref(),
        &body,
        StatusCode::OK,
        operation,
    )
    .await
}

/// Mark a booking as completed.
#[utoipa::path(
    post,
    path = "/v1/bookings/{id}/complete",
    tag = "bookings",
    params(("id" = String, Path, description = "Booking id")),
    responses(
        (status = 200, description = "Completed booking", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 409, description = "Invalid transition", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn complete_booking(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
) -> Result<Json<Booking>, ApiError> {
    let id = parse_id::<BookingId>(&raw_id, "id")?;
    Ok(Json(state.service().complete_booking(tenant, id).await?))
}

/// Mark a booking as no-show.
#[utoipa::path(
    post,
    path = "/v1/bookings/{id}/no-show",
    tag = "bookings",
    params(("id" = String, Path, description = "Booking id")),
    responses(
        (status = 200, description = "No-show booking", body = Object),
        (status = 404, description = "Not found", body = ProblemDetails),
        (status = 409, description = "Invalid transition", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn no_show_booking(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    Path(raw_id): Path<String>,
) -> Result<Json<Booking>, ApiError> {
    let id = parse_id::<BookingId>(&raw_id, "id")?;
    Ok(Json(state.service().mark_no_show(tenant, id).await?))
}

// ---------------------------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct ListEventsQuery {
    after: Option<i64>,
    limit: Option<u32>,
}

/// Poll the outbox feed.
#[utoipa::path(
    get,
    path = "/v1/events",
    tag = "events",
    params(
        ("after" = Option<i64>, Query, description = "Last seen sequence number"),
        ("limit" = Option<u32>, Query, description = "Maximum number of events (default 100, max 1000)")
    ),
    responses(
        (status = 200, description = "Events page", body = Object),
        (status = 422, description = "Validation error", body = ProblemDetails),
        (status = 429, description = "Rate limited (when a rate limiter is configured)", body = ProblemDetails)
    )
)]
pub(crate) async fn list_events(
    State(state): State<AppState>,
    AuthTenant(tenant): AuthTenant,
    query: Result<Query<ListEventsQuery>, QueryRejection>,
) -> Result<Json<EventsResponse>, ApiError> {
    let query = parse_query(query)?;
    let events = state
        .service()
        .list_events(
            tenant,
            query.after.map(EventSeq::new),
            query.limit.unwrap_or(100),
        )
        .await?;
    let next_after = events.last().map(|event| event.seq.get());
    Ok(Json(EventsResponse { events, next_after }))
}

// ---------------------------------------------------------------------------------------------
// OpenAPI document
// ---------------------------------------------------------------------------------------------

#[derive(utoipa::OpenApi)]
#[openapi(
    info(
        title = "booking-kit API",
        version = env!("CARGO_PKG_VERSION"),
        description = "Reference HTTP API for the booking-kit kernel (availability, holds and bookings). Authenticate with `Authorization: Bearer <api-key>`."
    ),
    paths(
        healthz,
        readyz,
        metrics,
        create_resource,
        list_resources,
        get_resource,
        update_resource,
        delete_resource,
        put_schedule,
        get_schedule,
        find_slots,
        check_availability,
        create_hold,
        get_hold,
        release_hold,
        confirm_hold,
        create_booking,
        list_bookings,
        get_booking,
        cancel_booking,
        reschedule_booking,
        complete_booking,
        no_show_booking,
        list_events
    ),
    components(schemas(
        ProblemDetails,
        crate::error::FieldError,
        CreateResourceRequest,
        UpdateResourceRequest,
        ScheduleRequest,
        SlotQueryRequest,
        AvailabilityCheckRequest,
        CreateHoldRequest,
        ConfirmHoldRequest,
        CreateBookingRequest,
        RescheduleBookingRequest,
        CancelBookingRequest
    ))
)]
struct ApiDoc;

/// Returns the generated OpenAPI document for the router.
pub fn openapi() -> utoipa::openapi::OpenApi {
    <ApiDoc as utoipa::OpenApi>::openapi()
}

// Silence unused-import warnings when a feature subset is compiled.
#[allow(dead_code)]
fn _dto_anchors(_: Option<AvailabilityQuery>) {}

#[cfg(test)]
mod traceparent_tests {
    use super::*;

    #[test]
    fn parses_valid_w3c_traceparent() {
        let parsed = parse_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
            .expect("valid traceparent");
        assert_eq!(parsed.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(parsed.span_id, "00f067aa0ba902b7");
        assert_eq!(parsed.flags, 1);
        assert_eq!(
            parse_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00")
                .expect("unsampled")
                .flags,
            0
        );
        // Future versions may carry extra fields.
        assert!(
            parse_traceparent("01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra")
                .is_some()
        );
    }

    #[test]
    fn rejects_malformed_traceparent_values() {
        for invalid in [
            "",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
            "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e473g-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-1",
        ] {
            assert!(parse_traceparent(invalid).is_none(), "{invalid:?}");
        }
    }
}
