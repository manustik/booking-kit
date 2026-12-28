//! In-memory reference implementation of the `booking-core` store port.
//!
//! Write transactions are serialized behind a mutex, which makes it a convenient store for
//! tests, docs and examples. It is not durable: do not use it in production.

#![forbid(unsafe_code)]

use async_trait::async_trait;
use booking_core::{
    Allocation, AllocationOwner, AllocationRow, Booking, BookingFilter, BookingId, BookingStatus,
    EventSeq, Hold, HoldId, HoldStatus, NewEvent, OutboxEvent, PageRequest, Resource,
    ResourceFilter, ResourceId, Schedule, Store, StoreError, StoreTx, TenantId, TimeRange,
    Timestamp,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, OwnedMutexGuard};

#[derive(Debug, Clone)]
struct StoredAllocation {
    tenant_id: TenantId,
    owner: AllocationOwner,
    allocation: Allocation,
    active: bool,
}

#[derive(Debug, Clone)]
struct State {
    resources: HashMap<ResourceId, Resource>,
    schedules: HashMap<ResourceId, Schedule>,
    holds: HashMap<HoldId, Hold>,
    bookings: HashMap<BookingId, Booking>,
    allocations: Vec<StoredAllocation>,
    events: Vec<OutboxEvent>,
    next_seq: i64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            resources: HashMap::new(),
            schedules: HashMap::new(),
            holds: HashMap::new(),
            bookings: HashMap::new(),
            allocations: Vec::new(),
            events: Vec::new(),
            next_seq: 1,
        }
    }
}

/// In-memory store. Clones share the same state.
#[derive(Debug, Clone, Default)]
pub struct MemoryStore {
    state: Arc<Mutex<State>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl Store for MemoryStore {
    async fn begin(&self) -> Result<Box<dyn StoreTx>, StoreError> {
        // Serialize writers: the transaction owns the mutex guard until commit/rollback/drop.
        let guard = self.state.clone().lock_owned().await;
        let working = guard.clone();
        Ok(Box::new(MemoryTx {
            guard: Some(guard),
            working: Some(working),
            read_only: false,
        }))
    }

    async fn snapshot(&self) -> Result<Box<dyn StoreTx>, StoreError> {
        let working = { self.state.lock().await.clone() };
        Ok(Box::new(MemoryTx {
            guard: None,
            working: Some(working),
            read_only: true,
        }))
    }
}

struct MemoryTx {
    guard: Option<OwnedMutexGuard<State>>,
    working: Option<State>,
    read_only: bool,
}

impl MemoryTx {
    fn state(&self) -> &State {
        self.working.as_ref().expect("transaction already finished")
    }

    fn state_mut(&mut self) -> &mut State {
        self.working.as_mut().expect("transaction already finished")
    }
}

#[async_trait]
impl StoreTx for MemoryTx {
    async fn purge_expired_holds(&mut self, now: Timestamp) -> Result<(), StoreError> {
        let expired: Vec<(HoldId, Timestamp)> = self
            .state()
            .holds
            .iter()
            .filter(|(_, hold)| hold.status == HoldStatus::Active && hold.expires_at <= now)
            .map(|(id, hold)| (*id, hold.expires_at))
            .collect();
        if expired.is_empty() {
            return Ok(());
        }
        let state = self.state_mut();
        for (id, expires_at) in &expired {
            if let Some(hold) = state.holds.get_mut(id) {
                hold.status = HoldStatus::Expired;
                hold.ended_at = Some(*expires_at);
            }
        }
        for row in &mut state.allocations {
            if row.active
                && let AllocationOwner::Hold(hold_id) = row.owner
                && expired.iter().any(|(expired_id, _)| *expired_id == hold_id)
            {
                row.active = false;
            }
        }
        Ok(())
    }

    async fn insert_resource(&mut self, resource: &Resource) -> Result<(), StoreError> {
        self.state_mut()
            .resources
            .insert(resource.id, resource.clone());
        Ok(())
    }

    async fn update_resource(&mut self, resource: &Resource) -> Result<(), StoreError> {
        let state = self.state_mut();
        let Some(existing) = state.resources.get(&resource.id) else {
            return Err(StoreError::Backend(format!(
                "resource {} does not exist",
                resource.id
            )));
        };
        if existing.tenant_id != resource.tenant_id {
            return Err(StoreError::Backend("resource tenant mismatch".into()));
        }
        state.resources.insert(resource.id, resource.clone());
        Ok(())
    }

