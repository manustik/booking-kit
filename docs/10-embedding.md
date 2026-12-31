# 10 - Embedding booking-kit and writing a custom store

`booking-kit` has two integration paths:

| Path | Use it when | Start here |
|---|---|---|
| **Run `bookingd`** (`booking-http` + SQLite or PostgreSQL) | You want HTTP, OpenAPI, API keys, idempotency, rate limiting and metrics without writing a server | [`06-operations.md`](06-operations.md), [`openapi.json`](../openapi.json) |
| **Embed the Rust library** (`booking-core` + a store) | You already have a Rust service, your own transport/worker, or need a store backend the workspace does not ship | this guide |

Both paths share the same domain rules: `booking-core` owns validation, availability sweeps, hold
expiry, the booking state machine, rescheduling and outbox events. Stores only provide
transactional primitives (see [`03-public-api.md`](03-public-api.md#4-booking-core---store-port-conceptual)).

## 1. Minimal embedding

Add the crates to your binary or library:

```sh
cargo add booking-core booking-store-sqlite tokio
```

`BookingService<S>` is generic over any `S: Store`:

```rust
use std::sync::Arc;
use std::time::Duration;
use booking_core::{
    AllocationRequest, BookingService, CreateHold, CreateResource, ResourceKind, ResourcePolicy,
    Schedule, ServiceConfig, SetSchedule, SlotQuery, SystemClock, TenantId, TimeRange,
    Weekday, WeeklyWindow,
};
use booking_store_sqlite::SqliteStore;
use jiff::civil;
use serde_json::json;

let store = SqliteStore::connect("booking.sqlite").await?;
let service = BookingService::new(store, Arc::new(SystemClock), ServiceConfig::default());
let tenant: TenantId = "00000000-0000-4000-8000-000000000001".parse()?;

let court = service
    .create_resource(CreateResource {
        tenant_id: tenant,
        kind: ResourceKind::new("court")?,
        name: "Court 1".into(),
        policy: ResourcePolicy::default(),
        metadata: json!({ "surface": "indoor" }),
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
            exceptions: vec![],
        },
    })
    .await?;

let slots = service
    .find_slots(SlotQuery {
        tenant_id: tenant,
        resource_ids: vec![court.id],
        from: "2026-07-14T07:00:00Z".parse()?,
        to: "2026-07-14T10:00:00Z".parse()?,
        duration: Duration::from_secs(60 * 60),
        step: Duration::from_secs(60 * 60),
        units: std::num::NonZeroU32::new(1).unwrap(),
        limit: Some(10),
    })
    .await?;

let slot = slots.first().ok_or("no slot available")?;
let hold = service
    .create_hold(CreateHold {
        tenant_id: tenant,
        allocations: vec![AllocationRequest {
            resource_id: court.id,
            during: TimeRange::new(slot.start, slot.end)?,
            units: std::num::NonZeroU32::new(1).unwrap(),
        }],
        ttl: Some(Duration::from_secs(10 * 60)),
        allow_outside_schedule: false,
        metadata: json!({ "customer": "Alex" }),
    })
    .await?;

let booking = service
    .confirm_hold(booking_core::ConfirmHold {
        tenant_id: tenant,
        hold_id: hold.id,
        metadata: json!({ "channel": "embedded" }),
    })
    .await?;

let events = service.list_events(tenant, None, 50).await?;
```

A complete, runnable version with a fixed clock and deterministic output lives in
[`crates/booking-examples/examples/embed.rs`](../crates/booking-examples/examples/embed.rs):

```sh
cargo run -p booking-examples --example embed --locked
```

### Service configuration and extension points

- `ServiceConfig::default()` carries the same input limits as `bookingd` (body/collection bounds,
  hold TTLs, query ranges, allocation counts). Tune it explicitly if your transport has different
  limits; see [`06-operations.md`](06-operations.md#input-limits-and-dos-bounds).
- **`Clock`** - `SystemClock` in production, or your own `Clock` for deterministic tests.
- **`IdGenerator`** - defaults to UUIDv7; override via `BookingService::with_id_generator` if your
  system needs another id scheme.
- **`QuoteProvider`** - called before persisting holds, direct bookings and reschedules; the
  returned opaque JSON snapshot is stored on the entity and emitted in events. This is where
  product pricing lives. See [`07-verticals.md`](07-verticals.md) for adapters.
- **Reusable HTTP router** - `booking_http::build_router(service)` and
  `build_router_with_rate_limit(service, rate_limiter)` return an axum `Router` you can mount in
  your own application (with `AppState::new(service)` if you want to compose state).

## 2. Writing a custom `Store`

Implement `booking_core::Store` and `booking_core::StoreTx` when you need a backend the workspace
does not provide (for example MySQL, an existing in-house database, an embedded KV store, or a
test double with special fault injection). The port is intentionally **broad but mechanical**:

```rust
#[async_trait]
pub trait Store: Send + Sync {
    async fn begin(&self) -> Result<Box<dyn StoreTx>, StoreError>;
    async fn snapshot(&self) -> Result<Box<dyn StoreTx>, StoreError>;
}
```

`StoreTx` methods are grouped as follows (full signatures and doc comments are in the
[`booking-core` API docs](https://docs.rs/booking-core) and in
[`crates/booking-core/src/store.rs`](../crates/booking-core/src/store.rs)):

| Group | Methods | Notes |
|---|---|---|
| Housekeeping | `purge_expired_holds` | Marks active holds with `expires_at <= now` as `expired` and deactivates their allocations. |
| Resources / schedules | `insert_resource`, `update_resource`, `lock_resource`, `get_resource`, `list_resources`, `put_schedule`, `get_schedule` | Every operation is tenant-scoped; `lock_resource` takes a row/record lock inside a write transaction. |
| Allocations | `active_allocations`, `insert_allocations` | `active_allocations` must exclude inactive/cancelled rows and expired active holds even before purge. `insert_allocations` maps a uniqueness/exclusion/overlap rejection to `StoreError::Conflict`. |
| Holds | `insert_hold`, `get_hold`, `transition_hold`, `confirm_hold` | `confirm_hold` atomically inserts the booking, transfers the hold's active allocations to it and marks the hold `confirmed` with `ended_at = at`. |
| Bookings | `insert_booking`, `get_booking`, `list_bookings`, `set_booking_status`, `deactivate_booking_allocations`, `update_booking_reschedule` | `list_bookings` uses `(created_at DESC, id DESC)` cursor pagination; `release_allocations` controls whether cancellation-type statuses free capacity. |
| Outbox | `append_events`, `list_events` | Events are ordered by sequence number (`after` + `limit`); they are appended in the same transaction as the mutation. |
| Transactions | `commit(self: Box<Self>)`, `rollback(self: Box<Self>)` | Dropping a transaction without `commit` must roll back and release locks. |

### Required semantics (the conformance suite checks these)

1. **Atomicity.** The service wraps `begin -> purge_expired_holds -> validate/load ->
   write -> append_events -> commit`. A failure anywhere must leave no partial writes. `commit`
   persists everything; `rollback` (or drop) discards everything.
2. **No double-booking.** `booking-core` computes the capacity sweep from `active_allocations`,
   but two concurrent writers can both pass the check. The store must enforce uniqueness at write
   time: either serialize conflicting writes (for example a global writer lock, as SQLite's
   `BEGIN IMMEDIATE` does) or use a database exclusion/unique constraint and return
   `StoreError::Conflict` from `insert_allocations`. The service retries a `Conflict` up to three
   times from the start of the transaction and maps persistent conflicts to
   `InsufficientCapacity`.
3. **Locks.** `lock_resource` is called for every distinct resource in ascending id order inside a
   write transaction; implementations must block concurrent writers touching that resource (or
   serialize the whole transaction). `get_hold` inside a write transaction also acquires a record
   lock for that hold.
4. **Read-your-writes.** `get_*` / `lock_*` / `list_*` inside a write transaction must see the
   transaction's own uncommitted writes.
5. **Lazy expiry.** Before purge, `active_allocations` must not return rows owned by a hold that is
   no longer active or whose `expires_at <= now`, nor rows of cancelled bookings. `snapshot`
   transactions are read-only and must be consistent with committed state.
6. **Tenant isolation.** Every read and write is filtered by `tenant_id`; cross-tenant ids behave
   as not found. Never trust a tenant id from outside the `tenant_id` arguments.
7. **Bounded queries.** Respect the `limit` / `PageRequest` passed in; the service enforces the
   public bounds, but a store must not scan unbounded result sets into memory.

The best starting points are [`crates/booking-store-memory/src/lib.rs`](../crates/booking-store-memory/src/lib.rs)
(smallest complete reference implementation, in-memory transaction with a mutex) and
[`crates/booking-store-postgres/src/lib.rs`](../crates/booking-store-postgres/src/lib.rs) for SQL
patterns (materialized unit rows, `EXCLUDE USING gist`, schema-scoped migrations).

## 3. Running the conformance suite

`booking-conformance::run_all(factory)` runs the same behavioural suite against memory, SQLite and
PostgreSQL stores in CI. It covers resources and schedules, DST resolution, holds and expiry,
booking lifecycle, capacity pools and multi-resource atomicity, availability queries, events and
listing, rescheduling, `QuoteProvider`/`IdGenerator`, input limits, the parallel
no-overbooking race and concurrent transition races (double confirm, confirm vs release,
reschedule vs cancel and expired hold vs re-booking).

`booking-conformance` is **not published to crates.io** (it is a dev-only crate). Use it as a git
dependency in your store crate:

```toml
[dev-dependencies]
booking-conformance = { git = "https://github.com/manustik/booking-kit", rev = "<commit>" }
tempfile = "3"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Alternatively copy `crates/booking-conformance` into your workspace (Apache-2.0) and point the
dependency at that path.

The factory is a synchronous `Fn() -> S` that returns a **fresh, isolated** store for every
scenario. Keep any temporary resources alive by wrapping the store, and use a multi-thread Tokio
runtime so the parallel race test really runs in parallel:

```rust
use booking_core::{Store, StoreError, StoreTx};
use booking_store_sqlite::SqliteStore;
use std::sync::Arc;

#[derive(Clone)]
struct TestStore {
    inner: SqliteStore,
    _dir: Arc<tempfile::TempDir>,
}

#[async_trait::async_trait]
impl Store for TestStore {
    async fn begin(&self) -> Result<Box<dyn StoreTx>, StoreError> {
        self.inner.begin().await
    }
    async fn snapshot(&self) -> Result<Box<dyn StoreTx>, StoreError> {
        self.inner.snapshot().await
    }
}

async fn fresh_store() -> TestStore {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = SqliteStore::connect(dir.path().join("booking.sqlite"))
        .await
        .expect("sqlite store");
    TestStore { inner: store, _dir: Arc::new(dir) }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn my_store_passes_conformance() {
    booking_conformance::run_all(|| {
        // The factory is synchronous; create the store on the current Tokio runtime.
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(fresh_store()))
    })
    .await;
}
```

Run it like any Rust test:

```sh
cargo test -p my-store --locked
```

In CI, add that test to your normal matrix; for database-backed stores, provide an isolated schema
or database per factory invocation (the PostgreSQL store test creates a fresh schema per call and
installs `btree_gist` once).

## 4. Porting checklist

- [ ] `cargo test` runs `booking_conformance::run_all` on a multi-thread runtime and passes.
- [ ] Concurrent `create_hold` / `create_booking` on the same slot produces exactly one winner;
      the loser gets `InsufficientCapacity`.
- [ ] Two resources touched by one hold/booking either both commit or both roll back.
- [ ] Failed `insert_allocations` leaves no hold/booking/event rows behind.
- [ ] A hold released, confirmed or expired frees capacity immediately (even before purge).
- [ ] `list_bookings` follows `(created_at DESC, id DESC)` and the cursor contract.
- [ ] Cancelled bookings stop counting as active allocations; reschedule replaces allocations
      atomically and appends `booking.rescheduled`.
- [ ] `list_events` is strictly ordered by sequence and respects `after` / `limit`.
- [ ] Every query is tenant-scoped; cross-tenant ids behave as missing.
- [ ] Backups/restores and schema migrations are documented for your backend.
