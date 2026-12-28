//! Application service: the single place where booking invariants are enforced.

use crate::availability::{
    AvailabilityQuery, AvailabilityResult, Slot, SlotQuery, UnavailableReason, advance_allowed,
    blocked_interval, check_duration, peak_usage, query_duration_ms, slots_for_resource,
};
use crate::booking::{
    Allocation, AllocationRequest, Booking, BookingStatus, EventKind, Hold, HoldStatus, NewEvent,
    OutboxEvent,
};
use crate::error::{Error, StoreError, ValidationError};
use crate::ids::{BookingId, EventSeq, HoldId, IdGenerator, ResourceId, TenantId, UuidV7Generator};
use crate::pricing::{QuoteProvider, QuoteRequest, QuoteSnapshot};
use crate::resource::{
    Resource, ResourceFilter, ResourceKind, ResourcePolicy, policy_duration_ms, validate_metadata,
    validate_name,
};
use crate::schedule::{Schedule, ScheduleException, WeeklyWindow, resolve_schedule_windows};
use crate::store::{
    AllocationOwner, AllocationRow, BookingCursor, BookingFilter, PageRequest, Store, StoreTx,
};
use crate::time::{TimeRange, add_ms, duration_to_ms, sub_ms};
use jiff::Timestamp;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

pub const MAX_SLOT_QUERY_RESOURCES: usize = 32;
pub const MAX_WRITE_ATTEMPTS: usize = 3;
pub const MAX_CANCEL_REASON_CHARS: usize = 500;
pub const MAX_EVENT_PAGE: u32 = 1000;

/// Service tuning knobs with conservative defaults.
///
/// The range limits bound the work a single request can trigger (schedule resolution walks the
/// calendar day by day), protecting the service from unbounded CPU use.
#[derive(Debug, Clone)]
pub struct ServiceConfig {
    pub default_hold_ttl: Duration,
    pub max_hold_ttl: Duration,
    pub max_allocations: usize,
    pub max_slot_limit: usize,
    pub max_availability_batch: usize,
    pub default_page_size: u32,
    pub max_page_size: u32,
    /// Maximum span between `from` and `to` in `find_slots`, and maximum duration of each
    /// interval in `check_availability`. Default: 31 days.
    pub max_query_range: Duration,
    /// Maximum duration of a single allocation in holds, direct bookings and reschedules.
    /// Default: 366 days.
    pub max_allocation_duration: Duration,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            default_hold_ttl: Duration::from_secs(15 * 60),
            max_hold_ttl: Duration::from_secs(60 * 60),
            max_allocations: 32,
            max_slot_limit: 1000,
            max_availability_batch: 500,
            default_page_size: 50,
            max_page_size: 200,
            max_query_range: Duration::from_secs(31 * 24 * 60 * 60),
            max_allocation_duration: Duration::from_secs(366 * 24 * 60 * 60),
        }
    }
}

/// Source of "now". Inject a manual clock in tests.
pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
}

/// Wall-clock implementation of [`Clock`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

// ---------------------------------------------------------------------------------------------
// Commands and queries
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CreateResource {
    pub tenant_id: TenantId,
    pub kind: ResourceKind,
    pub name: String,
    pub policy: ResourcePolicy,
    pub metadata: Value,
}

#[derive(Debug, Clone)]
pub struct UpdateResource {
    pub tenant_id: TenantId,
    pub resource_id: ResourceId,
    pub name: Option<String>,
    pub policy: Option<ResourcePolicy>,
    pub active: Option<bool>,
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct SetSchedule {
    pub tenant_id: TenantId,
    pub schedule: Schedule,
}

#[derive(Debug, Clone)]
pub struct CreateHold {
    pub tenant_id: TenantId,
    pub allocations: Vec<AllocationRequest>,
    pub ttl: Option<Duration>,
    pub allow_outside_schedule: bool,
    pub metadata: Value,
}

#[derive(Debug, Clone)]
pub struct ConfirmHold {
    pub tenant_id: TenantId,
    pub hold_id: HoldId,
    pub metadata: Value,
}

#[derive(Debug, Clone)]
pub struct CreateBooking {
    pub tenant_id: TenantId,
    pub allocations: Vec<AllocationRequest>,
    pub allow_outside_schedule: bool,
    pub metadata: Value,
}

#[derive(Debug, Clone)]
pub struct CancelBooking {
    pub tenant_id: TenantId,
    pub booking_id: BookingId,
    pub reason: Option<String>,
}

/// Replace the allocations of a confirmed booking atomically (same booking id, new time/resources).
#[derive(Debug, Clone)]
pub struct RescheduleBooking {
    pub tenant_id: TenantId,
    pub booking_id: BookingId,
    pub allocations: Vec<AllocationRequest>,
    pub allow_outside_schedule: bool,
}

/// One page of results plus the cursor for the next page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// BookingService
// ---------------------------------------------------------------------------------------------

/// Tenant-aware booking service. All invariants are enforced here, independently of the store.
pub struct BookingService<S> {
    store: S,
    clock: Arc<dyn Clock>,
    config: ServiceConfig,
    ids: Arc<dyn IdGenerator>,
    quote_provider: Option<Arc<dyn QuoteProvider>>,
}

impl<S: Store> BookingService<S> {
    pub fn new(store: S, clock: Arc<dyn Clock>, config: ServiceConfig) -> Self {
        Self {
            store,
            clock,
            config,
            ids: Arc::new(UuidV7Generator),
            quote_provider: None,
        }
    }

