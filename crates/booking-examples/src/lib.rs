//! Runnable vertical examples for `booking-kit`.
//!
//! Each vertical maps a real business onto the same generic kernel (`booking-core` + SQLite) and
//! returns a deterministic, human-readable report. The reports are also reproduced in
//! `docs/07-verticals.md`, so these functions double as executable documentation.

use async_trait::async_trait;
use booking_core::{
    AllocationRequest, AvailabilityQuery, BookingService, Clock, CreateBooking, CreateHold,
    CreateResource, Error, EventId, EventKind, HoldId, IdGenerator, QuoteProvider, QuoteRequest,
    QuoteSnapshot, RescheduleBooking, ResourceId, ResourcePolicy, Schedule, ScheduleException,
    ServiceConfig, SetSchedule, SlotQuery, TenantId, TimeRange, Timestamp, Weekday, WeeklyWindow,
};
use booking_store_sqlite::SqliteStore;
use jiff::civil;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tempfile::TempDir;

/// Fixed "now" used by every example: Tuesday 2026-07-14 08:00 in Europe/Andorra (06:00 UTC).
pub const NOW: &str = "2026-07-14T06:00:00Z";

const TZ: &str = "Europe/Andorra";

/// Stable tenant shared by the examples.
fn tenant() -> TenantId {
    "0a000000-0000-7000-8000-000000000001"
        .parse()
        .expect("valid tenant id")
}

fn units(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).expect("units must be non-zero")
}

fn timestamp(value: &str) -> Timestamp {
    value.parse().expect("valid RFC 3339 timestamp")
}

/// Builds an instant from a civil date/time in the example time zone (`Europe/Andorra`).
fn local(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> Timestamp {
    civil::date(year, month, day)
        .at(hour, minute, 0, 0)
        .in_tz(TZ)
        .expect("valid local datetime")
        .timestamp()
}

/// Formats an instant as `HH:MMZ` (UTC) for compact, deterministic report lines.
fn hm(ts: Timestamp) -> String {
    let dt = TimeZone::UTC.to_datetime(ts);
    format!("{:02}:{:02}Z", dt.hour(), dt.minute())
}

/// Fixed clock so every example is deterministic.
struct FixedClock {
    now: Timestamp,
}

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        self.now
    }
}

/// Deterministic sequential identifiers (`00000000-0000-7000-8000-000000000001`, ...).
struct SequentialIds {
    counter: AtomicU64,
}

impl SequentialIds {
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

impl IdGenerator for SequentialIds {
    fn resource_id(&self) -> ResourceId {
        self.next().parse().expect("resource id")
    }

    fn hold_id(&self) -> HoldId {
        self.next().parse().expect("hold id")
    }

    fn booking_id(&self) -> booking_core::BookingId {
        self.next().parse().expect("booking id")
    }

    fn event_id(&self) -> EventId {
        self.next().parse().expect("event id")
    }
}

// ---------------------------------------------------------------------------------------------
// Example QuoteProviders (product-side pricing adapters)
// ---------------------------------------------------------------------------------------------

/// Hotel pricing: nights x nightly rate + tax, taken from request metadata.
struct HotelQuoteProvider;

#[async_trait]
impl QuoteProvider for HotelQuoteProvider {
    async fn quote(&self, request: QuoteRequest) -> Result<QuoteSnapshot, Error> {
        let nights = request
            .metadata
            .get("nights")
            .and_then(Value::as_u64)
            .ok_or_else(|| Error::QuoteRejected("hotel metadata needs integer 'nights'".into()))?;
        let nightly_cents = request
            .metadata
            .get("nightly_cents")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                Error::QuoteRejected("hotel metadata needs integer 'nightly_cents'".into())
            })?;
        let tax_bps = request
            .metadata
            .get("tax_bps")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let subtotal_cents = nights
            .checked_mul(nightly_cents)
            .ok_or_else(|| Error::QuoteRejected("price overflow".into()))?;
        let tax_cents = subtotal_cents
            .checked_mul(tax_bps)
            .ok_or_else(|| Error::QuoteRejected("tax overflow".into()))?
            / 10_000;
        Ok(QuoteSnapshot::new(json!({
            "currency": "EUR",
            "nights": nights,
            "nightly_cents": nightly_cents,
            "subtotal_cents": subtotal_cents,
            "tax_bps": tax_bps,
            "tax_cents": tax_cents,
            "total_cents": subtotal_cents + tax_cents,
            "rescheduled": request.booking_id.is_some(),
        })))
    }
}

/// Salon pricing: service base price plus an optional long-hair surcharge.
struct SalonQuoteProvider;

