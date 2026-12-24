# booking-kit (working name)

**Headless, storage-agnostic booking kernel for any resource that can be reserved.**

[![CI](https://github.com/manustik/booking-kit/actions/workflows/ci.yml/badge.svg)](https://github.com/manustik/booking-kit/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

> Status: **early development** — v0.2.0 implemented: `booking-core`, `booking-store-memory`,
> `booking-store-sqlite`, `booking-store-postgres` and the shared `booking-conformance` suite.
> The `bookingd` HTTP server is the next milestone (see
> [`docs/05-roadmap.md`](docs/05-roadmap.md)).

`booking-kit` is a small set of Rust crates (plus an optional HTTP server) that solves the hard,
repetitive part of every booking product: deciding **when a resource is free**, **holding it while
the customer pays**, and **confirming the reservation without ever double-booking**, even under
concurrency and in real-world time zones.

It is deliberately general: a hotel room, a restaurant table, a hairdresser, a padel court, a
meeting room or a rental car are all *a resource with a schedule and a capacity that can be reserved
for a time interval*.

## What it does

- Resources with capacity pools, buffers and duration/advance policies
- Weekly schedules in IANA time zones plus per-date exceptions (DST-correct, tested on 23 h, 25 h and 30-minute DST shifts)
- Slot search for fixed-duration bookings, and batch availability checks for arbitrary intervals
- Short-lived holds with TTL (for checkout / payment flows)
- Bookings with a small state machine (`confirmed` → `completed` / `no_show` / `cancelled`)
- Atomic, race-free writes: no overbooking
- Outbox events for downstream automations (reminders, notifications, webhooks)
- Stores: in-memory (reference), SQLite (single binary, WAL, serialized writers), PostgreSQL
  (production: row locks + `EXCLUDE USING gist` against overbooking)
- Optional reference HTTP server `bookingd` (planned): OpenAPI, API keys, idempotent mutations

## What it is not

No pricing, taxes, discounts or quotes. No payments, deposits, folios or invoices. No emails, push
or WhatsApp. No UI, admin panel or PMS. No OTA/channel sync or iCal feeds. Those are vertical or
product concerns; the kernel gives them a clean place to plug in.

## Workspace

| Crate | Responsibility | Status |
|---|---|---|
| `booking-core` | Domain types, validation, availability engine, service layer, `Store` port. Pure, no I/O. | v0.2.0 |
| `booking-store-memory` | In-memory reference store (tests, docs, examples). | v0.2.0 |
| `booking-conformance` | Shared conformance suite every store must pass. | v0.2.0 |
| `booking-store-sqlite` | SQLite store for single-node deployments (embedded migrations, WAL, `BEGIN IMMEDIATE`). | v0.2.0 |
| `booking-store-postgres` | PostgreSQL store with DB-enforced anti-overbooking (`EXCLUDE USING gist`, row locks). | v0.2.0 |
| `booking-http` (`bookingd`) | Reference HTTP server: axum, OpenAPI, API keys, idempotency. | planned (v0.3) |

## Quick look (library)

```rust,ignore
use std::sync::Arc;
use booking_core::{
    AllocationRequest, BookingService, CreateHold, CreateResource, ResourceKind, ResourcePolicy,
    ServiceConfig, Store, SystemClock, TenantId, TimeRange, Timestamp,
};
use booking_store_memory::MemoryStore;

let service = BookingService::new(
    MemoryStore::new(),
    Arc::new(SystemClock),
    ServiceConfig::default(),
);

let tenant: TenantId = "00000000-0000-0000-0000-000000000001".parse().unwrap();
let resource = service.create_resource(CreateResource {
    tenant_id: tenant,
    kind: ResourceKind::new("table_4").unwrap(),
    name: "Table 4".into(),
    policy: ResourcePolicy { /* capacity, buffers, duration/advance bounds */ ..Default::default() },
    metadata: serde_json::json!({ "seats": 4 }),
}).await?;
// ... set_schedule, find_slots, create_hold, confirm_hold ...
```

The complete flow (schedule → slots → hold → confirm → cancel) lives in
[`crates/booking-conformance`](crates/booking-conformance/src/lib.rs), which doubles as executable
documentation of the public API.

## Durable stores

```rust,ignore
// Embedded SQLite (single binary; WAL + BEGIN IMMEDIATE writers, embedded migrations)
let store = booking_store_sqlite::SqliteStore::connect("booking.sqlite").await?;
let service = BookingService::new(store, Arc::new(SystemClock), ServiceConfig::default());

// PostgreSQL 15+ with btree_gist (row locks per resource + exclusion constraint per unit)
let store = booking_store_postgres::PostgresStore::connect("postgres://user:pass@host/db").await?;
let service = BookingService::new(store, Arc::new(SystemClock), ServiceConfig::default());
```

Both stores run the embedded migrations on connect and pass the full `booking-conformance` suite
(including the parallel no-overbooking race). See
[`docs/04-postgres-schema.md`](docs/04-postgres-schema.md) for schema, locking and SQLite notes.

## Verify locally

```sh
cargo test --workspace
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all -- --check
cargo doc --no-deps --workspace --locked

# PostgreSQL conformance (optional locally; always runs in CI):
TEST_DATABASE_URL=postgres://postgres:postgres@localhost:5432/booking_test \
  cargo test -p booking-store-postgres --locked
```

## Design docs

1. [Scope and non-goals](docs/01-scope.md)
2. [Domain model](docs/02-domain-model.md)
3. [Public API (Rust + HTTP)](docs/03-public-api.md)
4. [PostgreSQL schema](docs/04-postgres-schema.md)
5. [Roadmap and governance](docs/05-roadmap.md)

## Repository and naming

- Repository: [`manustik/booking-kit`](https://github.com/manustik/booking-kit) — `booking-kit` is the
  umbrella/workspace name; `booking-core` is one crate inside it.
- Crates use the `booking-*` prefix: `booking-core`, `booking-store-*`, `booking-http`,
  `booking-conformance`.
- Avoid `bookingkit` as a crate/org name (existing SaaS brand). Re-check crates.io availability
  right before publishing.

## Contributing and governance

- [CONTRIBUTING.md](CONTRIBUTING.md) — ground rules, development workflow, DCO sign-off, how to
  add a store or change the public API.
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) — Contributor Covenant 2.1.
- [SECURITY.md](SECURITY.md) — private vulnerability reporting; never open public security issues.
- [CHANGELOG.md](CHANGELOG.md) — release notes (Keep a Changelog).
- `main` is protected: PR required, `ci` check required, linear history, no force pushes or
  deletions. Dependencies are bumped weekly by Dependabot.

## License

[Apache-2.0](LICENSE).
