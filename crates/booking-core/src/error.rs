//! Error types for the booking kernel.

use crate::booking::BookingStatus;
use crate::ids::ResourceId;
use serde::{Deserialize, Serialize};

/// A field-level validation problem. `field` uses the dot/bracket notation of the public API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{field}: {message}")]
pub struct ValidationError {
    pub field: String,
    pub message: String,
}

impl ValidationError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

/// Infrastructure failure reported by a [`crate::store::Store`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// A uniqueness/exclusion/lock conflict was detected by the backend.
    #[error("store conflict: {0}")]
    Conflict(String),
    /// Any other backend failure (connection, query, serialization of persisted state).
    #[error("store backend error: {0}")]
    Backend(String),
}

/// Domain error. Every variant maps to a stable public error code at the HTTP layer.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    Validation(#[from] ValidationError),

    #[error("not found")]
    NotFound,

    #[error("resource {0} has no schedule")]
    ScheduleMissing(ResourceId),

    #[error("resource {0} is inactive")]
    ResourceInactive(ResourceId),

    #[error("allocation is outside the schedule of resource {0}")]
    OutsideSchedule(ResourceId),

    #[error("duration is not allowed for resource {0}")]
    DurationNotAllowed(ResourceId),

    #[error("allocation violates the advance rules of resource {0}")]
    AdvanceViolation(ResourceId),

    #[error("insufficient capacity for resource {0}")]
    InsufficientCapacity(ResourceId),

    #[error("overlapping allocations for resource {0}")]
    OverlappingAllocations(ResourceId),

    #[error("hold has expired")]
    HoldExpired,

    #[error("hold is not active")]
    HoldNotActive,

    #[error("invalid booking transition from {from:?} to {to:?}")]
    InvalidTransition {
        from: BookingStatus,
        to: BookingStatus,
    },

    #[error("quote rejected: {0}")]
    QuoteRejected(String),

    #[error(transparent)]
    Store(#[from] StoreError),
}