#[async_trait]
impl QuoteProvider for SalonQuoteProvider {
    async fn quote(&self, request: QuoteRequest) -> Result<QuoteSnapshot, Error> {
        let service = request
            .metadata
            .get("service")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::QuoteRejected("salon metadata needs string 'service'".into()))?;
        let base_cents = request
            .metadata
            .get("base_cents")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                Error::QuoteRejected("salon metadata needs integer 'base_cents'".into())
            })?;
        let surcharge_cents =
            if request.metadata.get("long_hair").and_then(Value::as_bool) == Some(true) {
                1_000
            } else {
                0
            };
        Ok(QuoteSnapshot::new(json!({
            "currency": "EUR",
            "service": service,
            "base_cents": base_cents,
            "long_hair_surcharge_cents": surcharge_cents,
            "total_cents": base_cents + surcharge_cents,
            "rescheduled": request.booking_id.is_some(),
        })))
    }
}

// ---------------------------------------------------------------------------------------------
// Public API of the examples crate
// ---------------------------------------------------------------------------------------------

/// The five example verticals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vertical {
    Hotel,
    Salon,
    Restaurant,
    Court,
    Rental,
}

impl Vertical {
    pub const ALL: [Vertical; 5] = [
        Vertical::Hotel,
        Vertical::Salon,
        Vertical::Restaurant,
        Vertical::Court,
        Vertical::Rental,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Vertical::Hotel => "hotel",
            Vertical::Salon => "salon",
            Vertical::Restaurant => "restaurant",
            Vertical::Court => "court",
            Vertical::Rental => "rental",
        }
    }
}

impl fmt::Display for Vertical {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Vertical {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "hotel" => Ok(Vertical::Hotel),
            "salon" => Ok(Vertical::Salon),
            "restaurant" => Ok(Vertical::Restaurant),
            "court" => Ok(Vertical::Court),
            "rental" => Ok(Vertical::Rental),
            other => Err(format!(
                "unknown vertical '{other}' (expected hotel, salon, restaurant, court or rental)"
            )),
        }
    }
}

/// Deterministic, printable result of one example scenario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub vertical: Vertical,
    pub title: &'static str,
    pub steps: Vec<String>,
}

impl Report {
    fn new(vertical: Vertical, title: &'static str) -> Self {
        Self {
            vertical,
            title,
            steps: Vec::new(),
        }
    }

    fn step(&mut self, line: impl Into<String>) {
        self.steps.push(line.into());
    }

    /// Full printable rendering (title followed by numbered steps).
    pub fn render(&self) -> String {
        let mut out = format!("== {}: {} ==\n", self.vertical.name(), self.title);
        for (index, step) in self.steps.iter().enumerate() {
            out.push_str(&format!("{}. {step}\n", index + 1));
        }
        out
    }
}

/// Runs one vertical example against a fresh temporary SQLite database.
pub async fn run(vertical: Vertical) -> Result<Report, Box<dyn std::error::Error>> {
    match vertical {
        Vertical::Hotel => hotel().await,
        Vertical::Salon => salon().await,
        Vertical::Restaurant => restaurant().await,
        Vertical::Court => court().await,
        Vertical::Rental => rental().await,
    }
}

async fn sqlite_service(
    provider: Option<Arc<dyn QuoteProvider>>,
) -> Result<(TempDir, BookingService<SqliteStore>), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = SqliteStore::connect(dir.path().join("booking.sqlite")).await?;
    let clock: Arc<dyn Clock> = Arc::new(FixedClock {
        now: timestamp(NOW),
    });
    let ids: Arc<dyn IdGenerator> = Arc::new(SequentialIds::new());
    let mut service =
        BookingService::new(store, clock, ServiceConfig::default()).with_id_generator(ids);
    if let Some(provider) = provider {
        service = service.with_quote_provider(provider);
    }
    Ok((dir, service))
}

fn window(weekday: Weekday, start: (i8, i8), end: (i8, i8)) -> WeeklyWindow {
    WeeklyWindow {
        weekday,
        start: civil::time(start.0, start.1, 0, 0),
        end: civil::time(end.0, end.1, 0, 0),
    }
}

fn policy(capacity: u32) -> ResourcePolicy {
    ResourcePolicy {
        capacity: units(capacity),
        ..ResourcePolicy::default()
    }
}

fn allocation(
    resource_id: ResourceId,
    start: Timestamp,
    end: Timestamp,
    count: u32,
) -> AllocationRequest {
    AllocationRequest {
        resource_id,
        during: TimeRange::new(start, end).expect("valid range"),
        units: units(count),
    }
}

fn quote_json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("serializable")
}

fn reason_label(reason: Option<booking_core::UnavailableReason>) -> &'static str {
    use booking_core::UnavailableReason::*;
    match reason {
        None => "none",
        Some(ScheduleMissing) => "schedule_missing",
        Some(ResourceInactive) => "resource_inactive",
        Some(OutsideSchedule) => "outside_schedule",
        Some(DurationNotAllowed) => "duration_not_allowed",
        Some(AdvanceViolation) => "advance_violation",
        Some(InsufficientCapacity) => "insufficient_capacity",
        _ => "unknown",
    }
}

