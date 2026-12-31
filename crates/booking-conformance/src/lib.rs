//! Shared conformance test suite for `booking-core` stores.
//!
//! Every store implementation must pass [`run_all`]. The suite exercises the full public
//! service surface: resources, schedules, DST resolution, holds, booking lifecycle, capacity
//! pools, multi-resource atomicity, availability queries, events, pagination and concurrency.

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use booking_core::{
    AllocationRequest, AvailabilityQuery, BookingFilter, BookingId, BookingService, BookingStatus,
    CancelBooking, CivilWindow, Clock, ConfirmHold, CreateBooking, CreateHold, CreateResource,
    Error, EventId, EventKind, Hold, HoldId, HoldStatus, IdGenerator, QuoteProvider, QuoteRequest,
    QuoteSnapshot, RescheduleBooking, Resource, ResourceId, ResourceKind, ResourcePolicy, Schedule,
    ScheduleException, ServiceConfig, SetSchedule, SlotQuery, Store, TenantId, TimeRange,
    Timestamp, UnavailableReason, UpdateResource, Weekday, WeeklyWindow, resolve_schedule_windows,
};
use jiff::civil;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const NOW: &str = "2026-07-14T06:00:00Z"; // Tuesday 08:00 in Europe/Andorra (CEST, UTC+2)

fn ts(value: &str) -> Timestamp {
    value.parse().expect("valid RFC3339 timestamp")
}

fn units(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).expect("units must be non-zero")
}

fn tenant_a() -> TenantId {
    "00000000-0000-0000-0000-00000000000a"
        .parse()
        .expect("tenant a")
}

fn tenant_b() -> TenantId {
    "00000000-0000-0000-0000-00000000000b"
        .parse()
        .expect("tenant b")
}

fn range(start: &str, end: &str) -> TimeRange {
    TimeRange::new(ts(start), ts(end)).expect("valid range")
}

fn alloc(resource: &Resource, start: &str, end: &str) -> AllocationRequest {
    AllocationRequest {
        resource_id: resource.id,
        during: range(start, end),
        units: units(1),
    }
}

/// Manually controlled clock.
#[derive(Debug, Clone)]
pub struct TestClock {
    now: Arc<Mutex<Timestamp>>,
}

impl TestClock {
    pub fn new(now: Timestamp) -> Self {
        Self {
            now: Arc::new(Mutex::new(now)),
        }
    }

    pub fn advance(&self, duration: Duration) {
        let mut guard = self.now.lock().expect("clock lock");
        let millis = i64::try_from(duration.as_millis()).expect("duration fits i64");
        *guard = Timestamp::from_millisecond(guard.as_millisecond() + millis)
            .expect("timestamp stays in range");
    }
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().expect("clock lock")
    }
}

struct Harness<S: Store> {
    service: BookingService<S>,
    clock: TestClock,
    store: S,
}

async fn harness<S, F>(factory: &F) -> Harness<S>
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let store = factory();
    let clock = TestClock::new(ts(NOW));
    let service = BookingService::new(
        store.clone(),
        Arc::new(clock.clone()),
        ServiceConfig::default(),
    );
    Harness {
        service,
        clock,
        store,
    }
}

async fn create_resource<S: Store>(
    h: &Harness<S>,
    tenant: TenantId,
    kind: &str,
    name: &str,
    policy: ResourcePolicy,
    metadata: Value,
) -> Resource {
    h.service
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind: ResourceKind::new(kind).expect("valid kind"),
            name: name.to_string(),
            policy,
            metadata,
        })
        .await
        .expect("create resource")
}

fn workshop_schedule(resource_id: ResourceId, timezone: &str) -> Schedule {
    Schedule {
        resource_id,
        timezone: timezone.to_string(),
        windows: Weekday::ALL[..5]
            .iter()
            .map(|weekday| WeeklyWindow {
                weekday: *weekday,
                start: civil::time(9, 0, 0, 0),
                end: civil::time(17, 0, 0, 0),
            })
            .collect(),
        exceptions: Vec::new(),
    }
}

async fn setup_workshop<S: Store>(
    h: &Harness<S>,
    tenant: TenantId,
    kind: &str,
    name: &str,
    policy: ResourcePolicy,
) -> Resource {
    let resource = create_resource(h, tenant, kind, name, policy, json!({})).await;
    h.service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: workshop_schedule(resource.id, "Europe/Andorra"),
        })
        .await
        .expect("set schedule");
    resource
}

/// Runs the complete conformance suite against stores produced by `factory`.
///
/// Call it from a test running on a multi-threaded Tokio runtime so the concurrency checks
/// actually exercise parallel tasks.
pub async fn run_all<S, F>(factory: F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    resources_and_schedules(&factory).await;
    schedule_resolution_and_dst().await;
    holds_and_expiry(&factory).await;
    confirm_and_booking_lifecycle(&factory).await;
    capacity_pools_and_multi_resource(&factory).await;
    availability_queries_and_slots(&factory).await;
    events_and_listing(&factory).await;
    rescheduling_lifecycle(&factory).await;
    quote_provider_and_id_generator(&factory).await;
    input_limits(&factory).await;
    concurrency_no_overbooking(&factory).await;
    concurrency_transitions(&factory).await;
}

// ---------------------------------------------------------------------------------------------
// Input limits and DoS bounds
// ---------------------------------------------------------------------------------------------

async fn input_limits<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let h = harness(factory).await;
    let tenant = tenant_a();
    let resource = setup_workshop(&h, tenant, "staff", "Ana", ResourcePolicy::default()).await;

    // find_slots: at most 3660 days are resolved directly by the schedule helper.
    let too_long_resolution = resolve_schedule_windows(
        &workshop_schedule(resource.id, "Europe/Andorra"),
        ts("2026-01-01T00:00:00Z"),
        ts("2036-03-01T00:00:00Z"),
    );
    match too_long_resolution {
        Err(Error::Validation(err)) => assert_eq!(err.field, "to"),
        other => panic!("expected validation error for schedule range, got {other:?}"),
    }

    // find_slots: the default query range is capped at 31 days.
    let too_wide = h
        .service
        .find_slots(SlotQuery {
            tenant_id: tenant,
            resource_ids: vec![resource.id],
            from: ts("2026-07-14T00:00:00Z"),
            to: ts("2026-08-15T00:00:00Z"), // 32 days
            duration: Duration::from_secs(60 * 60),
            step: Duration::from_secs(60 * 60),
            units: units(1),
            limit: None,
        })
        .await;
    match too_wide {
        Err(Error::Validation(err)) => assert_eq!(err.field, "to"),
        other => panic!("expected validation error for slot query range, got {other:?}"),
    }

    // Exactly 31 days is still accepted.
    let at_limit = h
        .service
        .find_slots(SlotQuery {
            tenant_id: tenant,
            resource_ids: vec![resource.id],
            from: ts("2026-07-14T07:00:00Z"),
            to: ts("2026-08-14T07:00:00Z"),
            duration: Duration::from_secs(60 * 60),
            step: Duration::from_secs(60 * 60),
            units: units(1),
            limit: Some(3),
        })
        .await
        .expect("31-day slot query is allowed");
    assert_eq!(at_limit.len(), 3);

    // check_availability: each item is capped at the default 31-day query range.
    let long_check = h
        .service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: resource.id,
                during: range("2026-07-14T07:00:00Z", "2026-08-15T07:00:00Z"),
                units: units(1),
            }],
        )
        .await;
    match long_check {
        Err(Error::Validation(err)) => assert_eq!(err.field, "items[0].during"),
        other => panic!("expected validation error for availability range, got {other:?}"),
    }

    // create_hold / create_booking: allocations are capped at the default 366 days.
    let long_hold = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2027-07-16T07:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: true,
            metadata: json!({}),
        })
        .await;
    match long_hold {
        Err(Error::Validation(err)) => assert_eq!(err.field, "allocations[0].during"),
        other => panic!("expected validation error for hold duration, got {other:?}"),
    }

    let long_booking = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2027-07-16T07:00:00Z",
            )],
            allow_outside_schedule: true,
            metadata: json!({}),
        })
        .await;
    match long_booking {
        Err(Error::Validation(err)) => assert_eq!(err.field, "allocations[0].during"),
        other => panic!("expected validation error for booking duration, got {other:?}"),
    }

    // Batch limits are enforced before any per-item work.
    let too_many_items: Vec<AvailabilityQuery> = (0..=500)
        .map(|_| AvailabilityQuery {
            resource_id: resource.id,
            during: range("2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z"),
            units: units(1),
        })
        .collect();
    match h.service.check_availability(tenant, too_many_items).await {
        Err(Error::Validation(err)) => assert_eq!(err.field, "items"),
        other => panic!("expected validation error for batch size, got {other:?}"),
    }

    let too_many_allocations: Vec<AllocationRequest> = (0..33)
        .map(|_| alloc(&resource, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z"))
        .collect();
    match h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: too_many_allocations,
            ttl: None,
            allow_outside_schedule: true,
            metadata: json!({}),
        })
        .await
    {
        Err(Error::Validation(err)) => assert_eq!(err.field, "allocations"),
        other => panic!("expected validation error for allocation count, got {other:?}"),
    }

    // Nothing was persisted by the rejected writes.
    let bookings = h
        .service
        .list_bookings(BookingFilter {
            tenant_id: tenant,
            resource_id: None,
            statuses: Vec::new(),
            overlapping: None,
            cursor: None,
            limit: None,
        })
        .await
        .expect("list bookings");
    assert!(bookings.items.is_empty());
}

