# booking-kit

**Headless, storage-agnostic booking kernel for any resource that can be reserved.**

`booking-kit` is a set of Rust crates plus an optional HTTP server (`bookingd`) that solves the
hard, repetitive part of every booking product: deciding **when a resource is free**, **holding it
while the customer pays**, and **confirming the reservation without ever double-booking**, even
under concurrency and in real-world time zones.

It is deliberately general: a hotel room, a restaurant table, a hairdresser, a padel court, a
meeting room or a rental car are all *a resource with a schedule and a capacity that can be
reserved*.

> **Version 1.3.0** - the public Rust API and the HTTP contract (`openapi.json` 1.3.0) are frozen
> under semver. MSRV: Rust 1.94.

## What it does

- **Resources** with capacity pools, buffers, duration bounds and advance rules.
- **Schedules** in IANA time zones plus per-date exceptions, with DST-correct resolution (23 h,
  25 h and 30-minute DST shifts are tested and fuzzed).
- **Availability**: `find_slots` for fixed-duration grids and batch `check_availability` for
  arbitrary intervals (hotel stays, rentals...).
- **Holds** with TTL for checkout flows, **bookings** with a small state machine (`confirmed` →
  `completed` / `no_show` / `cancelled`) and atomic rescheduling.
- **Race-free writes**: PostgreSQL row locks + `EXCLUDE USING gist`, SQLite `BEGIN IMMEDIATE`,
  validated by a parallel conformance suite.
- **Outbox events** (`hold.created`, `booking.created`, `booking.rescheduled`, ...) for
  reminders, emails, webhooks and automations.
- **HTTP server `bookingd`**: axum router, OpenAPI 3.1, hashed bearer API keys, idempotency keys,
  problem+json errors, Prometheus metrics, Docker image.
- **Extension points**: `QuoteProvider` opaque price snapshots, pluggable `IdGenerator`/`Clock`.

It has **no built-in pricing rules, taxes, discounts, payments, emails, UI or channel sync**.
Those are product concerns: plug a `QuoteProvider` for prices, consume the outbox for
notifications, build your UI on the HTTP API.

## Architecture

```text
      your product / UI / API clients                     automation (optional)
                 |                                                 ^
                 v                                                 |
  +------------------------------+    GET /v1/events    +-------------------------------+
  | bookingd (booking-http)      | -------------------> | booking-kit-companion (Go)    |
  | OpenAPI · API keys · 429     |                      | reminders · signed webhooks   |
  | idempotency · metrics        |                      | retries/DLQ · iCal feed       |
  +--------------+---------------+                      +-------------------------------+
                 | BookingService (booking-core, pure Rust)
       +---------+----------+
       v                    v
  SQLite store          PostgreSQL store (row locks + EXCLUDE USING gist)
```

The dependency direction is one-way: products call `bookingd` (or embed `booking-core` directly),
and optional automations consume its outbox events without coupling to the write path.

## Use cases

The same kernel models any bookable resource: a hotel room type, a salon chair, a restaurant
table pool, a padel court or an equipment rental pool. See the
[vertical examples guide](07-verticals.md) for five complete mapping tables and runnable output.
For a complete vertical product reference, see
[**Pista Pádel Club**](https://github.com/manustik/booking-kit/tree/main/examples/padel-club): a
padel court booking site with pricing, simulated card payments, cancellation, companion webhooks
and reminders, an admin day view and a Docker Compose stack.

![Pista Pádel Club booking page](assets/pista-padel.png)

## Crates

| Crate | Responsibility |
|---|---|
| [`booking-core`](https://docs.rs/booking-core) | Domain types, validation, availability engine, service layer, `Store` port. Pure, no I/O. |
| [`booking-store-memory`](https://docs.rs/booking-store-memory) | In-memory reference store (tests, docs, examples). |
| [`booking-store-sqlite`](https://docs.rs/booking-store-sqlite) | SQLite store for single-node deployments (embedded migrations, WAL). |
| [`booking-store-postgres`](https://docs.rs/booking-store-postgres) | PostgreSQL store with DB-enforced anti-overbooking. |
| [`booking-http`](https://docs.rs/booking-http) | Reference HTTP server `bookingd` and reusable axum router. |
| `booking-conformance` (not published) | Shared conformance suite every store must pass. |
| `booking-examples` (not published) | Runnable vertical examples: hotel, salon, restaurant, court, rental. |

## Try it in a minute

```sh
# 1. Deterministic vertical examples on a temporary SQLite database
cargo run -p booking-examples -- all

# 2. Reference salon demo: static UI + real bookingd + temporary SQLite
cargo build -p booking-http --locked
node demo/run.mjs            # http://127.0.0.1:5173

# 3. Library + SQLite quick look
cargo add booking-core booking-store-sqlite tokio
```

The [`examples`](https://github.com/manustik/booking-kit/tree/main/crates/booking-examples) and
[`demo`](https://github.com/manustik/booking-kit/tree/main/demo) folders show complete flows, and
the [vertical examples guide](07-verticals.md) walks through the same kernel applied to five very
different businesses.

## Documentation

- [Scope and non-goals](01-scope.md)
- [Domain model](02-domain-model.md) — resources, schedules, half-open intervals, holds, events
- [Public API (Rust + HTTP)](03-public-api.md)
- [PostgreSQL schema](04-postgres-schema.md)
- [Roadmap and governance](05-roadmap.md)
- [Operations guide](06-operations.md) — backends, sweep, metrics, backups, security and input limits
- [Vertical examples and adoption patterns](07-verticals.md)
- [Migration guide: 0.x to 1.0](08-migration.md)
- [Using booking-kit with LLMs and agents](09-llm-guide.md) - system prompts, HTTP recipes, tool schemas and agent guardrails
- [Embedding and custom stores](10-embedding.md) - minimal Rust embedding, `Store`/`StoreTx` contract, conformance suite and porting checklist

## For LLMs and agents

- [`llms.txt`](https://manustik.github.io/booking-kit/llms.txt) - short index of the docs with agent-focused descriptions
- [`llms-full.txt`](https://manustik.github.io/booking-kit/llms-full.txt) - README, `AGENTS.md` and all guides in one file
- [`openapi.json`](https://manustik.github.io/booking-kit/openapi.json) - OpenAPI 3.1 contract
- [`AGENTS.md`](https://github.com/manustik/booking-kit/blob/main/AGENTS.md) - conventions for coding agents working in the repository

## Links

- Source, issues and discussions: <https://github.com/manustik/booking-kit>
- Companion service (Go; reminders, signed webhooks with DLQ, iCal feed): <https://github.com/manustik/booking-kit-companion>
- Reference demo: <https://github.com/manustik/booking-kit/tree/main/demo>
- Crates: <https://crates.io/crates/booking-core>
- API reference: <https://docs.rs/booking-core>
- License: Apache-2.0
