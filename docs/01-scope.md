# 01 · Scope and non-goals

## Purpose

Give any product that sells time on a resource a **correct, boring, reusable scheduling kernel**, so
the product team does not rewrite availability math, holds and anti-overbooking logic for every
vertical — and so the hard parts are enforced by the storage layer, not by application discipline.

Two audiences:

1. **Embedders** — Rust services that add `booking-core` + a store as a library.
2. **Service consumers** — anything that talks to `bookingd` over HTTP/JSON.

Both use the same domain and the same invariants. The kernel is **vertical-neutral**: no type or
rule mentions hotels, salons or restaurants.

## Design principles

1. **Correctness over features.** Never double-book. A missing feature is annoying; a double booking
   is a business incident.
2. **General by subtraction.** If a rule is vertical-specific (pricing, taxes, deposits, table
   assignment, rooming lists), it stays in the product.
3. **Time zones are real.** Rules live in local civil time plus an IANA zone; everything stored is an
   instant (UTC). DST gaps and folds have documented, tested behaviour.
4. **Half-open intervals everywhere.** `[start, end)`. `[10:00, 11:00)` and `[11:00, 12:00)` do not
   overlap; that is what makes adjacent appointments work without magic seconds.
5. **Persistence enforces what it can.** Application validation gives good errors; database
   constraints are the last line of defence against races.
6. **Explicit failure, no silent clamping.** If a TTL, duration or capacity is out of range, return
   an error instead of "fixing" the request.
7. **Idempotent where retries happen.** Creating holds/bookings and cancelling over HTTP accepts an
   `Idempotency-Key`; releasing/cancelling are safe to repeat.
8. **Small public surface.** Every public type is a compatibility promise. Extensions are added by
   adding methods/crates, not by changing meaning.
9. **No `unsafe`.** `#![forbid(unsafe_code)]` across the workspace.
10. **Works offline.** SQLite + single binary is a first-class deployment, not a demo.

## MVP scope

The MVP is complete when v0.1–v0.3 of the roadmap exist.

### Entities and rules

- Tenants (`TenantId` on every entity; every query is tenant-scoped).
- Resources with: `kind`, `name`, capacity pool (≥ 1), `buffer_before` / `buffer_after`,
  `min_duration` / `max_duration`, `min_advance` / `max_advance`, `active`, opaque JSON `metadata`.
- Weekly schedule per resource in an IANA time zone, with per-date exceptions (closed or custom
  hours), overnight windows and deterministic DST handling.
- Holds with TTL (default 15 min, max 60 min by default, both configurable).
- Bookings with states `confirmed`, `cancelled`, `completed`, `no_show`; idempotent cancel; direct
  creation or confirmation from a hold.
- Multi-allocation bookings (e.g. staff + room in one atomic reservation) and capacity pools
  (`units` of a resource).

### Queries and operations

- Slot search for fixed-duration bookings (`find_slots`).
- Batch availability checks for arbitrary intervals (`check_availability`) — the hook for hotels,
  rentals and anything whose duration varies by date.
- Resource CRUD (upsert, get, list, deactivate), schedule upsert (full replace).
- Hold create / get / release / confirm; booking create / get / list / cancel / complete / no-show.
- Outbox events written atomically with mutations; polling feed.

### Stores and server

- In-memory reference store, SQLite store, PostgreSQL store — all passing one conformance suite.
- `bookingd`: axum HTTP server, OpenAPI 3.1 document, bearer API keys (hashed at rest),
  `application/problem+json` errors, cursor pagination, `Idempotency-Key` support, health endpoints.
- Dockerfile (distroless-style) + example `docker-compose.yml` (server + Postgres).

### Documentation and examples

- README quickstart: `cargo add` (library) and `docker run` (server) to first confirmed booking.
- Runnable examples for five verticals: hotel, salon, restaurant, padel court, equipment rental.
- Architecture overview, DST test notes, deployment notes, OpenAPI spec in the repo.

## Explicit non-goals (through v1.0)