// ---------------------------------------------------------------------------------------------
// 1. Resources and schedules
// ---------------------------------------------------------------------------------------------

async fn resources_and_schedules<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let h = harness(factory).await;
    let tenant = tenant_a();

    assert!(ResourceKind::new("").is_err());
    assert!(ResourceKind::new("Staff").is_err());
    assert!(ResourceKind::new("staff").is_ok());

    let resource = create_resource(
        &h,
        tenant,
        "staff",
        "Ana",
        ResourcePolicy::default(),
        json!({"chair": 2}),
    )
    .await;
    assert!(resource.active);
    assert_eq!(resource.policy.capacity.get(), 1);
    assert_eq!(
        h.service
            .get_resource(tenant, resource.id)
            .await
            .expect("get resource"),
        resource
    );
    assert!(matches!(
        h.service.get_resource(tenant_b(), resource.id).await,
        Err(Error::NotFound)
    ));

    // Invalid creates are rejected, never clamped.
    let bad_name = h
        .service
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind: ResourceKind::new("staff").unwrap(),
            name: "   ".into(),
            policy: ResourcePolicy::default(),
            metadata: json!({}),
        })
        .await;
    assert!(matches!(bad_name, Err(Error::Validation(_))));

    let bad_metadata = h
        .service
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind: ResourceKind::new("staff").unwrap(),
            name: "Valid".into(),
            policy: ResourcePolicy::default(),
            metadata: json!([1, 2, 3]),
        })
        .await;
    assert!(matches!(bad_metadata, Err(Error::Validation(_))));

    let bad_policy = ResourcePolicy {
        min_duration: Some(Duration::from_secs(60)),
        max_duration: Some(Duration::from_secs(30)),
        ..ResourcePolicy::default()
    };
    assert!(bad_policy.validate().is_err());

    // Listing and filtering.
    let room = create_resource(
        &h,
        tenant,
        "room",
        "Room 1",
        ResourcePolicy::default(),
        json!({}),
    )
    .await;
    let staff = h
        .service
        .list_resources(booking_core::ResourceFilter {
            tenant_id: tenant,
            kind: Some(ResourceKind::new("staff").unwrap()),
            active: None,
        })
        .await
        .expect("list resources");
    assert_eq!(staff.len(), 1);
    assert_eq!(staff[0].id, resource.id);
    let all = h
        .service
        .list_resources(booking_core::ResourceFilter {
            tenant_id: tenant,
            kind: None,
            active: None,
        })
        .await
        .expect("list all resources");
    assert_eq!(all.len(), 2);
    let other_tenant = h
        .service
        .list_resources(booking_core::ResourceFilter {
            tenant_id: tenant_b(),
            kind: None,
            active: None,
        })
        .await
        .expect("list other tenant");
    assert!(other_tenant.is_empty());

    // Update (PATCH semantics).
    let updated = h
        .service
        .update_resource(UpdateResource {
            tenant_id: tenant,
            resource_id: resource.id,
            name: Some("Ana Ruiz".into()),
            policy: Some(ResourcePolicy {
                capacity: units(3),
                ..ResourcePolicy::default()
            }),
            active: Some(true),
            metadata: None,
        })
        .await
        .expect("update resource");
    assert_eq!(updated.name, "Ana Ruiz");
    assert_eq!(updated.policy.capacity.get(), 3);
    assert_eq!(updated.metadata, json!({"chair": 2}));
    assert_eq!(updated.created_at, resource.created_at);
    assert!(updated.updated_at >= resource.updated_at);

    // Schedule validation and persistence.
    let bad_tz = h
        .service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: Schedule {
                resource_id: resource.id,
                timezone: "Mars/Olympus".into(),
                windows: vec![],
                exceptions: vec![],
            },
        })
        .await;
    assert!(matches!(bad_tz, Err(Error::Validation(_))));

    let schedule = workshop_schedule(resource.id, "Europe/Andorra");
    let saved = h
        .service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: schedule.clone(),
        })
        .await
        .expect("set schedule");
    assert_eq!(saved, schedule);
    assert_eq!(
        h.service
            .get_schedule(tenant, resource.id)
            .await
            .expect("get schedule"),
        Some(schedule)
    );
    assert_eq!(
        h.service
            .get_schedule(tenant_b(), resource.id)
            .await
            .expect("get schedule other tenant"),
        None
    );
    assert!(matches!(
        h.service
            .set_schedule(SetSchedule {
                tenant_id: tenant,
                schedule: Schedule {
                    resource_id: ResourceId::new(),
                    timezone: "UTC".into(),
                    windows: vec![],
                    exceptions: vec![],
                },
            })
            .await,
        Err(Error::NotFound)
    ));

    let bad_exception = Schedule {
        resource_id: resource.id,
        timezone: "Europe/Andorra".into(),
        windows: vec![],
        exceptions: vec![ScheduleException {
            local_date: civil::date(2026, 7, 15),
            closed: true,
            windows: vec![CivilWindow {
                start: civil::time(9, 0, 0, 0),
                end: civil::time(10, 0, 0, 0),
            }],
        }],
    };
    assert!(bad_exception.validate().is_err());

    // Inactive resources reject new holds/bookings but remain readable.
    h.service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: workshop_schedule(room.id, "Europe/Andorra"),
        })
        .await
        .expect("room schedule");
    let deactivated = h
        .service
        .update_resource(UpdateResource {
            tenant_id: tenant,
            resource_id: room.id,
            name: None,
            policy: None,
            active: Some(false),
            metadata: None,
        })
        .await
        .expect("deactivate");
    assert!(!deactivated.active);
    let result = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(&room, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z")],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await;
    assert!(matches!(result, Err(Error::ResourceInactive(id)) if id == room.id));
}

// ---------------------------------------------------------------------------------------------
// 2. Schedule resolution and DST (pure functions)
// ---------------------------------------------------------------------------------------------

fn sunday_full_day(resource_id: ResourceId, timezone: &str) -> Schedule {
    Schedule {
        resource_id,
        timezone: timezone.to_string(),
        windows: vec![WeeklyWindow {
            weekday: Weekday::Sunday,
            start: civil::time(0, 0, 0, 0),
            end: civil::time(0, 0, 0, 0),
        }],
        exceptions: Vec::new(),
    }
}

fn assert_single_window(
    schedule: &Schedule,
    from: &str,
    to: &str,
    expected_start: &str,
    expected_end: &str,
    expected_ms: i64,
) {
    schedule.validate().expect("valid schedule");
    let windows = resolve_schedule_windows(schedule, ts(from), ts(to)).expect("resolve windows");
    assert_eq!(windows.len(), 1, "expected one window, got {windows:?}");
    assert_eq!(windows[0].start, ts(expected_start), "window start");
    assert_eq!(windows[0].end, ts(expected_end), "window end");
    assert_eq!(windows[0].duration_ms(), expected_ms, "window length");
}

async fn schedule_resolution_and_dst() {
    const HOUR_MS: i64 = 60 * 60 * 1000;

    // Europe/Andorra: DST starts 2026-03-29 02:00 CET -> 03:00 CEST.
    let andorra = sunday_full_day(ResourceId::new(), "Europe/Andorra");
    assert_single_window(
        &andorra,
        "2026-03-28T12:00:00Z",
        "2026-03-30T12:00:00Z",
        "2026-03-28T23:00:00Z",
        "2026-03-29T22:00:00Z",
        23 * HOUR_MS,
    );
    // Europe/Andorra: DST ends 2026-10-25 03:00 CEST -> 02:00 CET.
    assert_single_window(
        &andorra,
        "2026-10-24T12:00:00Z",
        "2026-10-26T12:00:00Z",
        "2026-10-24T22:00:00Z",
        "2026-10-25T23:00:00Z",
        25 * HOUR_MS,
    );

    // America/New_York: DST starts 2024-03-10 and ends 2024-11-03.
    let new_york = sunday_full_day(ResourceId::new(), "America/New_York");
    assert_single_window(
        &new_york,
        "2024-03-09T12:00:00Z",
        "2024-03-11T12:00:00Z",
        "2024-03-10T05:00:00Z",
        "2024-03-11T04:00:00Z",
        23 * HOUR_MS,
    );
    assert_single_window(
        &new_york,
        "2024-11-02T12:00:00Z",
        "2024-11-04T12:00:00Z",
        "2024-11-03T04:00:00Z",
        "2024-11-04T05:00:00Z",
        25 * HOUR_MS,
    );

    // Australia/Lord_Howe: 30-minute DST shift (23.5 h and 24.5 h days).
    let lord_howe = sunday_full_day(ResourceId::new(), "Australia/Lord_Howe");
    assert_single_window(
        &lord_howe,
        "2026-10-03T12:00:00Z",
        "2026-10-05T12:00:00Z",
        "2026-10-03T13:30:00Z",
        "2026-10-04T13:00:00Z",
        84_600_000,
    );
    assert_single_window(
        &lord_howe,
        "2026-04-04T12:00:00Z",
        "2026-04-06T12:00:00Z",
        "2026-04-04T13:00:00Z",
        "2026-04-05T13:30:00Z",
        88_200_000,
    );

    // Weekly Mon-Fri 09:00-17:00 with a closed Wednesday and a custom Saturday.
    let schedule = Schedule {
        resource_id: ResourceId::new(),
        timezone: "Europe/Andorra".into(),
        windows: workshop_schedule(ResourceId::new(), "Europe/Andorra").windows,
        exceptions: vec![
            ScheduleException {
                local_date: civil::date(2026, 7, 15), // Wednesday
                closed: true,
                windows: vec![],
            },
            ScheduleException {
                local_date: civil::date(2026, 7, 18), // Saturday
                closed: false,
                windows: vec![CivilWindow {
                    start: civil::time(10, 0, 0, 0),
                    end: civil::time(13, 0, 0, 0),
                }],
            },
        ],
    };
    let windows = resolve_schedule_windows(
        &schedule,
        ts("2026-07-14T00:00:00Z"),
        ts("2026-07-19T00:00:00Z"),
    )
    .expect("resolve");
    assert_eq!(
        windows,
        vec![
            range("2026-07-14T07:00:00Z", "2026-07-14T15:00:00Z"), // Tuesday
            range("2026-07-16T07:00:00Z", "2026-07-16T15:00:00Z"), // Thursday
            range("2026-07-17T07:00:00Z", "2026-07-17T15:00:00Z"), // Friday
            range("2026-07-18T08:00:00Z", "2026-07-18T11:00:00Z"), // Saturday exception
        ]
    );
}