    /// Replaces the identifier generator (default: time-ordered UUIDv7). Useful for deterministic
    /// tests and integrations that own their identifier scheme.
    pub fn with_id_generator(mut self, ids: Arc<dyn IdGenerator>) -> Self {
        self.ids = ids;
        self
    }

    /// Enables pricing snapshots: the provider is called before persisting a hold, a direct
    /// booking or a reschedule, and its opaque snapshot is stored and emitted with the entity.
    pub fn with_quote_provider(mut self, provider: Arc<dyn QuoteProvider>) -> Self {
        self.quote_provider = Some(provider);
        self
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    pub fn config(&self) -> &ServiceConfig {
        &self.config
    }

    /// Current instant according to the injected clock.
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    async fn compute_quote(
        &self,
        tenant_id: TenantId,
        booking_id: Option<BookingId>,
        allocations: &[AllocationRequest],
        metadata: &Value,
    ) -> Result<Option<QuoteSnapshot>, Error> {
        let Some(provider) = &self.quote_provider else {
            return Ok(None);
        };
        let request = QuoteRequest {
            tenant_id,
            booking_id,
            allocations: allocations.to_vec(),
            metadata: metadata.clone(),
        };
        provider.quote(request).await.map(Some)
    }

    fn event(
        &self,
        tenant_id: TenantId,
        kind: EventKind,
        booking_id: Option<BookingId>,
        hold_id: Option<HoldId>,
        occurred_at: Timestamp,
        payload: Value,
    ) -> NewEvent {
        NewEvent {
            id: self.ids.event_id(),
            tenant_id,
            kind,
            booking_id,
            hold_id,
            occurred_at,
            payload,
        }
    }

    // ----- resources -----------------------------------------------------------------

    pub async fn create_resource(&self, cmd: CreateResource) -> Result<Resource, Error> {
        validate_name(&cmd.name)?;
        cmd.policy.validate()?;
        validate_metadata(&cmd.metadata)?;
        let now = self.clock.now();
        let resource = Resource {
            id: self.ids.resource_id(),
            tenant_id: cmd.tenant_id,
            kind: cmd.kind,
            name: cmd.name,
            policy: cmd.policy,
            active: true,
            metadata: cmd.metadata,
            created_at: now,
            updated_at: now,
        };
        let mut tx = self.store.begin().await?;
        tx.insert_resource(&resource).await?;
        tx.commit().await?;
        Ok(resource)
    }

    pub async fn update_resource(&self, cmd: UpdateResource) -> Result<Resource, Error> {
        if let Some(name) = &cmd.name {
            validate_name(name)?;
        }
        if let Some(policy) = &cmd.policy {
            policy.validate()?;
        }
        if let Some(metadata) = &cmd.metadata {
            validate_metadata(metadata)?;
        }
        let now = self.clock.now();
        let mut tx = self.store.begin().await?;
        let Some(mut resource) = tx.lock_resource(cmd.tenant_id, cmd.resource_id).await? else {
            return Err(Error::NotFound);
        };
        let mut changed = false;
        if let Some(name) = cmd.name
            && resource.name != name
        {
            resource.name = name;
            changed = true;
        }
        if let Some(policy) = cmd.policy
            && resource.policy != policy
        {
            resource.policy = policy;
            changed = true;
        }
        if let Some(active) = cmd.active
            && resource.active != active
        {
            resource.active = active;
            changed = true;
        }
        if let Some(metadata) = cmd.metadata
            && resource.metadata != metadata
        {
            resource.metadata = metadata;
            changed = true;
        }
        if changed {
            resource.updated_at = now;
            tx.update_resource(&resource).await?;
        }
        tx.commit().await?;
        Ok(resource)
    }

    pub async fn get_resource(&self, tenant: TenantId, id: ResourceId) -> Result<Resource, Error> {
        let mut tx = self.store.snapshot().await?;
        tx.get_resource(tenant, id).await?.ok_or(Error::NotFound)
    }

    pub async fn list_resources(&self, filter: ResourceFilter) -> Result<Vec<Resource>, Error> {
        let mut tx = self.store.snapshot().await?;
        Ok(tx.list_resources(&filter).await?)
    }

    pub async fn set_schedule(&self, cmd: SetSchedule) -> Result<Schedule, Error> {
        let schedule = cmd.schedule;
        schedule.validate()?;
        let mut tx = self.store.begin().await?;
        if tx
            .lock_resource(cmd.tenant_id, schedule.resource_id)
            .await?
            .is_none()
        {
            return Err(Error::NotFound);
        }
        tx.put_schedule(cmd.tenant_id, &schedule).await?;
        tx.commit().await?;
        Ok(schedule)
    }

    pub async fn get_schedule(
        &self,
        tenant: TenantId,
        resource_id: ResourceId,
    ) -> Result<Option<Schedule>, Error> {
        let mut tx = self.store.snapshot().await?;
        Ok(tx.get_schedule(tenant, resource_id).await?)
    }

    // ----- availability --------------------------------------------------------------

    pub async fn find_slots(&self, query: SlotQuery) -> Result<Vec<Slot>, Error> {
        if query.resource_ids.is_empty() {
            return Err(ValidationError::new(
                "resource_ids",
                "at least one resource id is required",
            )
            .into());
        }
        if query.resource_ids.len() > MAX_SLOT_QUERY_RESOURCES {
            return Err(ValidationError::new(
                "resource_ids",
                format!("at most {MAX_SLOT_QUERY_RESOURCES} resource ids are allowed"),
            )
            .into());
        }
        let mut seen = HashSet::new();
        for id in &query.resource_ids {
            if !seen.insert(*id) {
                return Err(ValidationError::new("resource_ids", "duplicate resource id").into());
            }
        }
        if query.from >= query.to {
            return Err(ValidationError::new("from", "must be before to").into());
        }
        let max_range_ms = duration_to_ms(self.config.max_query_range, "config.max_query_range")?;
        let range_ms = query
            .to
            .as_millisecond()
            .saturating_sub(query.from.as_millisecond());
        if range_ms > max_range_ms {
            return Err(ValidationError::new(
                "to",
                format!("query range must not exceed {max_range_ms} ms"),
            )
            .into());
        }
        let duration_ms = query_duration_ms(&query.duration, "duration_ms")?;
        let step_ms = query_duration_ms(&query.step, "step_ms")?;
        let default_limit = 200usize.min(self.config.max_slot_limit);
        let limit = query.limit.unwrap_or(default_limit);
        if limit == 0 || limit > self.config.max_slot_limit {
            return Err(ValidationError::new(
                "limit",
                format!("must be between 1 and {}", self.config.max_slot_limit),
            )
            .into());
        }

        let now = self.clock.now();
        let tenant = query.tenant_id;
        let mut tx = self.store.snapshot().await?;
        let mut slots = Vec::new();

        for resource_id in &query.resource_ids {
            let Some(resource) = tx.get_resource(tenant, *resource_id).await? else {
                return Err(Error::NotFound);
            };
            if !resource.active {
                continue;
            }
            if query.units.get() > resource.policy.capacity.get() {
                return Err(
                    ValidationError::new("units", "must not exceed the resource capacity").into(),
                );
            }
            check_duration(&resource, duration_ms)?;
            let Some(schedule) = tx.get_schedule(tenant, *resource_id).await? else {
                continue;
            };
            let buffer_before_ms =
                policy_duration_ms(resource.policy.buffer_before, "policy.buffer_before_ms")?;
            let buffer_after_ms =
                policy_duration_ms(resource.policy.buffer_after, "policy.buffer_after_ms")?;
            let rows_start = sub_ms(query.from, buffer_before_ms).ok_or_else(|| {
                Error::from(ValidationError::new(
                    "from",
                    "timestamp is outside the supported range",
                ))
            })?;
            let rows_end = add_ms(query.to, buffer_after_ms).ok_or_else(|| {
                Error::from(ValidationError::new(
                    "to",
                    "timestamp is outside the supported range",
                ))
            })?;
            let rows_range = TimeRange::new(rows_start, rows_end)?;
            let rows = tx
                .active_allocations(tenant, &[*resource_id], rows_range, now)
                .await?;
            let resource_slots = slots_for_resource(
                &resource,
                &schedule,
                &rows,
                query.from,
                query.to,
                duration_ms,
                step_ms,
                query.units.get(),
                limit,
                now,
            )?;
            slots.extend(resource_slots);
        }

        slots.sort_by(|a, b| {
            a.start
                .cmp(&b.start)
                .then_with(|| a.resource_id.cmp(&b.resource_id))
        });
        slots.truncate(limit);
        Ok(slots)
    }

    pub async fn check_availability(
        &self,
        tenant: TenantId,
        items: Vec<AvailabilityQuery>,
    ) -> Result<Vec<AvailabilityResult>, Error> {
        if items.len() > self.config.max_availability_batch {
            return Err(ValidationError::new(
                "items",
                format!(
                    "at most {} queries are allowed per call",
                    self.config.max_availability_batch
                ),
            )
            .into());
        }
        let max_range_ms = duration_to_ms(self.config.max_query_range, "config.max_query_range")?;
        let now = self.clock.now();
        let mut tx = self.store.snapshot().await?;
        let mut resources: HashMap<ResourceId, Option<Resource>> = HashMap::new();
        let mut schedules: HashMap<ResourceId, Option<Schedule>> = HashMap::new();
        let mut results = Vec::with_capacity(items.len());

        for (index, item) in items.iter().enumerate() {
            if item.during.start >= item.during.end {
                return Err(ValidationError::new(
                    format!("items[{index}].during"),
                    "start must be before end",
                )
                .into());
            }
            if item.during.duration_ms() > max_range_ms {
                return Err(ValidationError::new(
                    format!("items[{index}].during"),
                    format!("duration must not exceed {max_range_ms} ms"),
                )
                .into());
            }
            if let std::collections::hash_map::Entry::Vacant(e) = resources.entry(item.resource_id)
            {
                let resource = tx.get_resource(tenant, item.resource_id).await?;
                e.insert(resource);
            }
            let Some(resource) = resources.get(&item.resource_id).and_then(|r| r.as_ref()) else {
                return Err(Error::NotFound);
            };
            let result =
                evaluate_availability(tx.as_mut(), tenant, resource, &mut schedules, *item, now)
                    .await?;
            results.push(result);
        }
        Ok(results)
    }

    // ----- holds ---------------------------------------------------------------------

    pub async fn create_hold(&self, cmd: CreateHold) -> Result<Hold, Error> {
        validate_requests_shape(&cmd.allocations, self.config.max_allocations)?;
        validate_metadata(&cmd.metadata)?;
        let now = self.clock.now();
        let expires_at = hold_expiry(cmd.ttl, now, &self.config)?;
        let quote = self
            .compute_quote(cmd.tenant_id, None, &cmd.allocations, &cmd.metadata)
            .await?;
        let mut last_conflict: Option<String> = None;
        for _ in 0..MAX_WRITE_ATTEMPTS {
            match self
                .try_create_hold(&cmd, now, expires_at, quote.clone())
                .await
            {
                Ok(hold) => return Ok(hold),
                Err(Error::Store(StoreError::Conflict(message))) => {
                    last_conflict = Some(message);
                }
                Err(error) => return Err(error),
            }
        }
        Err(conflict_error(last_conflict))
    }

    async fn try_create_hold(
        &self,
        cmd: &CreateHold,
        now: Timestamp,
        expires_at: Timestamp,
        quote: Option<QuoteSnapshot>,
    ) -> Result<Hold, Error> {
        let tenant = cmd.tenant_id;
        let mut tx = self.store.begin().await?;
        tx.purge_expired_holds(now).await?;
        let resources = lock_resources(tx.as_mut(), tenant, &cmd.allocations).await?;
        let allocations = build_allocations(
            tx.as_mut(),
            tenant,
            &cmd.allocations,
            &resources,
            cmd.allow_outside_schedule,
            now,
            self.config.max_allocation_duration,
        )
        .await?;
        ensure_capacity(tx.as_mut(), tenant, &resources, &allocations, now).await?;

        let hold = Hold {
            id: self.ids.hold_id(),
            tenant_id: tenant,
            status: HoldStatus::Active,
            allocations,
            expires_at,
            created_at: now,
            ended_at: None,
            confirmed_booking_id: None,
            metadata: cmd.metadata.clone(),
            quote,
        };
        tx.insert_hold(&hold).await?;
        tx.insert_allocations(tenant, AllocationOwner::Hold(hold.id), &hold.allocations)
            .await?;
        tx.append_events(&[self.event(
            tenant,
            EventKind::HoldCreated,
            None,
            Some(hold.id),
            now,
            json!({ "hold": &hold }),
        )])
        .await?;
        tx.commit().await?;
        Ok(hold)
    }

    pub async fn get_hold(&self, tenant: TenantId, id: HoldId) -> Result<Hold, Error> {
        let now = self.clock.now();
        let mut tx = self.store.snapshot().await?;
        let Some(mut hold) = tx.get_hold(tenant, id).await? else {
            return Err(Error::NotFound);
        };
        if hold.status == HoldStatus::Active && hold.expires_at <= now {
            hold.status = HoldStatus::Expired;
            hold.ended_at = Some(hold.expires_at);
        }
        Ok(hold)
    }

    pub async fn release_hold(&self, tenant: TenantId, id: HoldId) -> Result<Hold, Error> {
        let now = self.clock.now();
        let mut tx = self.store.begin().await?;
        tx.purge_expired_holds(now).await?;
        let Some(hold) = tx.get_hold(tenant, id).await? else {
            return Err(Error::NotFound);
        };
        match hold.status {
            HoldStatus::Released | HoldStatus::Expired => {
                tx.commit().await?;
                return Ok(hold);
            }
            HoldStatus::Confirmed => return Err(Error::HoldNotActive),
            HoldStatus::Active => {}
        }
        tx.transition_hold(tenant, id, HoldStatus::Released, now)
            .await?;
        let mut updated = hold;
        updated.status = HoldStatus::Released;
        updated.ended_at = Some(now);
        tx.append_events(&[self.event(
            tenant,
            EventKind::HoldReleased,
            None,
            Some(id),
            now,
            json!({ "hold": &updated }),
        )])
        .await?;
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn confirm_hold(&self, cmd: ConfirmHold) -> Result<Booking, Error> {
        validate_metadata(&cmd.metadata)?;
        let now = self.clock.now();
        let mut last_conflict: Option<String> = None;
        for _ in 0..MAX_WRITE_ATTEMPTS {
            match self.try_confirm_hold(&cmd, now).await {
                Ok(booking) => return Ok(booking),
                Err(Error::Store(StoreError::Conflict(message))) => {
                    last_conflict = Some(message);
                }
                Err(error) => return Err(error),
            }
        }
        Err(conflict_error(last_conflict))
    }

    async fn try_confirm_hold(&self, cmd: &ConfirmHold, now: Timestamp) -> Result<Booking, Error> {
        let tenant = cmd.tenant_id;
        let mut tx = self.store.begin().await?;
        tx.purge_expired_holds(now).await?;
        let Some(hold) = tx.get_hold(tenant, cmd.hold_id).await? else {
            return Err(Error::NotFound);
        };
        match hold.status {
            HoldStatus::Active => {}
            HoldStatus::Expired => return Err(Error::HoldExpired),
            HoldStatus::Released | HoldStatus::Confirmed => return Err(Error::HoldNotActive),
        }
        if hold.expires_at <= now {
            return Err(Error::HoldExpired);
        }
        let mut resource_ids: Vec<ResourceId> = hold
            .allocations
            .iter()
            .map(|allocation| allocation.resource_id)
            .collect();
        resource_ids.sort();
        resource_ids.dedup();
        for id in resource_ids {
            if tx.lock_resource(tenant, id).await?.is_none() {
                return Err(Error::NotFound);
            }
        }

        let booking = Booking {
            id: self.ids.booking_id(),
            tenant_id: tenant,
            status: BookingStatus::Confirmed,
            allocations: hold.allocations.clone(),
            created_at: now,
            updated_at: now,
            cancelled_at: None,
            completed_at: None,
            no_show_at: None,
            cancel_reason: None,
            metadata: cmd.metadata.clone(),
            quote: hold.quote.clone(),
        };
        tx.confirm_hold(tenant, hold.id, &booking, now).await?;

        let mut updated_hold = hold.clone();
        updated_hold.status = HoldStatus::Confirmed;
        updated_hold.ended_at = Some(now);
        updated_hold.confirmed_booking_id = Some(booking.id);
        tx.append_events(&[
            self.event(
                tenant,
                EventKind::HoldConfirmed,
                Some(booking.id),
                Some(hold.id),
                now,
                json!({ "hold": &updated_hold }),
            ),
            self.event(
                tenant,
                EventKind::BookingCreated,
                Some(booking.id),
                Some(hold.id),
                now,
                json!({ "source": "hold", "booking": &booking }),
            ),
        ])
        .await?;
        tx.commit().await?;
        Ok(booking)
    }

    // ----- bookings ------------------------------------------------------------------

    pub async fn create_booking(&self, cmd: CreateBooking) -> Result<Booking, Error> {
        validate_requests_shape(&cmd.allocations, self.config.max_allocations)?;
        validate_metadata(&cmd.metadata)?;
        let now = self.clock.now();
        let quote = self
            .compute_quote(cmd.tenant_id, None, &cmd.allocations, &cmd.metadata)
            .await?;
        let mut last_conflict: Option<String> = None;
        for _ in 0..MAX_WRITE_ATTEMPTS {
            match self.try_create_booking(&cmd, now, quote.clone()).await {
                Ok(booking) => return Ok(booking),
                Err(Error::Store(StoreError::Conflict(message))) => {
                    last_conflict = Some(message);
                }
                Err(error) => return Err(error),
            }
        }
        Err(conflict_error(last_conflict))
    }

    async fn try_create_booking(
        &self,
        cmd: &CreateBooking,
        now: Timestamp,
        quote: Option<QuoteSnapshot>,
    ) -> Result<Booking, Error> {
        let tenant = cmd.tenant_id;
        let mut tx = self.store.begin().await?;
        tx.purge_expired_holds(now).await?;
        let resources = lock_resources(tx.as_mut(), tenant, &cmd.allocations).await?;
        let allocations = build_allocations(
            tx.as_mut(),
            tenant,
            &cmd.allocations,
            &resources,
            cmd.allow_outside_schedule,
            now,
            self.config.max_allocation_duration,
        )
        .await?;
        ensure_capacity(tx.as_mut(), tenant, &resources, &allocations, now).await?;

        let booking = Booking {
            id: self.ids.booking_id(),
            tenant_id: tenant,
            status: BookingStatus::Confirmed,
            allocations,
            created_at: now,
            updated_at: now,
            cancelled_at: None,
            completed_at: None,
            no_show_at: None,
            cancel_reason: None,
            metadata: cmd.metadata.clone(),
            quote,
        };
        tx.insert_booking(&booking).await?;
        tx.insert_allocations(
            tenant,
            AllocationOwner::Booking(booking.id),
            &booking.allocations,
        )
        .await?;
        tx.append_events(&[self.event(
            tenant,
            EventKind::BookingCreated,
            Some(booking.id),
            None,
            now,
            json!({ "source": "direct", "booking": &booking }),
        )])
        .await?;
        tx.commit().await?;
        Ok(booking)
    }

    pub async fn get_booking(&self, tenant: TenantId, id: BookingId) -> Result<Booking, Error> {
        let mut tx = self.store.snapshot().await?;
        tx.get_booking(tenant, id).await?.ok_or(Error::NotFound)
    }

    pub async fn list_bookings(&self, filter: BookingFilter) -> Result<Page<Booking>, Error> {
        let limit = filter.limit.unwrap_or(self.config.default_page_size);
        if limit == 0 || limit > self.config.max_page_size {
            return Err(ValidationError::new(
                "limit",
                format!("must be between 1 and {}", self.config.max_page_size),
            )
            .into());
        }
        let after = filter.cursor.as_deref().map(decode_cursor).transpose()?;
        let mut tx = self.store.snapshot().await?;
        let mut items = tx
            .list_bookings(
                &filter,
                PageRequest {
                    limit: limit as usize + 1,
                    after,
                },
            )
            .await?;
        let next_cursor = if items.len() > limit as usize {
            items.truncate(limit as usize);
            items.last().map(encode_cursor)
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    pub async fn cancel_booking(&self, cmd: CancelBooking) -> Result<Booking, Error> {
        if let Some(reason) = &cmd.reason
            && reason.chars().count() > MAX_CANCEL_REASON_CHARS
        {
            return Err(ValidationError::new(
                "reason",
                format!("must be at most {MAX_CANCEL_REASON_CHARS} characters"),
            )
            .into());
        }
        let now = self.clock.now();
        let tenant = cmd.tenant_id;
        let mut tx = self.store.begin().await?;
        let Some(booking) = tx.get_booking(tenant, cmd.booking_id).await? else {
            return Err(Error::NotFound);
        };
        match booking.status {
            BookingStatus::Cancelled => {
                tx.commit().await?;
                return Ok(booking);
            }
            BookingStatus::Completed | BookingStatus::NoShow => {
                return Err(Error::InvalidTransition {
                    from: booking.status,
                    to: BookingStatus::Cancelled,
                });
            }
            BookingStatus::Confirmed => {}
        }
        tx.set_booking_status(
            tenant,
            booking.id,
            BookingStatus::Cancelled,
            now,
            cmd.reason.as_deref(),
            true,
        )
        .await?;
        let mut updated = booking;
        updated.status = BookingStatus::Cancelled;
        updated.cancelled_at = Some(now);
        updated.updated_at = now;
        updated.cancel_reason = cmd.reason;
        tx.append_events(&[self.event(
            tenant,
            EventKind::BookingCancelled,
            Some(updated.id),
            None,
            now,
            json!({ "booking": &updated }),
        )])
        .await?;
        tx.commit().await?;
        Ok(updated)
    }

    /// Atomically replaces the allocations of a `confirmed` booking, keeping its id, metadata and
    /// history. The old allocations are released and the new ones validated, capacity-checked and
    /// inserted in a single transaction; on any failure nothing changes and no event is emitted.
    pub async fn reschedule_booking(&self, cmd: RescheduleBooking) -> Result<Booking, Error> {
        validate_requests_shape(&cmd.allocations, self.config.max_allocations)?;
        let quote = if self.quote_provider.is_some() {
            let booking = self.get_booking(cmd.tenant_id, cmd.booking_id).await?;
            if booking.status != BookingStatus::Confirmed {
                return Err(Error::InvalidTransition {
                    from: booking.status,
                    to: BookingStatus::Confirmed,
                });
            }
            self.compute_quote(
                cmd.tenant_id,
                Some(cmd.booking_id),
                &cmd.allocations,
                &booking.metadata,
            )
            .await?
        } else {
            None
        };
        let now = self.clock.now();
        let mut last_conflict: Option<String> = None;
        for _ in 0..MAX_WRITE_ATTEMPTS {
            match self.try_reschedule_booking(&cmd, now, quote.clone()).await {
                Ok(booking) => return Ok(booking),
                Err(Error::Store(StoreError::Conflict(message))) => {
                    last_conflict = Some(message);
                }
                Err(error) => return Err(error),
            }
        }
        Err(conflict_error(last_conflict))
    }

    async fn try_reschedule_booking(
        &self,
        cmd: &RescheduleBooking,
        now: Timestamp,
        quote: Option<QuoteSnapshot>,
    ) -> Result<Booking, Error> {
        let tenant = cmd.tenant_id;
        let mut tx = self.store.begin().await?;
        tx.purge_expired_holds(now).await?;
        let Some(booking) = tx.get_booking(tenant, cmd.booking_id).await? else {
            return Err(Error::NotFound);
        };
        if booking.status != BookingStatus::Confirmed {
            return Err(Error::InvalidTransition {
                from: booking.status,
                to: BookingStatus::Confirmed,
            });
        }
        let resources = lock_resources(tx.as_mut(), tenant, &cmd.allocations).await?;
        let allocations = build_allocations(
            tx.as_mut(),
            tenant,
            &cmd.allocations,
            &resources,
            cmd.allow_outside_schedule,
            now,
            self.config.max_allocation_duration,
        )
        .await?;

        // Release the old rows first so the capacity check does not count the booking against
        // itself. Everything happens inside this transaction: a failure rolls the release back.
        tx.deactivate_booking_allocations(tenant, booking.id)
            .await?;
        ensure_capacity(tx.as_mut(), tenant, &resources, &allocations, now).await?;
        tx.insert_allocations(tenant, AllocationOwner::Booking(booking.id), &allocations)
            .await?;

        let previous_allocations = booking.allocations.clone();
        let mut updated = booking;
        updated.allocations = allocations;
        updated.updated_at = now;
        updated.quote = quote.or_else(|| updated.quote.clone());
        tx.update_booking_reschedule(tenant, &updated).await?;
        tx.append_events(&[self.event(
            tenant,
            EventKind::BookingRescheduled,
            Some(updated.id),
            None,
            now,
            json!({
                "booking": &updated,
                "previous_allocations": &previous_allocations
            }),
        )])
        .await?;
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn complete_booking(
        &self,
        tenant: TenantId,
        id: BookingId,
    ) -> Result<Booking, Error> {
        self.finish_booking(tenant, id, BookingStatus::Completed)
            .await
    }

    pub async fn mark_no_show(&self, tenant: TenantId, id: BookingId) -> Result<Booking, Error> {
        self.finish_booking(tenant, id, BookingStatus::NoShow).await
    }

    async fn finish_booking(
        &self,
        tenant: TenantId,
        id: BookingId,
        target: BookingStatus,
    ) -> Result<Booking, Error> {
        let now = self.clock.now();
        let mut tx = self.store.begin().await?;
        let Some(booking) = tx.get_booking(tenant, id).await? else {
            return Err(Error::NotFound);
        };
        if booking.status != BookingStatus::Confirmed {
            return Err(Error::InvalidTransition {
                from: booking.status,
                to: target,
            });
        }
        tx.set_booking_status(tenant, id, target, now, None, false)
            .await?;
        let mut updated = booking;
        updated.status = target;
        updated.updated_at = now;
        let kind = match target {
            BookingStatus::Completed => {
                updated.completed_at = Some(now);
                EventKind::BookingCompleted
            }
            BookingStatus::NoShow => {
                updated.no_show_at = Some(now);
                EventKind::BookingNoShow
            }
            _ => unreachable!("finish_booking only targets completed or no_show"),
        };
        tx.append_events(&[self.event(
            tenant,
            kind,
            Some(updated.id),
            None,
            now,
            json!({ "booking": &updated }),
        )])
        .await?;
        tx.commit().await?;
        Ok(updated)
    }

    // ----- events --------------------------------------------------------------------

    pub async fn list_events(
        &self,
        tenant: TenantId,
        after: Option<EventSeq>,
        limit: u32,
    ) -> Result<Vec<OutboxEvent>, Error> {
        if limit == 0 || limit > MAX_EVENT_PAGE {
            return Err(ValidationError::new(
                "limit",
                format!("must be between 1 and {MAX_EVENT_PAGE}"),
            )
            .into());
        }
        let mut tx = self.store.snapshot().await?;
        Ok(tx.list_events(tenant, after, limit).await?)
    }
}

// ---------------------------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------------------------

fn conflict_error(last_conflict: Option<String>) -> Error {
    Error::Store(StoreError::Conflict(
        last_conflict.unwrap_or_else(|| "allocation conflict".to_string()),
    ))
}

fn validate_requests_shape(
    requests: &[AllocationRequest],
    max_allocations: usize,
) -> Result<(), Error> {
    if requests.is_empty() {
        return Err(
            ValidationError::new("allocations", "at least one allocation is required").into(),
        );
    }
    if requests.len() > max_allocations {
        return Err(ValidationError::new(
            "allocations",
            format!("at most {max_allocations} allocations are allowed"),
        )
        .into());
    }
    for (index, request) in requests.iter().enumerate() {
        if request.during.start >= request.during.end {
            return Err(ValidationError::new(
                format!("allocations[{index}].during"),
                "start must be before end",
            )
            .into());
        }
    }
    Ok(())
}

fn hold_expiry(
    ttl: Option<Duration>,
    now: Timestamp,
    config: &ServiceConfig,
) -> Result<Timestamp, Error> {
    let ttl = ttl.unwrap_or(config.default_hold_ttl);
    if ttl.is_zero() {
        return Err(ValidationError::new("ttl_ms", "must be greater than zero").into());
    }
    let ttl_ms = duration_to_ms(ttl, "ttl_ms")?;
    let max_ms = duration_to_ms(config.max_hold_ttl, "max_hold_ttl")?;
    if ttl_ms > max_ms {
        return Err(ValidationError::new(
            "ttl_ms",
            "must not exceed the configured maximum hold TTL",
        )
        .into());
    }
    add_ms(now, ttl_ms).ok_or_else(|| {
        Error::from(ValidationError::new(
            "ttl_ms",
            "expiry is outside the supported range",
        ))
    })
}

async fn lock_resources(
    tx: &mut dyn StoreTx,
    tenant: TenantId,
    requests: &[AllocationRequest],
) -> Result<HashMap<ResourceId, Resource>, Error> {
    let mut ids: Vec<ResourceId> = requests.iter().map(|r| r.resource_id).collect();
    ids.sort();
    ids.dedup();
    let mut resources = HashMap::with_capacity(ids.len());
    for id in ids {
        let Some(resource) = tx.lock_resource(tenant, id).await? else {
            return Err(Error::NotFound);
        };
        resources.insert(id, resource);
    }
    Ok(resources)
}

#[allow(clippy::too_many_arguments)]
async fn build_allocations(
    tx: &mut dyn StoreTx,
    tenant: TenantId,
    requests: &[AllocationRequest],
    resources: &HashMap<ResourceId, Resource>,
    allow_outside_schedule: bool,
    now: Timestamp,
    max_allocation_duration: Duration,
) -> Result<Vec<Allocation>, Error> {
    let max_duration_ms =
        duration_to_ms(max_allocation_duration, "config.max_allocation_duration")?;
    let mut schedules: HashMap<ResourceId, Option<Schedule>> = HashMap::new();
    let mut stored = Vec::with_capacity(requests.len());
    let mut blocked_by_resource: HashMap<ResourceId, Vec<TimeRange>> = HashMap::new();

    for (index, request) in requests.iter().enumerate() {
        let field = format!("allocations[{index}]");
        if request.during.start >= request.during.end {
            return Err(ValidationError::new(
                format!("{field}.during"),
                "start must be before end",
            )
            .into());
        }
        if request.during.duration_ms() > max_duration_ms {
            return Err(ValidationError::new(
                format!("{field}.during"),
                format!("duration must not exceed {max_duration_ms} ms"),
            )
            .into());
        }
        let resource = resources.get(&request.resource_id).ok_or(Error::NotFound)?;
        if !resource.active {
            return Err(Error::ResourceInactive(resource.id));
        }
        if request.units.get() > resource.policy.capacity.get() {
            return Err(ValidationError::new(
                format!("{field}.units"),
                "must not exceed the resource capacity",
            )
            .into());
        }
        let duration_ms = request.during.duration_ms();
        check_duration(resource, duration_ms)?;
        if !advance_allowed(resource, request.during.start, now)? {
            return Err(Error::AdvanceViolation(resource.id));
        }

        let allocation = Allocation::from_request(request, &resource.policy)?;
        if !allow_outside_schedule {
            if let std::collections::hash_map::Entry::Vacant(e) = schedules.entry(resource.id) {
                let schedule = tx.get_schedule(tenant, resource.id).await?;
                e.insert(schedule);
            }
            let schedule = schedules
                .get(&resource.id)
                .and_then(|entry| entry.as_ref())
                .ok_or(Error::ScheduleMissing(resource.id))?;
            let windows =
                resolve_schedule_windows(schedule, request.during.start, request.during.end)?;
            if !windows
                .iter()
                .any(|window| window.contains(&request.during))
            {
                return Err(Error::OutsideSchedule(resource.id));
            }
        }
        blocked_by_resource
            .entry(resource.id)
            .or_default()
            .push(allocation.blocked());
        stored.push(allocation);
    }

    for (resource_id, mut ranges) in blocked_by_resource {
        ranges.sort_by(|a, b| a.start.cmp(&b.start).then(a.end.cmp(&b.end)));
        for pair in ranges.windows(2) {
            if pair[1].start < pair[0].end {
                return Err(Error::OverlappingAllocations(resource_id));
            }
        }
    }
    Ok(stored)
}

async fn ensure_capacity(
    tx: &mut dyn StoreTx,
    tenant: TenantId,
    resources: &HashMap<ResourceId, Resource>,
    allocations: &[Allocation],
    now: Timestamp,
) -> Result<(), Error> {
    if allocations.is_empty() {
        return Ok(());
    }
    let mut start = allocations[0].blocked_start;
    let mut end = allocations[0].blocked_end;
    for allocation in allocations.iter().skip(1) {
        if allocation.blocked_start < start {
            start = allocation.blocked_start;
        }
        if allocation.blocked_end > end {
            end = allocation.blocked_end;
        }
    }
    let range = TimeRange::new(start, end)?;
    let mut ids: Vec<ResourceId> = resources.keys().copied().collect();
    ids.sort();
    let rows = tx.active_allocations(tenant, &ids, range, now).await?;

    for allocation in allocations {
        let resource = resources
            .get(&allocation.resource_id)
            .ok_or(Error::NotFound)?;
        let resource_rows: Vec<AllocationRow> = rows
            .iter()
            .filter(|row| row.resource_id == allocation.resource_id)
            .copied()
            .collect();
        let peak = u64::from(peak_usage(&resource_rows, allocation.blocked()));
        let requested = u64::from(allocation.units.get());
        let capacity = u64::from(resource.policy.capacity.get());
        if peak + requested > capacity {
            return Err(Error::InsufficientCapacity(allocation.resource_id));
        }
    }
    Ok(())
}

async fn evaluate_availability(
    tx: &mut dyn StoreTx,
    tenant: TenantId,
    resource: &Resource,
    schedules: &mut HashMap<ResourceId, Option<Schedule>>,
    item: AvailabilityQuery,
    now: Timestamp,
) -> Result<AvailabilityResult, Error> {
    let make = |available: bool, remaining_units: u32, reason: Option<UnavailableReason>| {
        AvailabilityResult {
            resource_id: item.resource_id,
            during: item.during,
            units: item.units,
            available,
            remaining_units,
            reason,
        }
    };

    if !resource.active {
        return Ok(make(false, 0, Some(UnavailableReason::ResourceInactive)));
    }
    let duration_ms = item.during.duration_ms();
    match check_duration(resource, duration_ms) {
        Ok(()) => {}
        Err(Error::DurationNotAllowed(_)) => {
            return Ok(make(false, 0, Some(UnavailableReason::DurationNotAllowed)));
        }
        Err(other) => return Err(other),
    }
    if !advance_allowed(resource, item.during.start, now)? {
        return Ok(make(false, 0, Some(UnavailableReason::AdvanceViolation)));
    }

    if let std::collections::hash_map::Entry::Vacant(e) = schedules.entry(resource.id) {
        let schedule = tx.get_schedule(tenant, resource.id).await?;
        e.insert(schedule);
    }
    let schedule = schedules.get(&resource.id).and_then(|entry| entry.clone());
    let Some(schedule) = schedule else {
        return Ok(make(false, 0, Some(UnavailableReason::ScheduleMissing)));
    };
    let windows = resolve_schedule_windows(&schedule, item.during.start, item.during.end)?;
    if !windows.iter().any(|window| window.contains(&item.during)) {
        return Ok(make(false, 0, Some(UnavailableReason::OutsideSchedule)));
    }

    let blocked = blocked_interval(resource, item.during.start, duration_ms)?;
    let rows = tx
        .active_allocations(tenant, &[resource.id], blocked, now)
        .await?;
    let peak = peak_usage(&rows, blocked);
    let remaining = resource.policy.capacity.get().saturating_sub(peak);
    if remaining >= item.units.get() {
        Ok(make(true, remaining, None))
    } else {
        Ok(make(
            false,
            remaining,
            Some(UnavailableReason::InsufficientCapacity),
        ))
    }
}

fn encode_cursor(booking: &Booking) -> String {
    format!("{}:{}", booking.created_at.as_millisecond(), booking.id)
}

fn decode_cursor(cursor: &str) -> Result<BookingCursor, ValidationError> {
    let invalid = || ValidationError::new("cursor", "invalid cursor");
    let (millis, id) = cursor.split_once(':').ok_or_else(invalid)?;
    let millis: i64 = millis.parse().map_err(|_| invalid())?;
    let created_at = Timestamp::from_millisecond(millis).map_err(|_| invalid())?;
    let id: BookingId = id.parse().map_err(|_| invalid())?;
    Ok(BookingCursor { created_at, id })
}

// Silence unused-import warnings for types used only in public signatures re-exported elsewhere.
#[allow(dead_code)]
fn _type_anchors(
    _: Option<ScheduleException>,
    _: Option<WeeklyWindow>,
    _: Option<NonZeroU32>,
    _: Option<&'static str>,
) {
}