fn hold_status_label(status: booking_core::HoldStatus) -> &'static str {
    match status {
        booking_core::HoldStatus::Active => "active",
        booking_core::HoldStatus::Confirmed => "confirmed",
        booking_core::HoldStatus::Released => "released",
        booking_core::HoldStatus::Expired => "expired",
        _ => "unknown",
    }
}

// ---------------------------------------------------------------------------------------------
// Hotel
// ---------------------------------------------------------------------------------------------

async fn hotel() -> Result<Report, Box<dyn std::error::Error>> {
    let mut report = Report::new(
        Vertical::Hotel,
        "room type pool, stay-length availability and a quote snapshot",
    );
    let (_dir, service) = sqlite_service(Some(Arc::new(HotelQuoteProvider))).await?;
    let tenant = tenant();

    let room = service
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind: booking_core::ResourceKind::new("room_type")?,
            name: "Double Room".into(),
            policy: policy(4),
            metadata: json!({"beds": 2, "view": "courtyard"}),
        })
        .await?;
    service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: Schedule {
                resource_id: room.id,
                timezone: TZ.into(),
                windows: Weekday::ALL
                    .iter()
                    .map(|weekday| window(*weekday, (0, 0), (0, 0)))
                    .collect(),
                exceptions: vec![ScheduleException {
                    local_date: civil::date(2026, 8, 20),
                    closed: true,
                    windows: Vec::new(),
                }],
            },
        })
        .await?;
    report.step(
        "resource 'Double Room' (kind room_type, capacity 4, 24/7 in Europe/Andorra, closed 2026-08-20 for maintenance)",
    );

    let stay = TimeRange::new(local(2026, 8, 10, 15, 0), local(2026, 8, 12, 12, 0))?;
    let blocked_by_closure = TimeRange::new(local(2026, 8, 19, 15, 0), local(2026, 8, 21, 12, 0))?;
    let checks = service
        .check_availability(
            tenant,
            vec![
                AvailabilityQuery {
                    resource_id: room.id,
                    during: stay,
                    units: units(3),
                },
                AvailabilityQuery {
                    resource_id: room.id,
                    during: blocked_by_closure,
                    units: units(1),
                },
            ],
        )
        .await?;
    report.step(format!(
        "batch check {} -> available={} remaining_units={}",
        stay.start, checks[0].available, checks[0].remaining_units
    ));
    report.step(format!(
        "batch check {} / {} crosses the closed date -> available={} reason={}",
        blocked_by_closure.start,
        blocked_by_closure.end,
        checks[1].available,
        reason_label(checks[1].reason)
    ));

    let hold = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![allocation(room.id, stay.start, stay.end, 3)],
            ttl: Some(Duration::from_secs(15 * 60)),
            allow_outside_schedule: false,
            metadata: json!({
                "nights": 2,
                "nightly_cents": 12_000,
                "tax_bps": 450,
                "guest": "Ada"
            }),
        })
        .await?;
    report.step(format!(
        "hold {} (3 of 4 units, expires {}): quote={}",
        hold.id,
        hold.expires_at,
        quote_json(hold.quote.as_ref().expect("hotel quote"))
    ));

    let booking = service
        .confirm_hold(booking_core::ConfirmHold {
            tenant_id: tenant,
            hold_id: hold.id,
            metadata: json!({"channel": "direct"}),
        })
        .await?;
    report.step(format!(
        "booking {} confirmed from hold; quote copied: total_cents={}",
        booking.id,
        booking.quote.as_ref().expect("booking quote").value()["total_cents"]
    ));

    let too_many = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![allocation(room.id, stay.start, stay.end, 2)],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({"nights": 2, "nightly_cents": 10_500, "tax_bps": 450, "guest": "Grace"}),
        })
        .await;
    let too_many_label = match &too_many {
        Err(Error::InsufficientCapacity(_)) => "insufficient_capacity",
        _ => "unexpected error",
    };
    report.step(format!(
        "hold for 2 more units rejected: {too_many_label} (3 of 4 units already booked)"
    ));

    let second_hold = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![allocation(room.id, stay.start, stay.end, 1)],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({"nights": 2, "nightly_cents": 10_500, "tax_bps": 450, "guest": "Grace"}),
        })
        .await?;
    let second_booking = service
        .confirm_hold(booking_core::ConfirmHold {
            tenant_id: tenant,
            hold_id: second_hold.id,
            metadata: json!({"channel": "direct"}),
        })
        .await?;
    report.step(format!(
        "last unit held and booking {} confirmed; second quote total_cents={}",
        second_booking.id,
        second_booking.quote.as_ref().expect("quote").value()["total_cents"]
    ));

    let full = service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: room.id,
                during: stay,
                units: units(1),
            }],
        )
        .await?;
    report.step(format!(
        "availability with 4/4 units booked -> available={} remaining_units={} reason={}",
        full[0].available,
        full[0].remaining_units,
        reason_label(full[0].reason)
    ));

    let cancelled = service
        .cancel_booking(booking_core::CancelBooking {
            tenant_id: tenant,
            booking_id: booking.id,
            reason: Some("guest changed plans".into()),
        })
        .await?;
    let freed = service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: room.id,
                during: stay,
                units: units(3),
            }],
        )
        .await?;
    report.step(format!(
        "booking {} cancelled ({}); availability -> available={} remaining_units={}",
        cancelled.id,
        cancelled.cancel_reason.as_deref().unwrap_or(""),
        freed[0].available,
        freed[0].remaining_units
    ));

    let events = service.list_events(tenant, None, 100).await?;
    report.step(format!(
        "events: {}",
        events
            .iter()
            .map(|event| match event.kind {
                EventKind::HoldCreated => "hold.created",
                EventKind::HoldReleased => "hold.released",
                EventKind::HoldConfirmed => "hold.confirmed",
                EventKind::BookingCreated => "booking.created",
                EventKind::BookingCancelled => "booking.cancelled",
                EventKind::BookingCompleted => "booking.completed",
                EventKind::BookingNoShow => "booking.no_show",
                EventKind::BookingRescheduled => "booking.rescheduled",
                _ => "unknown",
            })
            .collect::<Vec<_>>()
            .join(", ")
    ));
    report.step(
        "product side: rate plans, tourist tax filing, room assignment, folios and OTA/channel sync stay outside the kernel; the QuoteProvider snapshot is where the product stores its price breakdown",
    );
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// Salon
// ---------------------------------------------------------------------------------------------