// ---------------------------------------------------------------------------------------------
// 3. Holds, expiry and release
// ---------------------------------------------------------------------------------------------

async fn holds_and_expiry<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let h = harness(factory).await;
    let tenant = tenant_a();
    let resource = setup_workshop(&h, tenant, "staff", "Ana", ResourcePolicy::default()).await;
    let start = "2026-07-14T07:00:00Z"; // 09:00 Europe/Andorra
    let end = "2026-07-14T08:00:00Z";

    let hold = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(&resource, start, end)],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({"customer": "c1"}),
        })
        .await
        .expect("create hold");
    assert_eq!(hold.status, HoldStatus::Active);
    assert_eq!(hold.created_at, ts(NOW));
    assert_eq!(hold.expires_at, ts("2026-07-14T06:15:00Z"));
    assert_eq!(hold.allocations.len(), 1);
    assert_eq!(hold.allocations[0].blocked_start, ts(start));
    assert_eq!(hold.allocations[0].blocked_end, ts(end));

    // An active hold consumes capacity.
    let conflict = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(&resource, start, end)],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await;
    assert!(matches!(conflict, Err(Error::InsufficientCapacity(id)) if id == resource.id));

    // Release is idempotent and frees capacity.
    let released = h
        .service
        .release_hold(tenant, hold.id)
        .await
        .expect("release");
    assert_eq!(released.status, HoldStatus::Released);
    assert_eq!(released.ended_at, Some(ts(NOW)));
    assert_eq!(
        h.service
            .release_hold(tenant, hold.id)
            .await
            .expect("release again"),
        released
    );
    let hold2 = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(&resource, start, end)],
            ttl: Some(Duration::from_secs(30 * 60)),
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("hold after release");
    assert_eq!(hold2.expires_at, ts("2026-07-14T06:30:00Z"));

    // TTL is validated, never clamped.
    for bad_ttl in [Duration::ZERO, Duration::from_secs(61 * 60)] {
        let result = h
            .service
            .create_hold(CreateHold {
                tenant_id: tenant,
                allocations: vec![alloc(&resource, start, end)],
                ttl: Some(bad_ttl),
                allow_outside_schedule: false,
                metadata: json!({}),
            })
            .await;
        assert!(matches!(result, Err(Error::Validation(_))));
    }

    // Expiry is logical at `expires_at` (even before any write purges the hold).
    h.clock.advance(Duration::from_secs(30 * 60)); // now == expires_at
    let fetched = h
        .service
        .get_hold(tenant, hold2.id)
        .await
        .expect("get hold");
    assert_eq!(fetched.status, HoldStatus::Expired);
    assert_eq!(fetched.ended_at, Some(ts("2026-07-14T06:30:00Z")));
    let confirm = h
        .service
        .confirm_hold(ConfirmHold {
            tenant_id: tenant,
            hold_id: hold2.id,
            metadata: json!({}),
        })
        .await;
    assert!(matches!(confirm, Err(Error::HoldExpired)));

    // Expired holds no longer consume capacity.
    let hold3 = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(&resource, start, end)],
            ttl: Some(Duration::from_secs(5 * 60)),
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("capacity free after expiry");
    assert_eq!(hold3.created_at, ts("2026-07-14T06:30:00Z"));
    assert_eq!(hold3.expires_at, ts("2026-07-14T06:35:00Z"));

    h.clock.advance(Duration::from_secs(5 * 60));
    let released_expired = h
        .service
        .release_hold(tenant, hold3.id)
        .await
        .expect("release expired is ok");
    assert_eq!(released_expired.status, HoldStatus::Expired);

    // A released hold cannot be confirmed.
    let confirm_released = h
        .service
        .confirm_hold(ConfirmHold {
            tenant_id: tenant,
            hold_id: hold.id,
            metadata: json!({}),
        })
        .await;
    assert!(matches!(confirm_released, Err(Error::HoldNotActive)));

    // Cross-tenant access looks like "not found".
    assert!(matches!(
        h.service.get_hold(tenant_b(), hold3.id).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        h.service
            .get_hold(tenant, booking_core::HoldId::new())
            .await,
        Err(Error::NotFound)
    ));
}

// ---------------------------------------------------------------------------------------------
// 4. Confirm hold and booking lifecycle
// ---------------------------------------------------------------------------------------------

async fn confirm_and_booking_lifecycle<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let h = harness(factory).await;
    let tenant = tenant_a();
    let resource = setup_workshop(&h, tenant, "staff", "Ana", ResourcePolicy::default()).await;
    let start = "2026-07-14T07:00:00Z";
    let end = "2026-07-14T08:00:00Z";

    let hold = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(&resource, start, end)],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({"customer": "a"}),
        })
        .await
        .expect("hold");
    let booking = h
        .service
        .confirm_hold(ConfirmHold {
            tenant_id: tenant,
            hold_id: hold.id,
            metadata: json!({"payment": "pi_1"}),
        })
        .await
        .expect("confirm");
    assert_eq!(booking.status, BookingStatus::Confirmed);
    assert_eq!(booking.metadata, json!({"payment": "pi_1"}));
    assert_eq!(booking.allocations, hold.allocations);
    assert_eq!(
        h.service
            .get_booking(tenant, booking.id)
            .await
            .expect("get"),
        booking
    );

    let confirmed_hold = h.service.get_hold(tenant, hold.id).await.expect("hold");
    assert_eq!(confirmed_hold.status, HoldStatus::Confirmed);
    assert_eq!(confirmed_hold.confirmed_booking_id, Some(booking.id));
    assert_eq!(confirmed_hold.ended_at, Some(ts(NOW)));
    assert!(matches!(
        h.service
            .confirm_hold(ConfirmHold {
                tenant_id: tenant,
                hold_id: hold.id,
                metadata: json!({}),
            })
            .await,
        Err(Error::HoldNotActive)
    ));
    assert!(matches!(
        h.service.release_hold(tenant, hold.id).await,
        Err(Error::HoldNotActive)
    ));

    // A confirmed booking keeps consuming capacity.
    assert!(matches!(
        h.service
            .create_hold(CreateHold {
                tenant_id: tenant,
                allocations: vec![alloc(&resource, start, end)],
                ttl: None,
                allow_outside_schedule: false,
                metadata: json!({}),
            })
            .await,
        Err(Error::InsufficientCapacity(_))
    ));

    // Cancel: terminal, idempotent and frees capacity.
    let cancelled = h
        .service
        .cancel_booking(CancelBooking {
            tenant_id: tenant,
            booking_id: booking.id,
            reason: Some("customer request".into()),
        })
        .await
        .expect("cancel");
    assert_eq!(cancelled.status, BookingStatus::Cancelled);
    assert_eq!(cancelled.cancelled_at, Some(ts(NOW)));
    assert_eq!(cancelled.cancel_reason.as_deref(), Some("customer request"));
    assert_eq!(
        h.service
            .cancel_booking(CancelBooking {
                tenant_id: tenant,
                booking_id: booking.id,
                reason: None,
            })
            .await
            .expect("cancel again"),
        cancelled
    );
    assert!(matches!(
        h.service.complete_booking(tenant, booking.id).await,
        Err(Error::InvalidTransition { .. })
    ));
    assert!(matches!(
        h.service.mark_no_show(tenant, booking.id).await,
        Err(Error::InvalidTransition { .. })
    ));

    // Capacity is free again after cancellation.
    let hold2 = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(&resource, start, end)],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("hold after cancel");
    let booking2 = h
        .service
        .confirm_hold(ConfirmHold {
            tenant_id: tenant,
            hold_id: hold2.id,
            metadata: json!({}),
        })
        .await
        .expect("confirm 2");
    let completed = h
        .service
        .complete_booking(tenant, booking2.id)
        .await
        .expect("complete");
    assert_eq!(completed.status, BookingStatus::Completed);
    assert_eq!(completed.completed_at, Some(ts(NOW)));
    assert!(matches!(
        h.service.complete_booking(tenant, booking2.id).await,
        Err(Error::InvalidTransition { .. })
    ));
    assert!(matches!(
        h.service
            .cancel_booking(CancelBooking {
                tenant_id: tenant,
                booking_id: booking2.id,
                reason: None,
            })
            .await,
        Err(Error::InvalidTransition { .. })
    ));

    // No-show on a third (adjacent) window.
    let booking3 = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T08:00:00Z",
                "2026-07-14T09:00:00Z",
            )],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("direct booking in adjacent window");
    let no_show = h
        .service
        .mark_no_show(tenant, booking3.id)
        .await
        .expect("no show");
    assert_eq!(no_show.status, BookingStatus::NoShow);
    assert_eq!(no_show.no_show_at, Some(ts(NOW)));
    assert!(matches!(
        h.service.mark_no_show(tenant, booking3.id).await,
        Err(Error::InvalidTransition { .. })
    ));
    assert!(matches!(
        h.service
            .cancel_booking(CancelBooking {
                tenant_id: tenant,
                booking_id: booking3.id,
                reason: None,
            })
            .await,
        Err(Error::InvalidTransition { .. })
    ));

    // Unknown and cross-tenant ids behave as not found.
    assert!(matches!(
        h.service.get_booking(tenant_b(), booking.id).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        h.service
            .cancel_booking(CancelBooking {
                tenant_id: tenant,
                booking_id: BookingId::new(),
                reason: None,
            })
            .await,
        Err(Error::NotFound)
    ));
}