    async fn lock_resource(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Resource>, StoreError> {
        self.get_resource(tenant, id).await
    }

    async fn get_resource(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Resource>, StoreError> {
        Ok(self
            .state()
            .resources
            .get(&id)
            .filter(|resource| resource.tenant_id == tenant)
            .cloned())
    }

    async fn list_resources(
        &mut self,
        filter: &ResourceFilter,
    ) -> Result<Vec<Resource>, StoreError> {
        let mut items: Vec<Resource> = self
            .state()
            .resources
            .values()
            .filter(|resource| {
                resource.tenant_id == filter.tenant_id
                    && filter
                        .kind
                        .as_ref()
                        .is_none_or(|kind| &resource.kind == kind)
                    && filter.active.is_none_or(|active| resource.active == active)
            })
            .cloned()
            .collect();
        items.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(items)
    }

    async fn put_schedule(
        &mut self,
        tenant: TenantId,
        schedule: &Schedule,
    ) -> Result<(), StoreError> {
        let state = self.state_mut();
        let Some(resource) = state.resources.get(&schedule.resource_id) else {
            return Err(StoreError::Backend(format!(
                "resource {} does not exist",
                schedule.resource_id
            )));
        };
        if resource.tenant_id != tenant {
            return Err(StoreError::Backend("resource tenant mismatch".into()));
        }
        state
            .schedules
            .insert(schedule.resource_id, schedule.clone());
        Ok(())
    }

    async fn get_schedule(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Schedule>, StoreError> {
        let state = self.state();
        let Some(resource) = state.resources.get(&id) else {
            return Ok(None);
        };
        if resource.tenant_id != tenant {
            return Ok(None);
        }
        Ok(state.schedules.get(&id).cloned())
    }

    async fn active_allocations(
        &mut self,
        tenant: TenantId,
        resources: &[ResourceId],
        range: TimeRange,
        now: Timestamp,
    ) -> Result<Vec<AllocationRow>, StoreError> {
        let state = self.state();
        let mut rows = Vec::new();
        for row in &state.allocations {
            if !row.active
                || row.tenant_id != tenant
                || !resources.contains(&row.allocation.resource_id)
            {
                continue;
            }
            let blocked = row.allocation.blocked();
            if !blocked.overlaps(&range) {
                continue;
            }
            let counts = match row.owner {
                AllocationOwner::Booking(booking_id) => {
                    state.bookings.get(&booking_id).is_some_and(|booking| {
                        booking.tenant_id == tenant && booking.status != BookingStatus::Cancelled
                    })
                }
                AllocationOwner::Hold(hold_id) => state
                    .holds
                    .get(&hold_id)
                    .is_some_and(|hold| hold.tenant_id == tenant && hold.is_effective_active(now)),
            };
            if counts {
                rows.push(AllocationRow {
                    resource_id: row.allocation.resource_id,
                    blocked,
                    units: row.allocation.units,
                });
            }
        }
        Ok(rows)
    }

    async fn insert_allocations(
        &mut self,
        tenant: TenantId,
        owner: AllocationOwner,
        allocations: &[Allocation],
    ) -> Result<(), StoreError> {
        let state = self.state_mut();
        for allocation in allocations {
            state.allocations.push(StoredAllocation {
                tenant_id: tenant,
                owner,
                allocation: *allocation,
                active: true,
            });
        }
        Ok(())
    }

    async fn insert_hold(&mut self, hold: &Hold) -> Result<(), StoreError> {
        self.state_mut().holds.insert(hold.id, hold.clone());
        Ok(())
    }

    async fn get_hold(&mut self, tenant: TenantId, id: HoldId) -> Result<Option<Hold>, StoreError> {
        Ok(self
            .state()
            .holds
            .get(&id)
            .filter(|hold| hold.tenant_id == tenant)
            .cloned())
    }

    async fn transition_hold(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        to: HoldStatus,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let state = self.state_mut();
        {
            let Some(hold) = state.holds.get_mut(&id) else {
                return Err(StoreError::Backend(format!("hold {id} does not exist")));
            };
            if hold.tenant_id != tenant {
                return Err(StoreError::Backend("hold tenant mismatch".into()));
            }
            hold.status = to;
            if matches!(
                to,
                HoldStatus::Released | HoldStatus::Expired | HoldStatus::Confirmed
            ) {
                hold.ended_at = Some(at);
            }
        }
        if matches!(to, HoldStatus::Released | HoldStatus::Expired) {
            for row in &mut state.allocations {
                if row.active && row.owner == AllocationOwner::Hold(id) {
                    row.active = false;
                }
            }
        }
        Ok(())
    }

    async fn confirm_hold(
        &mut self,
        tenant: TenantId,
        hold_id: HoldId,
        booking: &Booking,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let state = self.state_mut();
        state.bookings.insert(booking.id, booking.clone());
        {
            let Some(hold) = state.holds.get_mut(&hold_id) else {
                return Err(StoreError::Backend(format!(
                    "hold {hold_id} does not exist"
                )));
            };
            if hold.tenant_id != tenant {
                return Err(StoreError::Backend("hold tenant mismatch".into()));
            }
            hold.status = HoldStatus::Confirmed;
            hold.ended_at = Some(at);
            hold.confirmed_booking_id = Some(booking.id);
        }
        for row in &mut state.allocations {
            if row.active && row.owner == AllocationOwner::Hold(hold_id) {
                row.owner = AllocationOwner::Booking(booking.id);
            }
        }
        Ok(())
    }

    async fn insert_booking(&mut self, booking: &Booking) -> Result<(), StoreError> {
        self.state_mut()
            .bookings
            .insert(booking.id, booking.clone());
        Ok(())
    }

    async fn get_booking(
        &mut self,
        tenant: TenantId,
        id: BookingId,
    ) -> Result<Option<Booking>, StoreError> {
        Ok(self
            .state()
            .bookings
            .get(&id)
            .filter(|booking| booking.tenant_id == tenant)
            .cloned())
    }

    async fn list_bookings(
        &mut self,
        filter: &BookingFilter,
        page: PageRequest,
    ) -> Result<Vec<Booking>, StoreError> {
        let state = self.state();
        let mut items: Vec<Booking> = state
            .bookings
            .values()
            .filter(|booking| {
                if booking.tenant_id != filter.tenant_id {
                    return false;
                }
                if !filter.statuses.is_empty() && !filter.statuses.contains(&booking.status) {
                    return false;
                }
                if let Some(resource_id) = filter.resource_id
                    && !booking
                        .allocations
                        .iter()
                        .any(|allocation| allocation.resource_id == resource_id)
                {
                    return false;
                }
                if let Some(range) = &filter.overlapping
                    && !booking
                        .allocations
                        .iter()
                        .any(|allocation| allocation.during().overlaps(range))
                {
                    return false;
                }
                if let Some(cursor) = page.after {
                    if booking.created_at > cursor.created_at {
                        return false;
                    }
                    if booking.created_at == cursor.created_at && booking.id >= cursor.id {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
        items.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        items.truncate(page.limit);
        Ok(items)
    }

    async fn set_booking_status(
        &mut self,
        tenant: TenantId,
        id: BookingId,
        status: BookingStatus,
        at: Timestamp,
        reason: Option<&str>,
        release_allocations: bool,
    ) -> Result<(), StoreError> {
        let state = self.state_mut();
        {
            let Some(booking) = state.bookings.get_mut(&id) else {
                return Err(StoreError::Backend(format!("booking {id} does not exist")));
            };
            if booking.tenant_id != tenant {
                return Err(StoreError::Backend("booking tenant mismatch".into()));
            }
            booking.status = status;
            booking.updated_at = at;
            match status {
                BookingStatus::Cancelled => {
                    booking.cancelled_at = Some(at);
                    booking.cancel_reason = reason.map(str::to_owned);
                }
                BookingStatus::Completed => booking.completed_at = Some(at),
                BookingStatus::NoShow => booking.no_show_at = Some(at),
                BookingStatus::Confirmed => {}
                other => {
                    return Err(StoreError::Backend(format!(
                        "unsupported booking status: {other:?}"
                    )));
                }
            }
        }
        if release_allocations {
            for row in &mut state.allocations {
                if row.active && row.owner == AllocationOwner::Booking(id) {
                    row.active = false;
                }
            }
        }
        Ok(())
    }

    async fn deactivate_booking_allocations(
        &mut self,
        tenant: TenantId,
        booking_id: BookingId,
    ) -> Result<(), StoreError> {
        let state = self.state_mut();
        for row in &mut state.allocations {
            if row.active
                && row.tenant_id == tenant
                && row.owner == AllocationOwner::Booking(booking_id)
            {
                row.active = false;
            }
        }
        Ok(())
    }

    async fn update_booking_reschedule(
        &mut self,
        tenant: TenantId,
        booking: &Booking,
    ) -> Result<(), StoreError> {
        let state = self.state_mut();
        let Some(existing) = state.bookings.get(&booking.id) else {
            return Err(StoreError::Backend(format!(
                "booking {} does not exist",
                booking.id
            )));
        };
        if existing.tenant_id != tenant {
            return Err(StoreError::Backend("booking tenant mismatch".into()));
        }
        state.bookings.insert(booking.id, booking.clone());
        Ok(())
    }

    async fn append_events(&mut self, events: &[NewEvent]) -> Result<(), StoreError> {
        let state = self.state_mut();
        for event in events {
            let seq = EventSeq::new(state.next_seq);
            state.next_seq += 1;
            state.events.push(OutboxEvent {
                seq,
                id: event.id,
                tenant_id: event.tenant_id,
                kind: event.kind,
                booking_id: event.booking_id,
                hold_id: event.hold_id,
                occurred_at: event.occurred_at,
                payload: event.payload.clone(),
            });
        }
        Ok(())
    }

    async fn list_events(
        &mut self,
        tenant: TenantId,
        after: Option<EventSeq>,
        limit: u32,
    ) -> Result<Vec<OutboxEvent>, StoreError> {
        Ok(self
            .state()
            .events
            .iter()
            .filter(|event| {
                event.tenant_id == tenant && after.is_none_or(|after_seq| event.seq > after_seq)
            })
            .take(limit as usize)
            .cloned()
            .collect())
    }

    async fn commit(mut self: Box<Self>) -> Result<(), StoreError> {
        if self.read_only {
            self.working.take();
            return Ok(());
        }
        let working = self
            .working
            .take()
            .ok_or_else(|| StoreError::Backend("transaction already finished".into()))?;
        let Some(mut guard) = self.guard.take() else {
            return Err(StoreError::Backend(
                "write transaction without a lock".into(),
            ));
        };
        *guard = working;
        Ok(())
    }

    async fn rollback(mut self: Box<Self>) -> Result<(), StoreError> {
        self.working.take();
        self.guard.take();
        Ok(())
    }
}