async fn salon() -> Result<Report, Box<dyn std::error::Error>> {
    let mut report = Report::new(
        Vertical::Salon,
        "staff calendar, slot search, buffers, reschedule and quote snapshot",
    );
    let (_dir, service) = sqlite_service(Some(Arc::new(SalonQuoteProvider))).await?;
    let tenant = tenant();

    let staff = service
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind: booking_core::ResourceKind::new("staff")?,
            name: "Ana".into(),
            policy: ResourcePolicy {
                capacity: units(1),
                buffer_before: Duration::ZERO,
                buffer_after: Duration::from_secs(10 * 60),
                min_duration: Some(Duration::from_secs(30 * 60)),
                max_duration: Some(Duration::from_secs(120 * 60)),
                min_advance: Some(Duration::from_secs(60 * 60)),
                max_advance: None,
            },
            metadata: json!({"chair": 2}),
        })
        .await?;
    service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: Schedule {
                resource_id: staff.id,
                timezone: TZ.into(),
                windows: Weekday::ALL[..5]
                    .iter()
                    .map(|weekday| window(*weekday, (9, 0), (17, 0)))
                    .collect(),
                exceptions: Vec::new(),
            },
        })
        .await?;
    report.step(
        "resource 'Ana' (kind staff, capacity 1, Mon-Fri 09:00-17:00 Europe/Andorra, buffer_after=10m, duration 30..120m, min_advance=60m)",
    );

    let day_start = local(2026, 7, 14, 9, 0);
    let day_end = local(2026, 7, 14, 12, 0);
    let query = SlotQuery {
        tenant_id: tenant,
        resource_ids: vec![staff.id],
        from: day_start,
        to: day_end,
        duration: Duration::from_secs(45 * 60),
        step: Duration::from_secs(15 * 60),
        units: units(1),
        limit: Some(20),
    };
    let slots = service.find_slots(query.clone()).await?;
    report.step(format!(
        "find_slots 45m every 15m between 09:00 and 12:00 local: {} ({} slots)",
        slots
            .iter()
            .map(|slot| hm(slot.start))
            .collect::<Vec<_>>()
            .join(", "),
        slots.len()
    ));

    let appointment = TimeRange::new(local(2026, 7, 14, 9, 0), local(2026, 7, 14, 9, 45))?;
    let hold = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![allocation(staff.id, appointment.start, appointment.end, 1)],
            ttl: Some(Duration::from_secs(15 * 60)),
            allow_outside_schedule: false,
            metadata: json!({
                "service": "cut+wash",
                "base_cents": 2_500,
                "long_hair": true,
                "customer": "Mia"
            }),
        })
        .await?;
    report.step(format!(
        "hold {} (15m TTL): quote={}",
        hold.id,
        quote_json(hold.quote.as_ref().expect("salon quote"))
    ));

    let booking = service
        .confirm_hold(booking_core::ConfirmHold {
            tenant_id: tenant,
            hold_id: hold.id,
            metadata: json!({
                "service": "cut+wash",
                "base_cents": 2_500,
                "long_hair": true,
                "customer": "Mia",
                "channel": "pwa"
            }),
        })
        .await?;
    report.step(format!(
        "booking {} confirmed (09:00-09:45 local); quote copied from the hold (booking metadata keeps the pricing fields for future re-quotes)",
        booking.id
    ));

    let after_booking = service.find_slots(query).await?;
    report.step(format!(
        "next available starts after booking + 10m buffer: {} ({} slots); 07:00Z-07:45Z are blocked (appointment plus cleanup)",
        after_booking
            .iter()
            .map(|slot| hm(slot.start))
            .collect::<Vec<_>>()
            .join(", "),
        after_booking.len()
    ));

    let moved = TimeRange::new(local(2026, 7, 14, 10, 15), local(2026, 7, 14, 11, 0))?;
    let rescheduled = service
        .reschedule_booking(RescheduleBooking {
            tenant_id: tenant,
            booking_id: booking.id,
            allocations: vec![allocation(staff.id, moved.start, moved.end, 1)],
            allow_outside_schedule: false,
        })
        .await?;
    report.step(format!(
        "rescheduled booking {} to 10:15-11:00 local; same id, quote recomputed: {}",
        rescheduled.id,
        quote_json(rescheduled.quote.as_ref().expect("salon quote"))
    ));

    let events = service.list_events(tenant, None, 100).await?;
    report.step(format!(
        "events: {}",
        events
            .iter()
            .map(|event| match event.kind {
                EventKind::HoldCreated => "hold.created",
                EventKind::HoldReleased => "hold.released",
                EventKind::HoldConfirmed => "hold.confirmed",
                EventKind::BookingCreated => "booking.created",
                EventKind::BookingCancelled => "booking.cancelled",
                EventKind::BookingCompleted => "booking.completed",
                EventKind::BookingNoShow => "booking.no_show",
                EventKind::BookingRescheduled => "booking.rescheduled",
                _ => "unknown",
            })
            .collect::<Vec<_>>()
            .join(", ")
    ));
    report.step(
        "product side: service catalogue, variants and combos, staff skills, deposits/no-show rules, Web Push reminders and invoicing stay in the product",
    );
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// Restaurant
// ---------------------------------------------------------------------------------------------