// ---------------------------------------------------------------------------------------------
// 5. Capacity pools, overlapping requests and multi-resource atomicity
// ---------------------------------------------------------------------------------------------

async fn capacity_pools_and_multi_resource<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let h = harness(factory).await;
    let tenant = tenant_a();

    // Capacity pool: three 4-seat tables available simultaneously.
    let table = setup_workshop(
        &h,
        tenant,
        "table_4",
        "Tables for 4",
        ResourcePolicy {
            capacity: units(3),
            ..ResourcePolicy::default()
        },
    )
    .await;
    let start = "2026-07-14T07:00:00Z";
    let end = "2026-07-14T08:30:00Z";
    let hold_units = |count: u32| CreateHold {
        tenant_id: tenant,
        allocations: vec![AllocationRequest {
            resource_id: table.id,
            during: range(start, end),
            units: units(count),
        }],
        ttl: None,
        allow_outside_schedule: false,
        metadata: json!({}),
    };

    let h1 = h
        .service
        .create_hold(hold_units(2))
        .await
        .expect("2 of 3 units");
    let conflict = h.service.create_hold(hold_units(2)).await;
    assert!(matches!(conflict, Err(Error::InsufficientCapacity(id)) if id == table.id));

    let availability = h
        .service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: table.id,
                during: range(start, end),
                units: units(1),
            }],
        )
        .await
        .expect("check");
    assert!(availability[0].available);
    assert_eq!(availability[0].remaining_units, 1);
    assert!(availability[0].reason.is_none());

    let h3 = h
        .service
        .create_hold(hold_units(1))
        .await
        .expect("last unit");
    assert!(matches!(
        h.service.create_hold(hold_units(1)).await,
        Err(Error::InsufficientCapacity(_))
    ));
    h.service
        .release_hold(tenant, h1.id)
        .await
        .expect("release");
    let h4 = h
        .service
        .create_hold(hold_units(2))
        .await
        .expect("two units free again");
    assert_eq!(h3.allocations[0].units.get(), 1);
    assert_eq!(h4.allocations[0].units.get(), 2);

    // Adjacent allocations on the same resource are allowed; overlapping ones are rejected.
    let staff = setup_workshop(&h, tenant, "staff", "Ana", ResourcePolicy::default()).await;
    let adjacent = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![
                alloc(&staff, "2026-07-14T09:00:00Z", "2026-07-14T10:00:00Z"),
                alloc(&staff, "2026-07-14T10:00:00Z", "2026-07-14T11:00:00Z"),
            ],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("adjacent allocations");
    assert_eq!(adjacent.allocations.len(), 2);

    let overlap = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![
                alloc(&staff, "2026-07-14T12:00:00Z", "2026-07-14T13:00:00Z"),
                alloc(&staff, "2026-07-14T12:30:00Z", "2026-07-14T13:30:00Z"),
            ],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await;
    assert!(matches!(overlap, Err(Error::OverlappingAllocations(id)) if id == staff.id));

    // Multi-resource booking is atomic: if the second resource fails, the first stays free.
    let room = setup_workshop(&h, tenant, "room", "Sala 1", ResourcePolicy::default()).await;
    let staff_hold = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &staff,
                "2026-07-14T11:00:00Z",
                "2026-07-14T12:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("staff hold");
    let failed_combo = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![
                alloc(&room, "2026-07-14T11:00:00Z", "2026-07-14T12:00:00Z"),
                alloc(&staff, "2026-07-14T11:00:00Z", "2026-07-14T12:00:00Z"),
            ],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await;
    assert!(matches!(failed_combo, Err(Error::InsufficientCapacity(id)) if id == staff.id));

    let room_free = h
        .service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: room.id,
                during: range("2026-07-14T11:00:00Z", "2026-07-14T12:00:00Z"),
                units: units(1),
            }],
        )
        .await
        .expect("room availability");
    assert!(room_free[0].available);
    assert_eq!(room_free[0].remaining_units, 1);

    h.service
        .release_hold(tenant, staff_hold.id)
        .await
        .expect("release staff");
    let combo = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![
                alloc(&room, "2026-07-14T11:00:00Z", "2026-07-14T12:00:00Z"),
                alloc(&staff, "2026-07-14T11:00:00Z", "2026-07-14T12:00:00Z"),
            ],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("composite booking");
    assert_eq!(combo.allocations.len(), 2);
}

// ---------------------------------------------------------------------------------------------
// 6. Availability queries, slot search and outside-schedule overrides
// ---------------------------------------------------------------------------------------------