| Area | Why it is out of scope | Where it belongs |
|---|---|---|
| Pricing, quotes, taxes, discounts, rate plans | Vertical-specific and fast-changing | Product adapter (may store a snapshot in `metadata`) |
| Payments, deposits, refunds, folios, invoices | Money needs its own ledger, not a booking row | Separate module/service |
| Notifications, reminders, webhooks delivery | Consumers of kernel events | Separate automation runtime (planned Go companion) |
| OTA / channel manager / iCal sync | Large integration surface | Product or separate module |
| Waitlists, table-assignment optimisation, staff skills, travel time between appointments | Product policies | Product |
| Recurring series / RRULE | Useful but large; weekly windows + exceptions cover most cases | Post-v1 extension; caller can expand series into bookings |
| Resource hierarchies / bundles | Products compose bundles with multiple allocations | Product |
| Auth server, RBAC, SSO | Saturated problem, not our edge | External / product |
| Usage metering, subscriptions, invoicing of the SaaS itself | Not booking | External / product |
| Admin UI / calendar UI | Not a kernel concern | Product |
| Background job scheduler | Not needed: expiry is lazy; consumers poll events | Separate automation runtime |
| Money in core types | No pricing in scope | Product |

## How real verticals map onto the kernel

| Vertical | Resource(s) | Allocation interval | Schedule | Buffers / policies | Notes |
|---|---|---|---|---|---|
| **Hotel** | `room_type` with `capacity` = number of rooms of that type (or one resource per physical room) | `[check-in instant, check-out instant)` computed in property time zone | Full local day (window `00:00`→`00:00`, Mon–Sun); exceptions for closures | `min_advance` = 1 day or none; no buffers | Length of stay varies by date → product loops over dates calling `check_availability` on `[check-in, check-out)`. Rates, taxes and room assignment stay in the product. Channel inventory maps to capacity/holds. |
| **Hair salon** | `staff` (and optionally `cabin` as a second allocation) | Appointment `[start, end)` | Weekly shifts, split shifts, holidays as exceptions | `buffer_after` 10 min, `min_duration` 15 min, `min_advance` 2 h | `find_slots` with `step` 15 min; service id and prices in `metadata`. |
| **Restaurant** | Pool `table_4` with `capacity` 3 (three 4-seat tables), or one resource per physical table | Table turn `[start, end)` | Lunch and dinner windows per weekday | `buffer_after` 15 min, fixed 90 min turns | Party size maps to a resource kind (`table_2`, `table_4`); specific-table assignment stays in the product. |
| **Padel court** | `court` capacity 1 | 60 or 90 min | `07:00`–`23:00` weekly | `min_duration` 60, `max_duration` 90, `buffer_after` 0 | `step` 30 min; lights/pricing in product. |
| **Equipment rental** | `item_type` with capacity = units in stock | `[pickup, return)` | Full local day (daily windows) | `min_advance` 1 h | Return time and late fees are product logic; batch check as in hotels. |

If a vertical cannot be expressed without changing the kernel, that is a design smell — add an
adapter, not a special case.

## Success criteria

- A developer can go from zero to a confirmed booking in **under 15 minutes** using the README and
  either SQLite + `bookingd` or `cargo add booking-core`.
- **Concurrency proof:** N parallel attempts to book the same last unit produce exactly one success
  on PostgreSQL and on SQLite, and the invariant is also protected by a DB constraint (Postgres).
- **Timezone test suite** passes for `Europe/Andorra`, `America/New_York` and `Australia/Lord_Howe`
  (30-minute DST shift), including windows that fall entirely inside a gap or a fold.
- Every store passes the same shared conformance suite; adding a store cannot skip tests.
- `#![forbid(unsafe_code)]`, `cargo clippy -- -D warnings`, `cargo fmt --check`, docs build with
  `-D warnings`, and MSRV CI job green.
- The public HTTP API is described by a committed OpenAPI 3.1 file and exercised by integration
  tests.

## Assumptions and compatibility

- Rust edition 2024; MSRV fixed when coding starts (policy: latest stable minus two minor versions).
- PostgreSQL 15+ with `btree_gist` available (needed for the exclusion constraint). For managed
  Postgres that cannot install extensions, the schema guide describes the fallback (row locks only).
- SQLite 3.37+ (STRICT tables), WAL mode, single writer at a time.
- Server OS: Linux, macOS and Windows. No Docker required for SQLite deployments.
- Core crate: no async runtime dependency; `serde` on by default behind a default feature.
- Versioning: semver. Before 1.0, minor bumps may contain breaking changes, always documented in
  `CHANGELOG.md`; after 1.0, no breaking changes without a major.