async fn restaurant() -> Result<Report, Box<dyn std::error::Error>> {
    let mut report = Report::new(
        Vertical::Restaurant,
        "table capacity pool, lunch/dinner windows and turns",
    );
    let (_dir, service) = sqlite_service(None).await?;
    let tenant = tenant();

    let tables = service
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind: booking_core::ResourceKind::new("table_4")?,
            name: "Tables for 4".into(),
            policy: ResourcePolicy {
                capacity: units(3),
                buffer_after: Duration::from_secs(15 * 60),
                ..ResourcePolicy::default()
            },
            metadata: json!({"seats": 4}),
        })
        .await?;
    let mut windows = Vec::new();
    for weekday in Weekday::ALL {
        windows.push(window(weekday, (13, 0), (15, 30)));
        windows.push(window(weekday, (20, 0), (23, 0)));
    }
    service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: Schedule {
                resource_id: tables.id,
                timezone: TZ.into(),
                windows,
                exceptions: Vec::new(),
            },
        })
        .await?;
    report.step(
        "resource pool 'Tables for 4' (kind table_4, capacity 3, daily lunch 13:00-15:30 and dinner 20:00-23:00 Europe/Andorra, buffer_after=15m)",
    );

    let dinner_slots = service
        .find_slots(SlotQuery {
            tenant_id: tenant,
            resource_ids: vec![tables.id],
            from: local(2026, 7, 14, 20, 0),
            to: local(2026, 7, 14, 23, 0),
            duration: Duration::from_secs(90 * 60),
            step: Duration::from_secs(15 * 60),
            units: units(1),
            limit: Some(20),
        })
        .await?;
    report.step(format!(
        "find_slots dinner turns of 90m every 15m: {} ({} slots)",
        dinner_slots
            .iter()
            .map(|slot| hm(slot.start))
            .collect::<Vec<_>>()
            .join(", "),
        dinner_slots.len()
    ));

    let outside = service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: tables.id,
                during: TimeRange::new(local(2026, 7, 14, 17, 0), local(2026, 7, 14, 18, 30))?,
                units: units(1),
            }],
        )
        .await?;
    report.step(format!(
        "check 17:00-18:30 local (between services) -> available={} reason={}",
        outside[0].available,
        reason_label(outside[0].reason)
    ));

    let turn = TimeRange::new(local(2026, 7, 14, 20, 0), local(2026, 7, 14, 21, 30))?;
    let hold = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![allocation(tables.id, turn.start, turn.end, 1)],
            ttl: Some(Duration::from_secs(15 * 60)),
            allow_outside_schedule: false,
            metadata: json!({"party": 4, "guest": "Lopez"}),
        })
        .await?;
    let first = service
        .confirm_hold(booking_core::ConfirmHold {
            tenant_id: tenant,
            hold_id: hold.id,
            metadata: json!({"channel": "web"}),
        })
        .await?;
    report.step(format!(
        "hold + confirm booking {} for 4 guests (units=1 of 3)",
        first.id
    ));

    let group = service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![allocation(tables.id, turn.start, turn.end, 2)],
            allow_outside_schedule: false,
            metadata: json!({"party": 8, "guest": "Chen", "tables": 2}),
        })
        .await?;
    report.step(format!(
        "direct booking {} for 8 guests (units=2; the pool is now 3/3 used)",
        group.id
    ));

    let third = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![allocation(tables.id, turn.start, turn.end, 1)],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({"party": 4, "guest": "Smith"}),
        })
        .await;
    let third_label = match &third {
        Err(Error::InsufficientCapacity(_)) => "insufficient_capacity",
        _ => "unexpected error",
    };
    report.step(format!(
        "third party of 4 at 20:00 rejected: {third_label} (0 of 3 units free)"
    ));

    let cancelled = service
        .cancel_booking(booking_core::CancelBooking {
            tenant_id: tenant,
            booking_id: first.id,
            reason: Some("party cancelled".into()),
        })
        .await?;
    let after_cancel = service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: tables.id,
                during: turn,
                units: units(1),
            }],
        )
        .await?;
    report.step(format!(
        "booking {} cancelled; availability for the turn -> available={} remaining_units={}",
        cancelled.id, after_cancel[0].available, after_cancel[0].remaining_units
    ));

    let replacement_hold = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![allocation(tables.id, turn.start, turn.end, 1)],
            ttl: None,
            allow_outside_schedule: false,
            metadata: json!({"party": 4, "guest": "Smith"}),
        })
        .await?;
    let replacement = service
        .confirm_hold(booking_core::ConfirmHold {
            tenant_id: tenant,
            hold_id: replacement_hold.id,
            metadata: json!({"channel": "phone"}),
        })
        .await?;
    report.step(format!(
        "freed unit resold: booking {} confirmed for 4 guests at 20:00",
        replacement.id
    ));

    let events = service.list_events(tenant, None, 100).await?;
    report.step(format!(
        "events: {}",
        events
            .iter()
            .map(|event| match event.kind {
                EventKind::HoldCreated => "hold.created",
                EventKind::HoldReleased => "hold.released",
                EventKind::HoldConfirmed => "hold.confirmed",
                EventKind::BookingCreated => "booking.created",
                EventKind::BookingCancelled => "booking.cancelled",
                EventKind::BookingCompleted => "booking.completed",
                EventKind::BookingNoShow => "booking.no_show",
                EventKind::BookingRescheduled => "booking.rescheduled",
                _ => "unknown",
            })
            .collect::<Vec<_>>()
            .join(", ")
    ));
    report.step(
        "product side: POS/cash sessions, kitchen display, QR menu and AI assistant, delivery and concrete table assignment with seats/joins stay in the product",
    );
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// Padel court
// ---------------------------------------------------------------------------------------------