async fn availability_queries_and_slots<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let h = harness(factory).await;
    let tenant = tenant_a();
    let policy = ResourcePolicy {
        capacity: units(1),
        buffer_after: Duration::from_secs(15 * 60),
        min_duration: Some(Duration::from_secs(30 * 60)),
        max_duration: Some(Duration::from_secs(90 * 60)),
        min_advance: Some(Duration::from_secs(60 * 60)),
        max_advance: Some(Duration::from_secs(30 * 24 * 60 * 60)),
        ..ResourcePolicy::default()
    };
    let resource = setup_workshop(&h, tenant, "staff", "Ana", policy).await;
    let slot_query =
        |from: &str, to: &str, duration_s: u64, step_s: u64, limit: Option<usize>| SlotQuery {
            tenant_id: tenant,
            resource_ids: vec![resource.id],
            from: ts(from),
            to: ts(to),
            duration: Duration::from_secs(duration_s),
            step: Duration::from_secs(step_s),
            units: units(1),
            limit,
        };

    // Hourly slots 09:00-12:00 local (07:00-10:00Z), duration 60 min.
    let slots = h
        .service
        .find_slots(slot_query(
            "2026-07-14T07:00:00Z",
            "2026-07-14T10:00:00Z",
            3600,
            3600,
            None,
        ))
        .await
        .expect("find slots");
    assert_eq!(
        slots.iter().map(|slot| slot.start).collect::<Vec<_>>(),
        vec![
            ts("2026-07-14T07:00:00Z"),
            ts("2026-07-14T08:00:00Z"),
            ts("2026-07-14T09:00:00Z"),
        ]
    );
    assert!(slots.iter().all(|slot| slot.remaining_units == 1));

    // 15-minute grid, 30-minute appointments: 09:00, 09:15, 09:30 local.
    let quarter_slots = h
        .service
        .find_slots(slot_query(
            "2026-07-14T07:00:00Z",
            "2026-07-14T08:00:00Z",
            1800,
            900,
            None,
        ))
        .await
        .expect("quarter slots");
    assert_eq!(
        quarter_slots
            .iter()
            .map(|slot| slot.start)
            .collect::<Vec<_>>(),
        vec![
            ts("2026-07-14T07:00:00Z"),
            ts("2026-07-14T07:15:00Z"),
            ts("2026-07-14T07:30:00Z"),
        ]
    );

    let limited = h
        .service
        .find_slots(slot_query(
            "2026-07-14T07:00:00Z",
            "2026-07-14T10:00:00Z",
            3600,
            3600,
            Some(1),
        ))
        .await
        .expect("limited slots");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].start, ts("2026-07-14T07:00:00Z"));

    // Book 07:00-08:00Z; its buffer blocks until 08:15Z, so the 08:00 slot disappears.
    h.service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("book first slot");
    let after_booking = h
        .service
        .find_slots(slot_query(
            "2026-07-14T07:00:00Z",
            "2026-07-14T10:00:00Z",
            3600,
            3600,
            None,
        ))
        .await
        .expect("slots after booking");
    assert_eq!(
        after_booking
            .iter()
            .map(|slot| slot.start)
            .collect::<Vec<_>>(),
        vec![ts("2026-07-14T09:00:00Z")]
    );

    // Exact availability checks.
    let schedule_missing = create_resource(
        &h,
        tenant,
        "staff",
        "Beto",
        ResourcePolicy::default(),
        json!({}),
    )
    .await;
    let queries = vec![
        AvailabilityQuery {
            resource_id: resource.id,
            during: range("2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z"),
            units: units(1),
        },
        AvailabilityQuery {
            resource_id: resource.id,
            during: range("2026-07-14T08:15:00Z", "2026-07-14T09:15:00Z"),
            units: units(1),
        },
        AvailabilityQuery {
            resource_id: resource.id,
            during: range("2026-07-14T16:00:00Z", "2026-07-14T17:00:00Z"),
            units: units(1),
        },
        AvailabilityQuery {
            resource_id: resource.id,
            during: range("2026-07-14T07:30:00Z", "2026-07-14T07:50:00Z"),
            units: units(1),
        },
        AvailabilityQuery {
            resource_id: resource.id,
            during: range("2026-09-01T07:00:00Z", "2026-09-01T08:00:00Z"),
            units: units(1),
        },
        AvailabilityQuery {
            resource_id: schedule_missing.id,
            during: range("2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z"),
            units: units(1),
        },
        AvailabilityQuery {
            resource_id: resource.id,
            during: range("2026-07-14T09:00:00Z", "2026-07-14T10:00:00Z"),
            units: units(2),
        },
    ];
    let results = h
        .service
        .check_availability(tenant, queries)
        .await
        .expect("check availability");
    assert!(!results[0].available);
    assert_eq!(
        results[0].reason,
        Some(UnavailableReason::InsufficientCapacity)
    );
    assert_eq!(results[0].remaining_units, 0);

    // Touching the end of the existing blocked interval is allowed (half-open ranges).
    assert!(results[1].available);
    assert_eq!(results[1].remaining_units, 1);
    assert_eq!(results[1].reason, None);

    assert!(!results[2].available);
    assert_eq!(results[2].reason, Some(UnavailableReason::OutsideSchedule));

    assert!(!results[3].available);
    assert_eq!(
        results[3].reason,
        Some(UnavailableReason::DurationNotAllowed)
    );

    assert!(!results[4].available);
    assert_eq!(results[4].reason, Some(UnavailableReason::AdvanceViolation));

    assert!(!results[5].available);
    assert_eq!(results[5].reason, Some(UnavailableReason::ScheduleMissing));

    assert!(!results[6].available);
    assert_eq!(
        results[6].reason,
        Some(UnavailableReason::InsufficientCapacity)
    );
    assert_eq!(results[6].remaining_units, 1);

    assert!(matches!(
        h.service
            .check_availability(
                tenant,
                vec![AvailabilityQuery {
                    resource_id: ResourceId::new(),
                    during: range("2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z"),
                    units: units(1),
                }],
            )
            .await,
        Err(Error::NotFound)
    ));

    // Duration bounds apply to holds and bookings too.
    let too_short = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T08:00:00Z",
                "2026-07-14T08:20:00Z",
            )],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await;
    assert!(matches!(too_short, Err(Error::DurationNotAllowed(id)) if id == resource.id));

    // A resource without a schedule requires the explicit override, which bypasses only the schedule.
    let no_schedule = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &schedule_missing,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await;
    assert!(matches!(no_schedule, Err(Error::ScheduleMissing(_))));
    h.service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &schedule_missing,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            allow_outside_schedule: true,
            metadata: json!({}),
        })
        .await
        .expect("override booking");

    // find_slots for an inactive resource is empty; check_availability reports why.
    h.service
        .update_resource(UpdateResource {
            tenant_id: tenant,
            resource_id: resource.id,
            name: None,
            policy: None,
            active: Some(false),
            metadata: None,
        })
        .await
        .expect("deactivate");
    let inactive_slots = h
        .service
        .find_slots(slot_query(
            "2026-07-14T07:00:00Z",
            "2026-07-14T10:00:00Z",
            3600,
            3600,
            None,
        ))
        .await
        .expect("slots inactive");
    assert!(inactive_slots.is_empty());
    let inactive = h
        .service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: resource.id,
                during: range("2026-07-14T08:00:00Z", "2026-07-14T09:00:00Z"),
                units: units(1),
            }],
        )
        .await
        .expect("availability inactive");
    assert_eq!(
        inactive[0].reason,
        Some(UnavailableReason::ResourceInactive)
    );
    assert_eq!(inactive[0].remaining_units, 0);
}

// ---------------------------------------------------------------------------------------------
// 7. Events, listing, filtering and pagination
// ---------------------------------------------------------------------------------------------

async fn events_and_listing<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let h = harness(factory).await;
    let tenant = tenant_a();
    let staff = setup_workshop(&h, tenant, "staff", "Ana", ResourcePolicy::default()).await;
    let room = setup_workshop(&h, tenant, "room", "Sala 1", ResourcePolicy::default()).await;
    let meta = json!({});

    let b1 = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &staff,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            allow_outside_schedule: false,
            metadata: meta.clone(),
        })
        .await
        .expect("b1");

    let hold2 = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &staff,
                "2026-07-14T08:00:00Z",
                "2026-07-14T09:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: meta.clone(),
        })
        .await
        .expect("hold2");
    let b2 = h
        .service
        .confirm_hold(ConfirmHold {
            tenant_id: tenant,
            hold_id: hold2.id,
            metadata: meta.clone(),
        })
        .await
        .expect("b2");

    let b3 = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(&room, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z")],
            allow_outside_schedule: false,
            metadata: meta.clone(),
        })
        .await
        .expect("b3");

    let hold4 = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(&room, "2026-07-14T08:00:00Z", "2026-07-14T09:00:00Z")],
            ttl: None,
            allow_outside_schedule: false,
            metadata: meta.clone(),
        })
        .await
        .expect("hold4");
    h.service
        .release_hold(tenant, hold4.id)
        .await
        .expect("release hold4");

    let b5 = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &staff,
                "2026-07-14T09:00:00Z",
                "2026-07-14T10:00:00Z",
            )],
            allow_outside_schedule: false,
            metadata: meta.clone(),
        })
        .await
        .expect("b5");
    h.service
        .cancel_booking(CancelBooking {
            tenant_id: tenant,
            booking_id: b5.id,
            reason: None,
        })
        .await
        .expect("cancel b5");

    let b6 = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(&room, "2026-07-14T09:00:00Z", "2026-07-14T10:00:00Z")],
            allow_outside_schedule: false,
            metadata: meta.clone(),
        })
        .await
        .expect("b6");
    h.service
        .complete_booking(tenant, b6.id)
        .await
        .expect("complete b6");

    let b7 = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &staff,
                "2026-07-14T10:00:00Z",
                "2026-07-14T11:00:00Z",
            )],
            allow_outside_schedule: false,
            metadata: meta.clone(),
        })
        .await
        .expect("b7");
    h.service
        .mark_no_show(tenant, b7.id)
        .await
        .expect("no show b7");

    // Outbox feed order and payloads.
    let events = h
        .service
        .list_events(tenant, None, 100)
        .await
        .expect("list events");
    let expected_kinds = vec![
        EventKind::BookingCreated, // b1 direct
        EventKind::HoldCreated,    // hold2
        EventKind::HoldConfirmed,
        EventKind::BookingCreated, // b2
        EventKind::BookingCreated, // b3
        EventKind::HoldCreated,    // hold4
        EventKind::HoldReleased,
        EventKind::BookingCreated, // b5
        EventKind::BookingCancelled,
        EventKind::BookingCreated, // b6
        EventKind::BookingCompleted,
        EventKind::BookingCreated, // b7
        EventKind::BookingNoShow,
    ];
    assert_eq!(
        events.iter().map(|event| event.kind).collect::<Vec<_>>(),
        expected_kinds
    );
    assert!(events.windows(2).all(|pair| pair[1].seq > pair[0].seq));
    assert_eq!(events[0].payload["source"], "direct");
    assert_eq!(events[0].payload["booking"]["id"], json!(b1.id));
    assert_eq!(events[3].payload["source"], "hold");
    assert_eq!(events[3].payload["booking"]["id"], json!(b2.id));
    assert_eq!(events[1].payload["hold"]["id"], json!(hold2.id));
    assert_eq!(events[6].payload["hold"]["status"], "released");

    let after_seq = events[4].seq;
    let rest = h
        .service
        .list_events(tenant, Some(after_seq), 100)
        .await
        .expect("events after");
    assert_eq!(rest.len(), 8);
    assert!(rest.iter().all(|event| event.seq > after_seq));
    assert!(
        h.service
            .list_events(tenant_b(), None, 100)
            .await
            .expect("other tenant events")
            .is_empty()
    );

    // Pagination over six bookings with an identical created_at (cursor tie-breaks on id).
    let base_filter = BookingFilter {
        tenant_id: tenant,
        resource_id: None,
        statuses: vec![],
        overlapping: None,
        cursor: None,
        limit: Some(2),
    };
    let mut seen_ids = Vec::new();
    let mut cursor: Option<String> = None;
    let mut page_sizes = Vec::new();
    loop {
        let page = h
            .service
            .list_bookings(BookingFilter {
                cursor: cursor.clone(),
                ..base_filter.clone()
            })
            .await
            .expect("list bookings");
        page_sizes.push(page.items.len());
        seen_ids.extend(page.items.iter().map(|booking| booking.id));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(page_sizes, vec![2, 2, 2]);
    seen_ids.sort();
    let mut expected_ids = vec![b1.id, b2.id, b3.id, b5.id, b6.id, b7.id];
    expected_ids.sort();
    assert_eq!(seen_ids, expected_ids);

    let cancelled = h
        .service
        .list_bookings(BookingFilter {
            statuses: vec![BookingStatus::Cancelled],
            limit: Some(50),
            ..base_filter.clone()
        })
        .await
        .expect("cancelled");
    assert_eq!(cancelled.items.len(), 1);
    assert_eq!(cancelled.items[0].id, b5.id);

    let staff_bookings = h
        .service
        .list_bookings(BookingFilter {
            resource_id: Some(staff.id),
            limit: Some(50),
            ..base_filter.clone()
        })
        .await
        .expect("staff bookings");
    let mut staff_ids: Vec<BookingId> = staff_bookings
        .items
        .iter()
        .map(|booking| booking.id)
        .collect();
    staff_ids.sort();
    let mut expected_staff = vec![b1.id, b2.id, b5.id, b7.id];
    expected_staff.sort();
    assert_eq!(staff_ids, expected_staff);

    let overlapping = h
        .service
        .list_bookings(BookingFilter {
            overlapping: Some(range("2026-07-14T08:00:00Z", "2026-07-14T09:00:00Z")),
            limit: Some(50),
            ..base_filter.clone()
        })
        .await
        .expect("overlapping");
    assert_eq!(overlapping.items.len(), 1);
    assert_eq!(overlapping.items[0].id, b2.id);

    let other_tenant = h
        .service
        .list_bookings(BookingFilter {
            tenant_id: tenant_b(),
            resource_id: None,
            statuses: vec![],
            overlapping: None,
            cursor: None,
            limit: Some(50),
        })
        .await
        .expect("other tenant bookings");
    assert!(other_tenant.items.is_empty());
    assert!(other_tenant.next_cursor.is_none());

    let bad_cursor = h
        .service
        .list_bookings(BookingFilter {
            cursor: Some("not-a-cursor".into()),
            ..base_filter
        })
        .await;
    assert!(matches!(bad_cursor, Err(Error::Validation(_))));
}

