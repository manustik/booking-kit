//! Allocations, holds, bookings and outbox events.

use crate::error::{Error, ValidationError};
use crate::ids::{BookingId, EventId, EventSeq, HoldId, ResourceId, TenantId};
use crate::pricing::QuoteSnapshot;
use crate::resource::{ResourcePolicy, policy_duration_ms};
use crate::time::{TimeRange, add_ms, sub_ms};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::num::NonZeroU32;

fn default_units() -> NonZeroU32 {
    NonZeroU32::MIN
}

/// One resource requested for one time interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllocationRequest {
    pub resource_id: ResourceId,
    pub during: TimeRange,
    #[serde(default = "default_units")]
    pub units: NonZeroU32,
}

/// Stored allocation: actual interval plus the blocked interval that consumes capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allocation {
    pub resource_id: ResourceId,
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
    pub blocked_start: Timestamp,
    pub blocked_end: Timestamp,
    pub units: NonZeroU32,
}

impl Allocation {
    /// Actual `[start, end)` interval shown to the customer.
    pub fn during(&self) -> TimeRange {
        TimeRange::new_unchecked(self.starts_at, self.ends_at)
    }

    /// `[start - buffer_before, end + buffer_after)` interval consuming capacity.
    pub fn blocked(&self) -> TimeRange {
        TimeRange::new_unchecked(self.blocked_start, self.blocked_end)
    }

    /// Builds a stored allocation, snapshotting the resource buffers at write time.
    pub fn from_request(
        request: &AllocationRequest,
        policy: &ResourcePolicy,
    ) -> Result<Self, Error> {
        let duration_ms = request.during.duration_ms();
        let buffer_before_ms = policy_duration_ms(policy.buffer_before, "policy.buffer_before_ms")?;
        let buffer_after_ms = policy_duration_ms(policy.buffer_after, "policy.buffer_after_ms")?;
        let blocked_start = sub_ms(request.during.start, buffer_before_ms).ok_or_else(|| {
            ValidationError::new(
                "allocations",
                "blocked interval is outside the supported range",
            )
        })?;
        let blocked_end = add_ms(
            request.during.start,
            duration_ms
                .checked_add(buffer_after_ms)
                .ok_or_else(|| ValidationError::new("allocations", "duration is too large"))?,
        )
        .ok_or_else(|| {
            ValidationError::new(
                "allocations",
                "blocked interval is outside the supported range",
            )
        })?;
        Ok(Self {
            resource_id: request.resource_id,
            starts_at: request.during.start,
            ends_at: request.during.end,
            blocked_start,
            blocked_end,
            units: request.units,
        })
    }
}

/// Lifecycle status of a hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HoldStatus {
    Active,
    Confirmed,
    Released,
    Expired,
}

/// A short-lived reservation of allocations while the customer checks out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub id: HoldId,
    pub tenant_id: TenantId,
    pub status: HoldStatus,
    pub allocations: Vec<Allocation>,
    pub expires_at: Timestamp,
    pub created_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    pub confirmed_booking_id: Option<BookingId>,
    pub metadata: Value,
    /// Opaque snapshot returned by the configured [`crate::QuoteProvider`], if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<QuoteSnapshot>,
}

impl Hold {
    /// Logical status at `now`: an `active` hold whose `expires_at <= now` is expired
    /// even if the storage has not purged it yet.
    pub fn status_at(&self, now: Timestamp) -> HoldStatus {
        if self.status == HoldStatus::Active && self.expires_at <= now {
            HoldStatus::Expired
        } else {
            self.status
        }
    }

    /// True while the hold reserves capacity at `now`.
    pub fn is_effective_active(&self, now: Timestamp) -> bool {
        self.status == HoldStatus::Active && self.expires_at > now
    }
}

/// Lifecycle status of a booking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BookingStatus {
    Confirmed,
    Cancelled,
    Completed,
    NoShow,
}

impl BookingStatus {
    /// Terminal statuses keep their allocations as history.
    pub fn is_terminal(self) -> bool {
        self != BookingStatus::Confirmed
    }
}

/// A confirmed reservation with one or more allocations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Booking {
    pub id: BookingId,
    pub tenant_id: TenantId,
    pub status: BookingStatus,
    pub allocations: Vec<Allocation>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub cancelled_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
    pub no_show_at: Option<Timestamp>,
    pub cancel_reason: Option<String>,
    pub metadata: Value,
    /// Opaque snapshot returned by the configured [`crate::QuoteProvider`], if any. Confirming a
    /// hold copies its snapshot; rescheduling recomputes it when a provider is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<QuoteSnapshot>,
}

/// Kind of outbox event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum EventKind {
    #[serde(rename = "hold.created")]
    HoldCreated,
    #[serde(rename = "hold.released")]
    HoldReleased,
    #[serde(rename = "hold.confirmed")]
    HoldConfirmed,
    #[serde(rename = "booking.created")]
    BookingCreated,
    #[serde(rename = "booking.cancelled")]
    BookingCancelled,
    #[serde(rename = "booking.completed")]
    BookingCompleted,
    #[serde(rename = "booking.no_show")]
    BookingNoShow,
    #[serde(rename = "booking.rescheduled")]
    BookingRescheduled,
}

/// Event to be appended to the outbox. The store assigns the `seq`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    pub id: EventId,
    pub tenant_id: TenantId,
    pub kind: EventKind,
    pub booking_id: Option<BookingId>,
    pub hold_id: Option<HoldId>,
    pub occurred_at: Timestamp,
    pub payload: Value,
}

/// Immutable outbox event as returned by the event feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutboxEvent {
    pub seq: EventSeq,
    pub id: EventId,
    pub tenant_id: TenantId,
    pub kind: EventKind,
    pub booking_id: Option<BookingId>,
    pub hold_id: Option<HoldId>,
    pub occurred_at: Timestamp,
    pub payload: Value,
}