async fn court() -> Result<Report, Box<dyn std::error::Error>> {
    let mut report = Report::new(
        Vertical::Court,
        "court booking, adjacent half-open slots and duration bounds",
    );
    let (_dir, service) = sqlite_service(None).await?;
    let tenant = tenant();

    let court = service
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind: booking_core::ResourceKind::new("court")?,
            name: "Court 1".into(),
            policy: ResourcePolicy {
                capacity: units(1),
                min_duration: Some(Duration::from_secs(60 * 60)),
                max_duration: Some(Duration::from_secs(90 * 60)),
                ..ResourcePolicy::default()
            },
            metadata: json!({"surface": "synthetic", "indoor": false}),
        })
        .await?;
    service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: Schedule {
                resource_id: court.id,
                timezone: TZ.into(),
                windows: Weekday::ALL
                    .iter()
                    .map(|weekday| window(*weekday, (7, 0), (23, 0)))
                    .collect(),
                exceptions: Vec::new(),
            },
        })
        .await?;
    report.step(
        "resource 'Court 1' (kind court, capacity 1, daily 07:00-23:00 Europe/Andorra, min_duration=60m, max_duration=90m)",
    );

    let slots = service
        .find_slots(SlotQuery {
            tenant_id: tenant,
            resource_ids: vec![court.id],
            from: local(2026, 7, 14, 18, 0),
            to: local(2026, 7, 14, 21, 0),
            duration: Duration::from_secs(90 * 60),
            step: Duration::from_secs(30 * 60),
            units: units(1),
            limit: Some(20),
        })
        .await?;
    report.step(format!(
        "find_slots 90m matches every 30m between 18:00 and 21:00 local: {} ({} slots)",
        slots
            .iter()
            .map(|slot| hm(slot.start))
            .collect::<Vec<_>>()
            .join(", "),
        slots.len()
    ));

    let first_slot = TimeRange::new(local(2026, 7, 14, 18, 0), local(2026, 7, 14, 19, 0))?;
    let first = service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![allocation(court.id, first_slot.start, first_slot.end, 1)],
            allow_outside_schedule: false,
            metadata: json!({"players": ["Ana", "Luis"]}),
        })
        .await?;
    let second_slot = TimeRange::new(local(2026, 7, 14, 19, 0), local(2026, 7, 14, 20, 0))?;
    let second = service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![allocation(court.id, second_slot.start, second_slot.end, 1)],
            allow_outside_schedule: false,
            metadata: json!({"players": ["Marta", "Pau"]}),
        })
        .await?;
    report.step(format!(
        "two back-to-back bookings created (half-open intervals): {} 18:00-19:00 local, {} 19:00-20:00 local",
        first.id, second.id
    ));

    let overlap = service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![allocation(
                court.id,
                local(2026, 7, 14, 19, 30),
                local(2026, 7, 14, 21, 0),
                1,
            )],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await;
    let overlap_label = match &overlap {
        Err(Error::InsufficientCapacity(_)) => "insufficient_capacity",
        _ => "unexpected error",
    };
    report.step(format!(
        "booking 19:30-21:00 local rejected: {overlap_label} (overlaps 19:00-20:00)"
    ));

    let too_long = service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![allocation(
                court.id,
                local(2026, 7, 14, 20, 0),
                local(2026, 7, 14, 22, 0),
                1,
            )],
            allow_outside_schedule: false,
            metadata: json!({}),
        })
        .await;
    let too_long_label = match &too_long {
        Err(Error::DurationNotAllowed(_)) => "duration_not_allowed",
        _ => "unexpected error",
    };
    report.step(format!(
        "booking 20:00-22:00 local (120m) rejected: {too_long_label}"
    ));

    let middle = service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: court.id,
                during: TimeRange::new(local(2026, 7, 14, 18, 30), local(2026, 7, 14, 19, 30))?,
                units: units(1),
            }],
        )
        .await?;
    report.step(format!(
        "check 18:30-19:30 local (straddles both bookings) -> available={} remaining_units={} reason={}",
        middle[0].available,
        middle[0].remaining_units,
        reason_label(middle[0].reason)
    ));

    let cancelled = service
        .cancel_booking(booking_core::CancelBooking {
            tenant_id: tenant,
            booking_id: first.id,
            reason: Some("rain".into()),
        })
        .await?;
    let reopened = service
        .find_slots(SlotQuery {
            tenant_id: tenant,
            resource_ids: vec![court.id],
            from: local(2026, 7, 14, 18, 0),
            to: local(2026, 7, 14, 20, 0),
            duration: Duration::from_secs(60 * 60),
            step: Duration::from_secs(30 * 60),
            units: units(1),
            limit: Some(20),
        })
        .await?;
    report.step(format!(
        "booking {} cancelled; find_slots 60m every 30m between 18:00 and 20:00 local -> {} ({} slots)",
        cancelled.id,
        reopened
            .iter()
            .map(|slot| hm(slot.start))
            .collect::<Vec<_>>()
            .join(", "),
        reopened.len()
    ));
    report.step(
        "product side: light/night pricing, memberships, tournaments and court access codes stay in the product",
    );
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// Equipment rental
// ---------------------------------------------------------------------------------------------