// ---------------------------------------------------------------------------------------------
// 8. Rescheduling: atomic swap, capacity release, rollback on failure
// ---------------------------------------------------------------------------------------------

async fn rescheduling_lifecycle<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let h = harness(factory).await;
    let tenant = tenant_a();
    let resource = setup_workshop(&h, tenant, "staff", "Ana", ResourcePolicy::default()).await;

    let booking = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            allow_outside_schedule: false,
            metadata: json!({"customer": "c1"}),
        })
        .await
        .expect("create booking");
    let original_created_at = booking.created_at;

    // Move 07:00-08:00 -> 08:00-09:00.
    let rescheduled = h
        .service
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant,
            booking_id: booking.id,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T08:00:00Z",
                "2026-07-14T09:00:00Z",
            )],
            allow_outside_schedule: false,
        })
        .await
        .expect("reschedule");
    assert_eq!(rescheduled.id, booking.id);
    assert_eq!(rescheduled.status, BookingStatus::Confirmed);
    assert_eq!(rescheduled.created_at, original_created_at);
    assert_eq!(rescheduled.updated_at, ts(NOW));
    assert_eq!(rescheduled.metadata, json!({"customer": "c1"}));
    assert_eq!(rescheduled.allocations.len(), 1);
    assert_eq!(
        rescheduled.allocations[0].starts_at,
        ts("2026-07-14T08:00:00Z")
    );
    assert_eq!(
        rescheduled.allocations[0].ends_at,
        ts("2026-07-14T09:00:00Z")
    );
    assert_eq!(
        h.service
            .get_booking(tenant, booking.id)
            .await
            .expect("get"),
        rescheduled
    );

    // The old slot is free and the new slot is blocked.
    let old_slot_hold = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("old slot released");
    let new_slot = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T08:00:00Z",
                "2026-07-14T09:00:00Z",
            )],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await;
    assert!(matches!(new_slot, Err(Error::InsufficientCapacity(id)) if id == resource.id));

    // Event records the new booking and the previous allocations.
    let events = h
        .service
        .list_events(tenant, None, 100)
        .await
        .expect("events");
    assert_eq!(events.len(), 3, "events: {events:?}");
    assert_eq!(events[0].kind, EventKind::BookingCreated);
    assert_eq!(events[1].kind, EventKind::BookingRescheduled);
    assert_eq!(events[2].kind, EventKind::HoldCreated);
    assert_eq!(events[1].payload["booking"]["id"], json!(booking.id));
    assert_eq!(
        events[1].payload["previous_allocations"][0]["starts_at"],
        "2026-07-14T07:00:00Z"
    );
    assert_eq!(
        events[1].payload["booking"]["allocations"][0]["starts_at"],
        "2026-07-14T08:00:00Z"
    );

    // Occupy 09:00-10:00, then a failed reschedule must leave everything untouched.
    let other = h
        .service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T09:00:00Z",
                "2026-07-14T10:00:00Z",
            )],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("second booking");
    let event_count_before = h
        .service
        .list_events(tenant, None, 100)
        .await
        .unwrap()
        .len();
    let failed = h
        .service
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant,
            booking_id: booking.id,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T09:00:00Z",
                "2026-07-14T10:00:00Z",
            )],
            allow_outside_schedule: false,
        })
        .await;
    assert!(matches!(failed, Err(Error::InsufficientCapacity(id)) if id == resource.id));
    let unchanged = h
        .service
        .get_booking(tenant, booking.id)
        .await
        .expect("get");
    assert_eq!(unchanged, rescheduled, "failed reschedule must be a no-op");
    assert_eq!(
        h.service
            .list_events(tenant, None, 100)
            .await
            .unwrap()
            .len(),
        event_count_before,
        "failed reschedule must not emit events"
    );

    // Outside-schedule new allocations fail validation and keep the old ones.
    let failed_schedule = h
        .service
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant,
            booking_id: booking.id,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T16:00:00Z",
                "2026-07-14T17:00:00Z",
            )],
            allow_outside_schedule: false,
        })
        .await;
    assert!(matches!(failed_schedule, Err(Error::OutsideSchedule(id)) if id == resource.id));
    assert_eq!(
        h.service
            .get_booking(tenant, booking.id)
            .await
            .expect("get"),
        rescheduled
    );

    // Overlapping allocations in the same reschedule request are rejected.
    let overlapping = h
        .service
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant,
            booking_id: booking.id,
            allocations: vec![
                alloc(&resource, "2026-07-14T11:00:00Z", "2026-07-14T12:00:00Z"),
                alloc(&resource, "2026-07-14T11:30:00Z", "2026-07-14T12:30:00Z"),
            ],
            allow_outside_schedule: false,
        })
        .await;
    assert!(matches!(overlapping, Err(Error::OverlappingAllocations(id)) if id == resource.id));

    // Completed bookings cannot be rescheduled.
    let completed = h
        .service
        .complete_booking(tenant, booking.id)
        .await
        .expect("complete");
    assert_eq!(completed.status, BookingStatus::Completed);
    let after_complete = h
        .service
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant,
            booking_id: booking.id,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T11:00:00Z",
                "2026-07-14T12:00:00Z",
            )],
            allow_outside_schedule: false,
        })
        .await;
    assert!(matches!(
        after_complete,
        Err(Error::InvalidTransition {
            from: BookingStatus::Completed,
            to: BookingStatus::Confirmed
        })
    ));

    // Cancelled bookings cannot be rescheduled either.
    h.service
        .cancel_booking(CancelBooking {
            tenant_id: tenant,
            booking_id: other.id,
            reason: None,
        })
        .await
        .expect("cancel other");
    let after_cancel = h
        .service
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant,
            booking_id: other.id,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T11:00:00Z",
                "2026-07-14T12:00:00Z",
            )],
            allow_outside_schedule: false,
        })
        .await;
    assert!(matches!(
        after_cancel,
        Err(Error::InvalidTransition {
            from: BookingStatus::Cancelled,
            to: BookingStatus::Confirmed
        })
    ));
    h.service
        .release_hold(tenant, old_slot_hold.id)
        .await
        .expect("release hold");

    // Unknown booking -> NotFound; cross-tenant -> NotFound.
    let missing = h
        .service
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant,
            booking_id: BookingId::new(),
            allocations: vec![alloc(
                &resource,
                "2026-07-14T11:00:00Z",
                "2026-07-14T12:00:00Z",
            )],
            allow_outside_schedule: false,
        })
        .await;
    assert!(matches!(missing, Err(Error::NotFound)));
    let cross_tenant = h
        .service
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant_b(),
            booking_id: booking.id,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T11:00:00Z",
                "2026-07-14T12:00:00Z",
            )],
            allow_outside_schedule: false,
        })
        .await;
    assert!(matches!(cross_tenant, Err(Error::NotFound)));
}

// ---------------------------------------------------------------------------------------------
// 9. Extension points: QuoteProvider snapshots and deterministic IdGenerator
// ---------------------------------------------------------------------------------------------

struct SequentialIdGenerator {
    counter: AtomicU64,
}

impl SequentialIdGenerator {
    fn new() -> Self {
        Self {
            counter: AtomicU64::new(1),
        }
    }

    fn next(&self) -> String {
        let value = self.counter.fetch_add(1, Ordering::SeqCst);
        format!("00000000-0000-7000-8000-{value:012}")
    }
}

impl IdGenerator for SequentialIdGenerator {
    fn resource_id(&self) -> ResourceId {
        self.next().parse().expect("resource id")
    }

