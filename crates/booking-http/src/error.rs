//! RFC 9457 problem+json error responses and mapping from domain errors.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use booking_core::{Error, StoreError, ValidationError};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

const PROBLEM_BASE: &str = "https://booking-kit.dev/problems/";

/// RFC 9457 problem details body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    #[schema(rename = "type")]
    pub type_uri: String,
    pub title: String,
    /// Kept as `u16` because OpenAPI `integer` schemas do not allow the `i32` range to be
    /// constrained here; the HTTP status code is identical.
    pub status: u16,
    pub code: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldError>,
}

/// Field-level validation problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FieldError {
    pub field: String,
    pub message: String,
}

/// Error returned by every HTTP handler. Rendered as `application/problem+json`.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: String,
    pub title: String,
    pub detail: String,
    pub errors: Vec<FieldError>,
    pub retry_after_seconds: Option<u64>,
}

impl ApiError {
    pub fn new(
        status: StatusCode,
        code: impl Into<String>,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            status,
            code: code.into(),
            title: title.into(),
            detail: detail.into(),
            errors: Vec::new(),
            retry_after_seconds: None,
        }
    }

    /// Builds a `429 rate_limited` problem with a `Retry-After` hint in whole seconds.
    pub fn rate_limited(retry_after: std::time::Duration) -> Self {
        let seconds = (retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0)).max(1);
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "rate_limited".into(),
            title: "Too many requests".into(),
            detail: format!("Rate limit exceeded; retry after {seconds} second(s)."),
            errors: Vec::new(),
            retry_after_seconds: Some(seconds),
        }
    }

    pub fn validation(field: impl Into<String>, message: impl Into<String>) -> Self {
        let field = field.into();
        let message = message.into();
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: "validation_error".into(),
            title: "Validation failed".into(),
            detail: format!("{field}: {message}"),
            errors: vec![FieldError { field, message }],
            retry_after_seconds: None,
        }
    }

    pub fn invalid_body(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "validation_error",
            "Invalid request body",
            detail,
        )
    }

    pub fn invalid_query(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "validation_error",
            "Invalid query parameters",
            detail,
        )
    }

    pub fn unauthorized(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Unauthorized",
            detail,
        )
    }

    pub fn conflict(code: &'static str, title: &'static str, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, title, detail)
    }

    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "Internal server error",
            detail,
        )
    }

    pub fn problem_body(&self) -> ProblemDetails {
        ProblemDetails {
            type_uri: format!("{PROBLEM_BASE}{}", self.code.replace('_', "-")),
            title: self.title.clone(),
            status: self.status.as_u16(),
            code: self.code.clone(),
            detail: self.detail.clone(),
            errors: self.errors.clone(),
        }
    }
}

impl From<ValidationError> for ApiError {
    fn from(value: ValidationError) -> Self {
        Self::validation(value.field, value.message)
    }
}

impl From<Error> for ApiError {
    fn from(err: Error) -> Self {
        match err {
            Error::Validation(validation) => ApiError::from(validation),
            Error::NotFound => ApiError::new(
                StatusCode::NOT_FOUND,
                "not_found",
                "Not found",
                "The requested entity does not exist.",
            ),
            Error::ScheduleMissing(id) => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "schedule_missing",
                "Schedule missing",
                format!("Resource {id} has no schedule; set one or use allow_outside_schedule."),
            ),
            Error::ResourceInactive(id) => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "resource_inactive",
                "Resource inactive",
                format!("Resource {id} is inactive."),
            ),
            Error::OutsideSchedule(id) => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "outside_schedule",
                "Outside schedule",
                format!("The allocation is outside the schedule of resource {id}."),
            ),
            Error::DurationNotAllowed(id) => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "duration_not_allowed",
                "Duration not allowed",
                format!("The requested duration is not allowed for resource {id}."),
            ),
            Error::AdvanceViolation(id) => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "advance_violation",
                "Advance rule violated",
                format!("The allocation violates the advance rules of resource {id}."),
            ),
            Error::OverlappingAllocations(id) => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "overlapping_allocations",
                "Overlapping allocations",
                format!("The request contains overlapping allocations for resource {id}."),
            ),
            Error::InsufficientCapacity(id) => ApiError::new(
                StatusCode::CONFLICT,
                "insufficient_capacity",
                "Insufficient capacity",
                format!(
                    "Resource {id} does not have enough free units for the requested interval."
                ),
            ),
            Error::HoldExpired => ApiError::conflict(
                "hold_expired",
                "Hold expired",
                "The hold has expired; create a new hold or booking.",
            ),
            Error::HoldNotActive => ApiError::conflict(
                "hold_not_active",
                "Hold not active",
                "The hold is not active; it was already released, confirmed or expired.",
            ),
            Error::InvalidTransition { from, to } => ApiError::new(
                StatusCode::CONFLICT,
                "invalid_transition",
                "Invalid booking transition",
                format!("Cannot change a booking from {from:?} to {to:?}."),
            ),
            Error::QuoteRejected(message) => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "quote_rejected",
                "Quote rejected",
                message,
            ),
            Error::Store(store_error) => match store_error {
                StoreError::Conflict(message) => {
                    tracing::warn!(error = %message, "store reported a conflict");
                    ApiError::new(
                        StatusCode::CONFLICT,
                        "insufficient_capacity",
                        "Insufficient capacity",
                        "The request conflicts with an existing allocation.",
                    )
                }
                StoreError::Backend(message) => {
                    tracing::error!(error = %message, "store backend failure");
                    ApiError::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal_error",
                        "Internal server error",
                        "An unexpected error occurred.",
                    )
                }
                _ => {
                    tracing::error!("unknown store error variant");
                    ApiError::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal_error",
                        "Internal server error",
                        "An unexpected error occurred.",
                    )
                }
            },
            _ => {
                tracing::error!("unknown domain error variant");
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "Internal server error",
                    "An unexpected error occurred.",
                )
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let problem = self.problem_body();
        let mut response = Json(problem).into_response();
        *response.status_mut() = self.status;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        if let Some(seconds) = self.retry_after_seconds
            && let Ok(value) = HeaderValue::from_str(&seconds.to_string())
        {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        response
    }
}
