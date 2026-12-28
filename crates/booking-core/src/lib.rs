//! # booking-core
//!
//! Headless, storage-agnostic booking kernel: availability, holds and reservations for any
//! resource that can be booked.
//!
//! The crate is pure: it has no I/O, no async runtime dependency and no `unsafe`.
//! Persistence is provided by implementations of [`Store`] / [`StoreTx`] (see
//! `booking-store-memory` for the reference implementation).

#![forbid(unsafe_code)]

mod availability;
mod booking;
mod error;
mod ids;
mod pricing;
mod resource;
mod schedule;
mod serde_util;
mod service;
mod store;
mod time;

pub use availability::{
    AvailabilityQuery, AvailabilityResult, Slot, SlotQuery, UnavailableReason, peak_usage,
    resolve_windows,
};
pub use booking::{
    Allocation, AllocationRequest, Booking, BookingStatus, EventKind, Hold, HoldStatus, NewEvent,
    OutboxEvent,
};
pub use error::{Error, StoreError, ValidationError};
pub use ids::{
    BookingId, EventId, EventSeq, HoldId, IdGenerator, ResourceId, TenantId, UuidV7Generator,
};
/// Re-exported so stores and embedders can name the timestamp type without a direct `jiff`
/// dependency.
pub use jiff::Timestamp;
pub use pricing::{QuoteProvider, QuoteRequest, QuoteSnapshot};
pub use resource::{
    MAX_CAPACITY, MAX_KIND_BYTES, MAX_METADATA_BYTES, MAX_RESOURCE_NAME_CHARS, Resource,
    ResourceFilter, ResourceKind, ResourcePolicy,
};
pub use schedule::{
    CivilWindow, MAX_EXCEPTIONS, MAX_SCHEDULE_RESOLUTION_DAYS, MAX_WEEKLY_WINDOWS,
    MAX_WINDOWS_PER_EXCEPTION, Schedule, ScheduleException, Weekday, WeeklyWindow, merge_ranges,
    resolve_schedule_windows,
};
pub use service::{
    BookingService, CancelBooking, Clock, ConfirmHold, CreateBooking, CreateHold, CreateResource,
    MAX_EVENT_PAGE, MAX_SLOT_QUERY_RESOURCES, Page, RescheduleBooking, ServiceConfig, SetSchedule,
    SystemClock, UpdateResource,
};
pub use store::{
    AllocationOwner, AllocationRow, BookingCursor, BookingFilter, PageRequest, Store, StoreTx,
};
pub use time::{TimeRange, duration_to_ms};