    fn hold_id(&self) -> HoldId {
        self.next().parse().expect("hold id")
    }

    fn booking_id(&self) -> BookingId {
        self.next().parse().expect("booking id")
    }

    fn event_id(&self) -> EventId {
        self.next().parse().expect("event id")
    }
}

#[derive(Default)]
struct TestQuoteProvider {
    calls: AtomicUsize,
}

#[async_trait]
impl QuoteProvider for TestQuoteProvider {
    async fn quote(&self, request: QuoteRequest) -> Result<QuoteSnapshot, Error> {
        if request.metadata.get("reject").and_then(Value::as_bool) == Some(true) {
            return Err(Error::QuoteRejected("rejected by test provider".into()));
        }
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(QuoteSnapshot::new(json!({
            "call": call,
            "reschedule": request.booking_id.is_some(),
            "allocation_count": request.allocations.len(),
            "tenant": request.tenant_id.to_string(),
            "customer": request.metadata.get("customer").cloned().unwrap_or(Value::Null),
        })))
    }
}

async fn quote_provider_and_id_generator<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let store = factory();
    let clock = TestClock::new(ts(NOW));
    let provider = Arc::new(TestQuoteProvider::default());
    let generator = Arc::new(SequentialIdGenerator::new());
    let service = BookingService::new(
        store.clone(),
        Arc::new(clock.clone()),
        ServiceConfig::default(),
    )
    .with_quote_provider(provider.clone())
    .with_id_generator(generator.clone());
    let tenant = tenant_a();

    // 1 -> resource id
    let resource = service
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind: ResourceKind::new("staff").expect("kind"),
            name: "Ana".into(),
            policy: ResourcePolicy::default(),
            metadata: json!({}),
        })
        .await
        .expect("create resource");
    assert_eq!(
        resource.id.to_string(),
        "00000000-0000-7000-8000-000000000001"
    );
    service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: workshop_schedule(resource.id, "Europe/Andorra"),
        })
        .await
        .expect("schedule");

    // 2 -> hold id, 3 -> hold.created event id; provider called once.
    let hold = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({"customer": "c1"}),
        })
        .await
        .expect("hold with quote");
    assert_eq!(hold.id.to_string(), "00000000-0000-7000-8000-000000000002");
    let hold_quote = hold.quote.clone().expect("hold quote snapshot");
    assert_eq!(hold_quote.value()["call"], 1);
    assert_eq!(hold_quote.value()["reschedule"], false);
    assert_eq!(hold_quote.value()["allocation_count"], 1);
    assert_eq!(hold_quote.value()["customer"], "c1");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);

    // Confirm copies the hold snapshot to the booking; ids continue deterministically:
    // 4 -> booking id, 5 -> hold.confirmed event id, 6 -> booking.created event id.
    let held_booking = service
        .confirm_hold(ConfirmHold {
            tenant_id: tenant,
            hold_id: hold.id,
            metadata: json!({"payment": "pi_1"}),
        })
        .await
        .expect("confirm");
    assert_eq!(
        held_booking.id.to_string(),
        "00000000-0000-7000-8000-000000000004"
    );
    assert_eq!(held_booking.quote.as_ref(), Some(&hold_quote));
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        1,
        "confirm must not re-quote"
    );

    // Direct booking: provider called again; 7 -> booking id, 8 -> event id.
    let direct = service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T08:00:00Z",
                "2026-07-14T09:00:00Z",
            )],
            allow_outside_schedule: false,
            metadata: json!({"customer": "c2"}),
        })
        .await
        .expect("direct booking with quote");
    assert_eq!(
        direct.id.to_string(),
        "00000000-0000-7000-8000-000000000007"
    );
    assert_eq!(direct.quote.as_ref().expect("quote").value()["call"], 2);
    assert_eq!(
        direct.quote.as_ref().expect("quote").value()["customer"],
        "c2"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);

    // Reschedule recomputes the snapshot when a provider is configured.
    let rescheduled = service
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant,
            booking_id: held_booking.id,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            allow_outside_schedule: false,
        })
        .await
        .expect("reschedule with quote");
    let rescheduled_quote = rescheduled.quote.clone().expect("rescheduled quote");
    assert_eq!(rescheduled_quote.value()["call"], 3);
    assert_eq!(rescheduled_quote.value()["reschedule"], true);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
    let fetched = service
        .get_booking(tenant, held_booking.id)
        .await
        .expect("get rescheduled");
    assert_eq!(fetched.quote.as_ref(), Some(&rescheduled_quote));

    // Provider rejection aborts the hold: no allocation, no event, call counted.
    let events_before = service
        .list_events(tenant, None, 100)
        .await
        .expect("events")
        .len();
    let rejected = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T09:00:00Z",
                "2026-07-14T10:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({"reject": true}),
        })
        .await;
    assert!(
        matches!(rejected, Err(Error::QuoteRejected(message)) if message == "rejected by test provider")
    );
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        3,
        "rejected quote is not counted as a quote"
    );
    assert_eq!(
        service
            .list_events(tenant, None, 100)
            .await
            .expect("events")
            .len(),
        events_before
    );
    let after_rejection = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T09:00:00Z",
                "2026-07-14T10:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({"customer": "ok"}),
        })
        .await
        .expect("slot remains free after rejected quote");
    assert_eq!(
        after_rejection.quote.as_ref().expect("quote").value()["call"],
        4
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 4);

    // Without a provider, new holds/bookings have no quote and reschedule preserves an existing one.
    let plain = BookingService::new(store, Arc::new(clock), ServiceConfig::default());
    let plain_hold = plain
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T11:00:00Z",
                "2026-07-14T12:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("plain hold");
    assert!(plain_hold.quote.is_none());
    let preserved = plain
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant,
            booking_id: held_booking.id,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            allow_outside_schedule: false,
        })
        .await
        .expect("plain reschedule");
    assert_eq!(preserved.quote.as_ref(), Some(&rescheduled_quote));
}

// ---------------------------------------------------------------------------------------------
// 10. Concurrency: never overbook the last unit
// ---------------------------------------------------------------------------------------------

