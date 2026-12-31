//! Minimal embedding example: `booking-core` + `booking-store-sqlite` in a plain Rust binary.
//!
//! Run with:
//!
//! ```sh
//! cargo run -p booking-examples --example embed --locked
//! ```
//!
//! The same flow is walked through in `docs/10-embedding.md`.

use std::error::Error;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use booking_core::{
    AllocationRequest, BookingService, Clock, ConfirmHold, CreateHold, CreateResource,
    ResourceKind, ResourcePolicy, Schedule, ServiceConfig, SetSchedule, SlotQuery, TenantId,
    TimeRange, Timestamp, Weekday, WeeklyWindow,
};
use booking_store_sqlite::SqliteStore;
use jiff::civil;
use serde_json::json;
use tempfile::TempDir;

/// Fixed clock (Tuesday 2026-07-14 08:00 in Europe/Andorra) so the output is deterministic.
struct FixedClock(Timestamp);

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        self.0
    }
}

fn local(year: i16, month: i8, day: i8, hour: i8) -> Result<Timestamp, Box<dyn Error>> {
    Ok(civil::date(year, month, day)
        .at(hour, 0, 0, 0)
        .in_tz("Europe/Andorra")?
        .timestamp())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let dir = TempDir::new()?;
    let store = SqliteStore::connect(dir.path().join("booking.sqlite")).await?;
    let clock = FixedClock("2026-07-14T06:00:00Z".parse()?);
    let service = BookingService::new(store, Arc::new(clock), ServiceConfig::default());

    let tenant: TenantId = "00000000-0000-4000-8000-000000000001".parse()?;
    let units = NonZeroU32::new(1).expect("one unit");

    // 1. Resource + schedule: one court, Tuesdays 09:00-12:00 Europe/Andorra.
    let court = service
        .create_resource(CreateResource {
            tenant_id: tenant,
            kind: ResourceKind::new("court")?,
            name: "Court 1".into(),
            policy: ResourcePolicy::default(),
            metadata: json!({"surface": "indoor"}),
        })
        .await?;
    service
        .set_schedule(SetSchedule {
            tenant_id: tenant,
            schedule: Schedule {
                resource_id: court.id,
                timezone: "Europe/Andorra".into(),
                windows: vec![WeeklyWindow {
                    weekday: Weekday::Tuesday,
                    start: civil::time(9, 0, 0, 0),
                    end: civil::time(12, 0, 0, 0),
                }],
                exceptions: Vec::new(),
            },
        })
        .await?;
    println!("resource {} ({}) scheduled", court.id, court.name);

    // 2. Fixed-duration availability: 60-minute slots between 09:00 and 12:00 local.
    let slots = service
        .find_slots(SlotQuery {
            tenant_id: tenant,
            resource_ids: vec![court.id],
            from: local(2026, 7, 14, 9)?,
            to: local(2026, 7, 14, 12)?,
            duration: Duration::from_secs(60 * 60),
            step: Duration::from_secs(60 * 60),
            units,
            limit: Some(10),
        })
        .await?;
    println!("available slots: {}", slots.len());
    for slot in &slots {
        println!("  {} .. {}", slot.start, slot.end);
    }

    // 3. Hold the first slot (checkout window), then confirm it into a booking.
    let slot = slots.first().ok_or("no slot available")?;
    let hold = service
        .create_hold(CreateHold {
            tenant_id: tenant,
            allocations: vec![AllocationRequest {
                resource_id: court.id,
                during: TimeRange::new(slot.start, slot.end)?,
                units,
            }],
            ttl: Some(Duration::from_secs(10 * 60)),
            allow_outside_schedule: false,
            metadata: json!({"customer": "Alex"}),
        })
        .await?;
    println!("hold {} expires at {}", hold.id, hold.expires_at);

    let booking = service
        .confirm_hold(ConfirmHold {
            tenant_id: tenant,
            hold_id: hold.id,
            metadata: json!({"channel": "embedded", "customer": "Alex"}),
        })
        .await?;
    println!(
        "booking {} confirmed for {} (status {:?})",
        booking.id, slot.start, booking.status
    );

    // 4. The outbox feed records what happened, for notifications or automation.
    let events = service.list_events(tenant, None, 50).await?;
    println!("outbox events: {}", events.len());
    for event in &events {
        println!("  #{} {:?}", event.seq, event.kind);
    }

    Ok(())
}
