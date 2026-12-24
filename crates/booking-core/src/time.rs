//! Time primitives. All stored intervals are half-open instant ranges `[start, end)`.

use crate::error::ValidationError;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Half-open interval `[start, end)` with `start < end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TimeRange {
    pub start: Timestamp,
    pub end: Timestamp,
}

impl TimeRange {
    /// Creates a validated half-open range.
    pub fn new(start: Timestamp, end: Timestamp) -> Result<Self, ValidationError> {
        if start >= end {
            return Err(ValidationError::new("during", "end must be after start"));
        }
        Ok(Self { start, end })
    }

    pub(crate) fn new_unchecked(start: Timestamp, end: Timestamp) -> Self {
        debug_assert!(start < end);
        Self { start, end }
    }

    /// True when the two half-open ranges share at least one instant.
    /// Adjacent ranges (`[a, b)` and `[b, c)`) do not overlap.
    pub fn overlaps(&self, other: &TimeRange) -> bool {
        self.start < other.end && other.start < self.end
    }

    /// True when `other` is fully contained in `self`.
    pub fn contains(&self, other: &TimeRange) -> bool {
        self.start <= other.start && other.end <= self.end
    }

    /// Exact length in milliseconds (always `>= 0` for ranges built through this crate).
    pub fn duration_ms(&self) -> i64 {
        self.end
            .as_millisecond()
            .saturating_sub(self.start.as_millisecond())
    }

    /// Exact length as a `Duration` with millisecond precision.
    pub fn duration(&self) -> Duration {
        Duration::from_millis(self.duration_ms().max(0) as u64)
    }
}

/// Adds `ms` milliseconds to an instant, returning `None` on timestamp overflow.
pub(crate) fn add_ms(ts: Timestamp, ms: i64) -> Option<Timestamp> {
    ts.as_millisecond()
        .checked_add(ms)
        .and_then(|total| Timestamp::from_millisecond(total).ok())
}

/// Subtracts `ms` milliseconds from an instant, returning `None` on timestamp overflow.
pub(crate) fn sub_ms(ts: Timestamp, ms: i64) -> Option<Timestamp> {
    add_ms(ts, ms.checked_neg()?)
}

/// Converts a `Duration` to integer milliseconds, rejecting values that do not fit `i64`.
pub fn duration_to_ms(duration: Duration, field: &str) -> Result<i64, ValidationError> {
    i64::try_from(duration.as_millis())
        .map_err(|_| ValidationError::new(field, "duration is too large"))
}