async fn concurrency_no_overbooking<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let h = harness(factory).await;
    let tenant = tenant_a();

    // Exclusive resource: 10 parallel attempts, exactly 1 must win.
    let exclusive = setup_workshop(&h, tenant, "staff", "Ana", ResourcePolicy::default()).await;
    let mut handles = Vec::new();
    for index in 0..10 {
        let store = h.store.clone();
        let clock = h.clock.clone();
        let resource_id = exclusive.id;
        handles.push(tokio::spawn(async move {
            let service = BookingService::new(store, Arc::new(clock), ServiceConfig::default());
            service
                .create_hold(CreateHold {
                    tenant_id: tenant,
                    allocations: vec![AllocationRequest {
                        resource_id,
                        during: range("2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z"),
                        units: units(1),
                    }],
                    ttl: None,
                    allow_outside_schedule: false,
                    metadata: json!({ "attempt": index }),
                })
                .await
        }));
    }
    let mut successes: Vec<Hold> = Vec::new();
    let mut conflicts = 0usize;
    for handle in handles {
        match handle.await.expect("task panicked") {
            Ok(hold) => successes.push(hold),
            Err(Error::InsufficientCapacity(id)) => {
                assert_eq!(id, exclusive.id);
                conflicts += 1;
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert_eq!(successes.len(), 1, "exactly one hold may win");
    assert_eq!(conflicts, 9);

    // Confirming the winner keeps the capacity occupied.
    let confirmed = h
        .service
        .confirm_hold(ConfirmHold {
            tenant_id: tenant,
            hold_id: successes[0].id,
            metadata: json!({}),
        })
        .await;
    // Two winners cannot exist, but the winner should confirm (the hold ttl is 15 min from NOW).
    let confirmed = confirmed.expect("winner confirms");
    assert_eq!(confirmed.status, BookingStatus::Confirmed);
    assert!(matches!(
        h.service
            .create_hold(CreateHold {
                tenant_id: tenant,
                allocations: vec![alloc(
                    &exclusive,
                    "2026-07-14T07:00:00Z",
                    "2026-07-14T08:00:00Z"
                )],
                ttl: None,
                allow_outside_schedule: false,
                metadata: json!({}),
            })
            .await,
        Err(Error::InsufficientCapacity(_))
    ));

    // Capacity pool of 2: 10 parallel attempts, exactly 2 must win.
    let pool = setup_workshop(
        &h,
        tenant,
        "table_4",
        "Tables for 4",
        ResourcePolicy {
            capacity: units(2),
            ..ResourcePolicy::default()
        },
    )
    .await;
    let mut handles = Vec::new();
    for index in 0..10 {
        let store = h.store.clone();
        let clock = h.clock.clone();
        let resource_id = pool.id;
        handles.push(tokio::spawn(async move {
            let service = BookingService::new(store, Arc::new(clock), ServiceConfig::default());
            service
                .create_hold(CreateHold {
                    tenant_id: tenant,
                    allocations: vec![AllocationRequest {
                        resource_id,
                        during: range("2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z"),
                        units: units(1),
                    }],
                    ttl: None,
                    allow_outside_schedule: false,
                    metadata: json!({ "attempt": index }),
                })
                .await
        }));
    }
    let mut ok = 0usize;
    let mut insufficient = 0usize;
    for handle in handles {
        match handle.await.expect("task panicked") {
            Ok(_) => ok += 1,
            Err(Error::InsufficientCapacity(id)) if id == pool.id => insufficient += 1,
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert_eq!(ok, 2, "exactly two holds may win the two pool units");
    assert_eq!(insufficient, 8);
}

/// Races between state transitions on the same hold/booking plus expiry vs re-booking.
///
/// Stores must serialize or lock these transitions so that exactly one conflicting outcome wins
/// and no allocation rows leak.
async fn concurrency_transitions<S, F>(factory: &F)
where
    S: Store + Clone + 'static,
    F: Fn() -> S,
{
    let h = harness(factory).await;
    let tenant = tenant_a();

    // 1. Two concurrent confirmations of the same hold: exactly one booking is created.
    let resource = setup_workshop(
        &h,
        tenant,
        "staff",
        "Confirm race",
        ResourcePolicy::default(),
    )
    .await;
    let hold = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("hold for confirm race");
    let mut handles = Vec::new();
    for _ in 0..2 {
        let store = h.store.clone();
        let clock = h.clock.clone();
        let hold_id = hold.id;
        handles.push(tokio::spawn(async move {
            BookingService::new(store, Arc::new(clock), ServiceConfig::default())
                .confirm_hold(ConfirmHold {
                    tenant_id: tenant,
                    hold_id,
                    metadata: json!({}),
                })
                .await
        }));
    }
    let mut confirmed = 0usize;
    let mut not_active = 0usize;
    for handle in handles {
        match handle.await.expect("confirm task panicked") {
            Ok(_) => confirmed += 1,
            Err(Error::HoldNotActive) => not_active += 1,
            Err(other) => panic!("unexpected confirm race error: {other:?}"),
        }
    }
    assert_eq!(confirmed, 1, "exactly one confirm may win");
    assert_eq!(not_active, 1, "the losing confirm must see HoldNotActive");
    assert!(
        matches!(
            h.service
                .create_hold(CreateHold {
                    tenant_id: tenant,
                    allocations: vec![alloc(
                        &resource,
                        "2026-07-14T07:00:00Z",
                        "2026-07-14T08:00:00Z"
                    )],
                    ttl: None,
                    allow_outside_schedule: false,
                    metadata: json!({}),
                })
                .await,
            Err(Error::InsufficientCapacity(_))
        ),
        "the confirmed booking keeps the capacity occupied"
    );

    // 2. Concurrent confirm vs release on the same hold: exactly one wins.
    let resource = setup_workshop(
        &h,
        tenant,
        "staff",
        "Release race",
        ResourcePolicy::default(),
    )
    .await;
    let hold = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("hold for release race");
    let confirm = {
        let store = h.store.clone();
        let clock = h.clock.clone();
        let hold_id = hold.id;
        tokio::spawn(async move {
            BookingService::new(store, Arc::new(clock), ServiceConfig::default())
                .confirm_hold(ConfirmHold {
                    tenant_id: tenant,
                    hold_id,
                    metadata: json!({}),
                })
                .await
        })
    };
    let release = {
        let store = h.store.clone();
        let clock = h.clock.clone();
        let hold_id = hold.id;
        tokio::spawn(async move {
            BookingService::new(store, Arc::new(clock), ServiceConfig::default())
                .release_hold(tenant, hold_id)
                .await
        })
    };
    let confirm_result = confirm.await.expect("confirm task panicked");
    let release_result = release.await.expect("release task panicked");
    match (confirm_result, release_result) {
        (Ok(_), Err(Error::HoldNotActive)) => {
            assert!(
                matches!(
                    h.service
                        .create_hold(CreateHold {
                            tenant_id: tenant,
                            allocations: vec![alloc(
                                &resource,
                                "2026-07-14T07:00:00Z",
                                "2026-07-14T08:00:00Z"
                            )],
                            ttl: None,
                            allow_outside_schedule: false,
                            metadata: json!({}),
                        })
                        .await,
                    Err(Error::InsufficientCapacity(_))
                ),
                "confirm won, so capacity stays occupied"
            );
        }
        (Err(Error::HoldNotActive), Ok(released)) => {
            assert_eq!(released.status, HoldStatus::Released);
            let rebooked = h
                .service
                .create_hold(CreateHold {
                    tenant_id: tenant,
                    allocations: vec![alloc(
                        &resource,
                        "2026-07-14T07:00:00Z",
                        "2026-07-14T08:00:00Z",
                    )],
                    ttl: None,
                    allow_outside_schedule: false,
                    metadata: json!({}),
                })
                .await
                .expect("released hold frees capacity");
            h.service
                .release_hold(tenant, rebooked.id)
                .await
                .expect("release rebooked hold");
        }
        (confirm, release) => {
            panic!("confirm and release cannot both win: confirm={confirm:?}, release={release:?}")
        }
    }

    // 3. Concurrent reschedule vs cancel on the same confirmed booking.
    let resource = setup_workshop(
        &h,
        tenant,
        "staff",
        "Cancel race",
        ResourcePolicy::default(),
    )
    .await;
    let hold = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("hold for cancel race");
    let booking = h
        .service
        .confirm_hold(ConfirmHold {
            tenant_id: tenant,
            hold_id: hold.id,
            metadata: json!({}),
        })
        .await
        .expect("confirm before cancel race");
    let reschedule = {
        let store = h.store.clone();
        let clock = h.clock.clone();
        let booking_id = booking.id;
        let resource_id = resource.id;
        tokio::spawn(async move {
            BookingService::new(store, Arc::new(clock), ServiceConfig::default())
                .reschedule_booking(RescheduleBooking {
                    tenant_id: tenant,
                    booking_id,
                    allocations: vec![AllocationRequest {
                        resource_id,
                        during: range("2026-07-14T08:00:00Z", "2026-07-14T09:00:00Z"),
                        units: units(1),
                    }],
                    allow_outside_schedule: false,
                })
                .await
        })
    };
    let cancel = {
        let store = h.store.clone();
        let clock = h.clock.clone();
        let booking_id = booking.id;
        tokio::spawn(async move {
            BookingService::new(store, Arc::new(clock), ServiceConfig::default())
                .cancel_booking(CancelBooking {
                    tenant_id: tenant,
                    booking_id,
                    reason: Some("race with reschedule".into()),
                })
                .await
        })
    };
    let reschedule_result = reschedule.await.expect("reschedule task panicked");
    let cancel_result = cancel.await.expect("cancel task panicked");
    let cancelled = cancel_result.expect("cancel succeeds or is idempotent");
    assert_eq!(cancelled.status, BookingStatus::Cancelled);
    match reschedule_result {
        Ok(rescheduled) => assert_eq!(rescheduled.status, BookingStatus::Confirmed),
        Err(Error::InvalidTransition {
            from: BookingStatus::Cancelled,
            ..
        }) => {}
        Err(other) => panic!("unexpected reschedule race error: {other:?}"),
    }
    let final_booking = h
        .service
        .get_booking(tenant, booking.id)
        .await
        .expect("read booking");
    assert_eq!(final_booking.status, BookingStatus::Cancelled);
    // Both the original and the rescheduled intervals are free after the cancellation.
    let first_slot = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("original slot is free after cancel");
    let second_slot = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T08:00:00Z",
                "2026-07-14T09:00:00Z",
            )],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("rescheduled slot is free after cancel");
    h.service
        .release_hold(tenant, first_slot.id)
        .await
        .expect("release first slot");
    h.service
        .release_hold(tenant, second_slot.id)
        .await
        .expect("release second slot");

    // 4. Expired hold: concurrent confirm fails with HoldExpired while a new hold reuses the slot.
    let resource = setup_workshop(
        &h,
        tenant,
        "staff",
        "Expiry race",
        ResourcePolicy::default(),
    )
    .await;
    let expiring = h
        .service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![alloc(
                &resource,
                "2026-07-14T07:00:00Z",
                "2026-07-14T08:00:00Z",
            )],
            ttl: Some(Duration::from_secs(10 * 60)),
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await
        .expect("expiring hold");
    h.clock.advance(Duration::from_secs(11 * 60));
    let confirm = {
        let store = h.store.clone();
        let clock = h.clock.clone();
        let hold_id = expiring.id;
        tokio::spawn(async move {
            BookingService::new(store, Arc::new(clock), ServiceConfig::default())
                .confirm_hold(ConfirmHold {
                    tenant_id: tenant,
                    hold_id,
                    metadata: json!({}),
                })
                .await
        })
    };
    let rebook = {
        let store = h.store.clone();
        let clock = h.clock.clone();
        let resource_id = resource.id;
        tokio::spawn(async move {
            BookingService::new(store, Arc::new(clock), ServiceConfig::default())
                .create_hold(CreateHold {
                    tenant_id: tenant,
                    allocations: vec![AllocationRequest {
                        resource_id,
                        during: range("2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z"),
                        units: units(1),
                    }],
                    ttl: None,
                    allow_outside_schedule: false,
                    metadata: json!({}),
                })
                .await
        })
    };
    let confirm_result = confirm.await.expect("confirm task panicked");
    let rebook_result = rebook.await.expect("rebook task panicked");
    assert!(
        matches!(confirm_result, Err(Error::HoldExpired)),
        "expired hold cannot be confirmed: {confirm_result:?}"
    );
    let rebooked = rebook_result.expect("expired hold must not block the slot");
    assert_eq!(rebooked.status, HoldStatus::Active);
}
