//! Persistence port. Stores provide transactional primitives; `booking-core` owns the rules.

use crate::booking::{Allocation, Booking, BookingStatus, Hold, HoldStatus, NewEvent, OutboxEvent};
use crate::error::StoreError;
use crate::ids::{BookingId, EventSeq, HoldId, ResourceId, TenantId};
use crate::resource::{Resource, ResourceFilter};
use crate::schedule::Schedule;
use crate::time::TimeRange;
use async_trait::async_trait;
use jiff::Timestamp;
use std::num::NonZeroU32;

/// Who owns an allocation row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AllocationOwner {
    Hold(HoldId),
    Booking(BookingId),
}

/// One active allocation row as consumed by the capacity sweep.
///
/// SQL stores materialize one row per unit (`units = 1`); other stores may return a single
/// row carrying the requested `units`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocationRow {
    pub resource_id: ResourceId,
    pub blocked: TimeRange,
    pub units: NonZeroU32,
}

/// Cursor for descending `(created_at, id)` pagination of bookings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BookingCursor {
    pub created_at: Timestamp,
    pub id: BookingId,
}

/// Page request passed to `StoreTx::list_bookings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageRequest {
    /// Maximum number of rows to return.
    pub limit: usize,
    /// Return rows strictly after this cursor in `(created_at DESC, id DESC)` order.
    pub after: Option<BookingCursor>,
}

/// Tenant-scoped store handle. Cloning a store shares the same underlying data.
///
/// `begin` starts a write transaction that owns the necessary locks; `snapshot` starts a
/// consistent read-only view. Dropping a transaction without calling `commit` rolls it back
/// (and releases any locks).
#[async_trait]
pub trait Store: Send + Sync {
    async fn begin(&self) -> Result<Box<dyn StoreTx>, StoreError>;
    async fn snapshot(&self) -> Result<Box<dyn StoreTx>, StoreError>;
}

/// Transactional primitives used by the service layer.
///
/// Contract:
/// - every method is scoped by `tenant`;
/// - `get_*` / `lock_*` calls inside a write transaction see the transaction's own writes;
/// - `lock_resource` and `get_hold` in a write transaction acquire a row/record lock;
/// - `insert_allocations` returns [`StoreError::Conflict`] when a uniqueness/exclusion
///   constraint rejects the write;
/// - implementations must never apply business rules.
#[async_trait]
pub trait StoreTx: Send {
    // ----- housekeeping -------------------------------------------------------------
    /// Marks expired active holds as `expired` and deactivates their allocations.
    async fn purge_expired_holds(&mut self, now: Timestamp) -> Result<(), StoreError>;

    // ----- resources and schedules ---------------------------------------------------
    async fn insert_resource(&mut self, resource: &Resource) -> Result<(), StoreError>;
    async fn update_resource(&mut self, resource: &Resource) -> Result<(), StoreError>;
    async fn lock_resource(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Resource>, StoreError>;
    async fn get_resource(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Resource>, StoreError>;
    async fn list_resources(
        &mut self,
        filter: &ResourceFilter,
    ) -> Result<Vec<Resource>, StoreError>;
    async fn put_schedule(
        &mut self,
        tenant: TenantId,
        schedule: &Schedule,
    ) -> Result<(), StoreError>;
    async fn get_schedule(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Schedule>, StoreError>;

    // ----- allocations ---------------------------------------------------------------
    /// Active allocation rows overlapping `range`.
    ///
    /// Rows of holds that are no longer `active` or whose `expires_at <= now` are NOT returned,
    /// even if they have not been purged yet. Rows of cancelled bookings are NOT returned.
    async fn active_allocations(
        &mut self,
        tenant: TenantId,
        resources: &[ResourceId],
        range: TimeRange,
        now: Timestamp,
    ) -> Result<Vec<AllocationRow>, StoreError>;

    /// Inserts the allocation rows of a hold or booking.
    ///
    /// The owning hold/booking row has already been inserted in the same transaction.
    async fn insert_allocations(
        &mut self,
        tenant: TenantId,
        owner: AllocationOwner,
        allocations: &[Allocation],
    ) -> Result<(), StoreError>;

    // ----- holds ---------------------------------------------------------------------
    async fn insert_hold(&mut self, hold: &Hold) -> Result<(), StoreError>;
    async fn get_hold(&mut self, tenant: TenantId, id: HoldId) -> Result<Option<Hold>, StoreError>;
    /// Changes the status of an active hold and, for `released`/`expired`, deactivates its
    /// allocations. Must not be used for confirmation (see `confirm_hold`).
    async fn transition_hold(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        to: HoldStatus,
        at: Timestamp,
    ) -> Result<(), StoreError>;
    /// Atomically inserts `booking`, transfers the hold's active allocations to it, and marks
    /// the hold as `confirmed` with `ended_at = at` and `confirmed_booking_id = booking.id`.
    async fn confirm_hold(
        &mut self,
        tenant: TenantId,
        hold_id: HoldId,
        booking: &Booking,
        at: Timestamp,
    ) -> Result<(), StoreError>;

    // ----- bookings ------------------------------------------------------------------
    async fn insert_booking(&mut self, booking: &Booking) -> Result<(), StoreError>;
    async fn get_booking(
        &mut self,
        tenant: TenantId,
        id: BookingId,
    ) -> Result<Option<Booking>, StoreError>;
    async fn list_bookings(
        &mut self,
        filter: &BookingFilter,
        page: PageRequest,
    ) -> Result<Vec<Booking>, StoreError>;
    /// Updates status and timestamps. When `release_allocations` is true, the booking's
    /// allocations become inactive.
    async fn set_booking_status(
        &mut self,
        tenant: TenantId,
        id: BookingId,
        status: BookingStatus,
        at: Timestamp,
        reason: Option<&str>,
        release_allocations: bool,
    ) -> Result<(), StoreError>;

    /// Deactivates every active allocation row owned by the booking. Used by rescheduling before
    /// the new allocations are inserted; the surrounding transaction keeps the swap atomic.
    async fn deactivate_booking_allocations(
        &mut self,
        tenant: TenantId,
        booking_id: BookingId,
    ) -> Result<(), StoreError>;

    /// Persists the result of a reschedule: updates `updated_at` and, for stores that embed
    /// allocations in the booking record, replaces them with `booking.allocations`. SQL stores
    /// derive allocations from the allocation rows and only update `updated_at`.
    async fn update_booking_reschedule(
        &mut self,
        tenant: TenantId,
        booking: &Booking,
    ) -> Result<(), StoreError>;

    // ----- outbox --------------------------------------------------------------------
    async fn append_events(&mut self, events: &[NewEvent]) -> Result<(), StoreError>;
    async fn list_events(
        &mut self,
        tenant: TenantId,
        after: Option<EventSeq>,
        limit: u32,
    ) -> Result<Vec<OutboxEvent>, StoreError>;

    // ----- transaction control -------------------------------------------------------
    async fn commit(self: Box<Self>) -> Result<(), StoreError>;
    async fn rollback(self: Box<Self>) -> Result<(), StoreError>;
}

/// Tenant-scoped filter for listing bookings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookingFilter {
    pub tenant_id: TenantId,
    /// Only bookings having at least one allocation on this resource.
    pub resource_id: Option<ResourceId>,
    /// Empty means all statuses.
    pub statuses: Vec<BookingStatus>,
    /// Only bookings with at least one allocation whose actual interval overlaps this range.
    pub overlapping: Option<TimeRange>,
    /// Opaque keyset cursor from a previous page.
    pub cursor: Option<String>,
    /// Default 50, max 200.
    pub limit: Option<u32>,
}