async fn rental() -> Result<Report, Box<dyn std::error::Error>> {
    let mut report = Report::new(
        Vertical::Rental,
        "stock pool, batch availability for candidate periods and hold release",
    );
    let (_dir, service) = sqlite_service(None).await?;
    let tenant = tenant();

    let bikes = service
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind: booking_core::ResourceKind::new("equipment")?,
            name: "City e-bike".into(),
            policy: ResourcePolicy {
                capacity: units(2),
                max_advance: Some(Duration::from_secs(90 * 24 * 60 * 60)),
                ..ResourcePolicy::default()
            },
            metadata: json!({"model": "EB-2026", "battery_km": 80}),
        })
        .await?;
    service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: Schedule {
                resource_id: bikes.id,
                timezone: TZ.into(),
                windows: Weekday::ALL
                    .iter()
                    .map(|weekday| window(*weekday, (0, 0), (0, 0)))
                    .collect(),
                exceptions: Vec::new(),
            },
        })
        .await?;
    report.step(
        "resource pool 'City e-bike' (kind equipment, capacity 2, 24/7 Europe/Andorra, max_advance=90 days)",
    );

    let weekend_a = TimeRange::new(local(2026, 7, 17, 9, 0), local(2026, 7, 20, 9, 0))?;
    let weekend_b = TimeRange::new(local(2026, 7, 24, 9, 0), local(2026, 7, 27, 9, 0))?;
    let far_future = TimeRange::new(local(2027, 1, 8, 9, 0), local(2027, 1, 11, 9, 0))?;
    let checks = service
        .check_availability(
            tenant,
            vec![
                AvailabilityQuery {
                    resource_id: bikes.id,
                    during: weekend_a,
                    units: units(1),
                },
                AvailabilityQuery {
                    resource_id: bikes.id,
                    during: weekend_b,
                    units: units(1),
                },
                AvailabilityQuery {
                    resource_id: bikes.id,
                    during: far_future,
                    units: units(1),
                },
            ],
        )
        .await?;
    report.step(format!(
        "batch pickup calendar check: weekend A {} -> available={} remaining_units={}; weekend B {} -> available={} remaining_units={}; far future {} -> available={} reason={}",
        weekend_a.start,
        checks[0].available,
        checks[0].remaining_units,
        weekend_b.start,
        checks[1].available,
        checks[1].remaining_units,
        far_future.start,
        checks[2].available,
        reason_label(checks[2].reason)
    ));

    let first = service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![allocation(bikes.id, weekend_a.start, weekend_a.end, 1)],
            allow_outside_schedule: false,
            metadata: json!({"customer": "Nora", "asset_tag": "EB-01"}),
        })
        .await?;
    report.step(format!(
        "direct booking {} for 1 e-bike on weekend A (stock 1/2 used)",
        first.id
    ));

    let hold = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![allocation(bikes.id, weekend_a.start, weekend_a.end, 1)],
            ttl: Some(Duration::from_secs(15 * 60)),
            allow_outside_schedule: false,
            metadata: json!({"customer": "Oriol"}),
        })
        .await?;
    let full = service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: bikes.id,
                during: weekend_a,
                units: units(1),
            }],
        )
        .await?;
    report.step(format!(
        "hold {} reserves the last unit; check -> available={} remaining_units={} reason={}",
        hold.id,
        full[0].available,
        full[0].remaining_units,
        reason_label(full[0].reason)
    ));

    let released = service.release_hold(tenant, hold.id).await?;
    let after_release = service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: bikes.id,
                during: weekend_a,
                units: units(1),
            }],
        )
        .await?;
    report.step(format!(
        "hold {} released (status={}); check -> available={} remaining_units={}",
        released.id,
        hold_status_label(released.status),
        after_release[0].available,
        after_release[0].remaining_units
    ));

    let second = service
        .create_booking(CreateBooking {
            tenant_id: tenant,
            allocations: vec![allocation(bikes.id, weekend_a.start, weekend_a.end, 1)],
            allow_outside_schedule: false,
            metadata: json!({"customer": "Pau", "asset_tag": "EB-02"}),
        })
        .await?;
    report.step(format!(
        "booking {} takes the freed unit (stock 2/2 used)",
        second.id
    ));

    let cancelled = service
        .cancel_booking(booking_core::CancelBooking {
            tenant_id: tenant,
            booking_id: first.id,
            reason: Some("customer cancelled".into()),
        })
        .await?;
    let freed = service
        .check_availability(
            tenant,
            vec![AvailabilityQuery {
                resource_id: bikes.id,
                during: weekend_a,
                units: units(1),
            }],
        )
        .await?;
    report.step(format!(
        "booking {} cancelled; check -> available={} remaining_units={}",
        cancelled.id, freed[0].available, freed[0].remaining_units
    ));

    let events = service.list_events(tenant, None, 100).await?;
    report.step(format!(
        "events: {}",
        events
            .iter()
            .map(|event| match event.kind {
                EventKind::HoldCreated => "hold.created",
                EventKind::HoldReleased => "hold.released",
                EventKind::HoldConfirmed => "hold.confirmed",
                EventKind::BookingCreated => "booking.created",
                EventKind::BookingCancelled => "booking.cancelled",
                EventKind::BookingCompleted => "booking.completed",
                EventKind::BookingNoShow => "booking.no_show",
                EventKind::BookingRescheduled => "booking.rescheduled",
                _ => "unknown",
            })
            .collect::<Vec<_>>()
            .join(", ")
    ));
    report.step(
        "product side: deposit/insurance, daily rates, damage reports and partial pickup/return policies stay in the product",
    );
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_names_round_trip() {
        for vertical in Vertical::ALL {
            assert_eq!(vertical.name().parse::<Vertical>(), Ok(vertical));
        }
        assert!("unknown".parse::<Vertical>().is_err());
    }
}
