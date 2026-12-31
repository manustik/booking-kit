# booking-kit

**Headless, storage-agnostic booking kernel for any resource that can be reserved.**

[![CI](https://github.com/manustik/booking-kit/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/manustik/booking-kit/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/booking-core.svg)](https://crates.io/crates/booking-core)
[![docs.rs](https://img.shields.io/docsrs/booking-core)](https://docs.rs/booking-core)
[![docs](https://img.shields.io/badge/docs-mdBook-0f766e.svg)](https://manustik.github.io/booking-kit/)
[![MSRV](https://img.shields.io/badge/MSRV-1.94-blue.svg)](#workspace)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

<p align="center">
  <img src="docs-site/src/assets/social-card.png" alt="booking-kit — headless booking kernel for any resource that can be reserved" width="820">
</p>

<p align="center">
  <a href="https://manustik.github.io/booking-kit/">Docs</a> ·
  <a href="examples/padel-club/README.md">Reference product</a> ·
  <a href="https://github.com/manustik/booking-kit-companion">Go companion</a> ·
  <a href="https://github.com/manustik/booking-kit/releases">Releases</a>
</p>

> Status: **v1.4.0 - stable public API** - `booking-core`, the three stores (memory, SQLite,
> PostgreSQL), the shared `booking-conformance` suite, the `bookingd` HTTP server (`booking-http`),
> five runnable vertical examples (`booking-examples`), property tests, fuzz targets and Criterion
> benchmarks. Semver applies from 1.0.0; see [`docs/05-roadmap.md`](docs/05-roadmap.md) and the
> [0.x → 1.0 migration guide](docs/08-migration.md). MSRV: Rust 1.94.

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
- Reference HTTP server `bookingd` (`booking-http`): axum, OpenAPI, bearer API keys (create and
  revoke CLI), idempotent mutations, atomic rescheduling, soft-delete, Prometheus `/metrics`
  (counters + latency histogram), structured/JSON request logs with request and trace ids,
  optional OpenTelemetry OTLP/HTTP traces (HTTP + store spans), metrics and logs,
  `bookingd sweep` maintenance, Docker image + Compose file
- Extension points: `QuoteProvider` (opaque pricing snapshot stored on holds/bookings/events) and
  pluggable `IdGenerator`/`Clock` for deterministic integrations and tests
- Five runnable vertical examples (hotel, salon, restaurant, padel court, equipment rental) with
  deterministic output, walked through in [`docs/07-verticals.md`](docs/07-verticals.md)

## What it is not

No built-in pricing rules, taxes or discounts (a `QuoteProvider` hook stores your opaque price
snapshot on holds, bookings and events). No payments, deposits, folios or invoices. No emails, push
or WhatsApp. No UI, admin panel or PMS. No OTA/channel sync or iCal feeds. Those are vertical or
product concerns; the kernel gives them a clean place to plug in.

## Workspace

| Crate | Responsibility | Status |
|---|---|---|
| `booking-core` | Domain types, validation, availability engine, service layer, `Store` port. Pure, no I/O. | v1.4.0 |
| `booking-store-memory` | In-memory reference store (tests, docs, examples). | v1.4.0 |
| `booking-conformance` | Shared conformance suite every store must pass. | v1.4.0 |
| `booking-store-sqlite` | SQLite store for single-node deployments (embedded migrations, WAL, `BEGIN IMMEDIATE`). | v1.4.0 |
| `booking-store-postgres` | PostgreSQL store with DB-enforced anti-overbooking (`EXCLUDE USING gist`, row locks). | v1.4.0 |
| `booking-http` (`bookingd`) | Reference HTTP server and reusable axum router: OpenAPI 3.1, API-key auth, idempotency, reschedule, metrics, optional OTLP traces/metrics/logs, sweep, Docker image. | v1.4.0 |
| `booking-examples` | Runnable vertical examples (hotel, salon, restaurant, court, rental) with deterministic output; not published. | v1.4.0 |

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

## HTTP server (`bookingd`)

The reference server wraps the same service layer behind an OpenAPI 3.1 HTTP API with bearer API
keys (only their SHA-256 hash is stored), `application/problem+json` errors, cursor pagination and
`Idempotency-Key` support for holds, confirmations, direct bookings and cancellations.

### Docker Compose (PostgreSQL)

```sh
docker compose up -d --build
docker compose run --rm bookingd api-key create \
  --tenant 00000000-0000-0000-0000-000000000001 --label local
# Copy the printed token (shown once) and use it as $TOKEN:
curl -s http://127.0.0.1:8080/readyz
curl -s -X POST http://127.0.0.1:8080/v1/resources \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"kind":"staff","name":"Ana"}'
```

### Single binary (SQLite, default feature)

```sh
cargo run -p booking-http -- api-key create --database booking.sqlite \
  --tenant 00000000-0000-4000-8000-000000000001
cargo run -p booking-http -- serve --database booking.sqlite --bind 127.0.0.1:8080
```

### Prebuilt binaries and signed images

Every `v*` tag attaches `bookingd` binaries (built with SQLite + PostgreSQL support and OTLP
telemetry for traces, metrics and logs) to the [GitHub release](https://github.com/manustik/booking-kit/releases) for
`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin`,
`x86_64-apple-darwin` and `x86_64-pc-windows-msvc`, plus a CycloneDX 1.5 SBOM per target
(`bookingd-v<version>-<target>.cdx.json`), a combined `SHA256SUMS` and build provenance
attestations covering archives and SBOMs:

```sh
sha256sum -c SHA256SUMS --ignore-missing          # after downloading the archives
gh attestation verify bookingd-v1.3.0-x86_64-unknown-linux-gnu.tar.gz \
  --repo manustik/booking-kit
```

The container image is published for `linux/amd64` and `linux/arm64` to
`ghcr.io/manustik/bookingd:<version>` (also `<major>.<minor>` and `latest`) with SBOM + provenance
attestations and a keyless cosign signature:

```sh
cosign verify ghcr.io/manustik/bookingd:1.3.0 \
  --certificate-identity-regexp 'https://github.com/manustik/booking-kit/.github/workflows/container.yml@refs/tags/v.*' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
gh attestation verify oci://ghcr.io/manustik/bookingd:1.3.0 --repo manustik/booking-kit
```

For a local Grafana + Prometheus + Tempo + Loki stack wired to `bookingd`'s metrics, OTLP traces,
metrics and logs plus JSON stdout logs, see [`observability/README.md`](observability/README.md)
(Compose overlay with a provisioned dashboard and alert rules).

The full contract lives in [`openapi.json`](openapi.json), generated from the handlers with utoipa;
a test fails if the committed file drifts. Cargo features: `store-sqlite` (default),
`store-postgres` (accepts `postgres://` URLs; the Docker image already enables it) and `otel`
(default; OpenTelemetry OTLP/HTTP export for traces, metrics and logs).

Operations: `POST /v1/bookings/{id}/reschedule` (atomic, idempotent), `DELETE /v1/resources/{id}`
(soft delete), `GET /metrics` (Prometheus counters and latency histogram), and `bookingd sweep
[--outbox-retention-days N]` for maintenance. `bookingd serve` also accepts runtime controls
(limits, hold TTLs, `--log-format json`, `--otel-endpoint` for OTLP traces, and
`--otel-metrics-endpoint` / `--otel-logs-endpoint` for OTLP metrics and logs), all with matching
`BOOKING_*`/`LOG_FORMAT` environment variables (or the standard signal-specific `OTEL_*` endpoint
variables), plus
an optional in-process per-tenant rate limiter (`--rate-limit-rps`, `--rate-limit-burst`,
returning `429 rate_limited` with `Retry-After` and `RateLimit-Limit`/`RateLimit-Remaining`/
`RateLimit-Reset` headers when enabled), and `bookingd api-key create|list|rotate|revoke`. Every
response carries `x-request-id` (and `traceparent` when tracing is enabled; a valid incoming W3C
`traceparent` becomes the parent of the request span). Backup/restore, tuning, observability and
security notes
live in [`docs/06-operations.md`](docs/06-operations.md).

## Reference product: Pista Pádel Club

![Pista Pádel Club booking UI](docs-site/src/assets/pista-padel.png)

[`examples/padel-club/`](examples/padel-club/README.md) is a complete vertical product reference on
top of `bookingd` + `booking-kit-companion`:

- a polished static booking UI served by a zero-dependency Node product API (catalog, slots with
  product prices, checkout, booking lookup/cancel, front-desk admin view);
- product rules kept in the product layer: three padel courts with 07:00–23:00 `Europe/Madrid`
  schedules seeded in `bookingd`, 60/90-minute off-peak/peak pricing and a simulated card payment
  (`4242 4242 4242 4242`) around the `hold → confirm` flow;
- companion webhooks and reminders verified with HMAC-SHA256 (rotation lists included) and shown
  in the admin view, plus a full Compose stack (PostgreSQL 18 + `bookingd:1.3.0` +
  `companion:0.3.0` + product) and an end-to-end test (`node --test
  examples/padel-club/test/product.test.mjs`) that runs in CI.

Start it with `docker compose up` from `examples/padel-club/` or run it locally without Docker —
see [`examples/padel-club/README.md`](examples/padel-club/README.md).

## Vertical examples

The same kernel powers five very different businesses; `crates/booking-examples` contains a
runnable, deterministic example for each one (real SQLite store, fixed clock, sequential ids):

```sh
cargo run -p booking-examples -- hotel       # room-type pool, stay-length availability, quote snapshot
cargo run -p booking-examples -- salon       # staff calendar, 15m slot grid, buffers, reschedule
cargo run -p booking-examples -- restaurant  # 3-table pool, lunch/dinner windows, party sizes
cargo run -p booking-examples -- court       # back-to-back half-open slots, duration bounds
cargo run -p booking-examples -- rental      # stock pool, batch pickup calendar, hold release
cargo run -p booking-examples -- all
```

Each example is documented step by step — mapping table, kernel calls, captured output, what
stays in the product and adoption tips — in
[`docs/07-verticals.md`](docs/07-verticals.md). The tests in
`crates/booking-examples/tests/scenarios.rs` assert the documented output markers on every CI
run. `crates/booking-core/tests/properties.rs` adds `proptest` properties for capacity sweeps,
interval merging and DST day lengths.

## Demo app

[`demo/`](demo/README.md) contains a small reference product: a static salon booking UI (plain
HTML/CSS/JS, no build step) and a zero-dependency Node launcher that runs `bookingd` on a
temporary SQLite database, seeds two stylists and proxies the API same-origin.

```sh
cargo build -p booking-http --locked
node demo/run.mjs            # UI + API on http://127.0.0.1:5173
node demo/run.mjs --smoke    # headless smoke test (also run in CI)
```

It walks through slot search, a 10-minute hold, confirmation, cancellation, the bookings list and
the outbox feed. Data and the demo API key are temporary and removed on exit. See
[`demo/README.md`](demo/README.md).

## Companion service

[`booking-kit-companion`](https://github.com/manustik/booking-kit-companion) is a small,
zero-dependency Go service that consumes the outbox over HTTP: pre-booking reminders, signed
webhooks with exponential-backoff retries and a dead-letter queue, an iCal feed of confirmed
bookings and a JSON admin API. It lives in its own repository and is optional — `bookingd` does
not depend on it.

## Verify locally

```sh
cargo test --workspace --locked
cargo test -p booking-http --locked
cargo run -p booking-examples -- all
cargo run -p booking-examples --example embed --locked
node demo/run.mjs --smoke
cargo build -p booking-http --locked
node scripts/load-test.mjs --bookingd target/debug/bookingd --requests 400 --concurrency 16
node scripts/restore-drill.mjs --bookingd target/debug/bookingd
cargo bench -p booking-core --bench core -- --quick
cargo bench -p booking-http --bench http -- --quick
node scripts/sbom.mjs --target x86_64-unknown-linux-gnu --output sbom.cdx.json
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all -- --check
cargo doc --no-deps --workspace --locked
node scripts/build-llms.mjs --check
mdbook build docs-site          # requires mdBook 0.5.4; output is gitignored in docs-site/book

# Contract check / regeneration:
cargo test -p booking-http --test api openapi_document_matches_committed_contract
# UPDATE_OPENAPI=1 cargo test -p booking-http --test api openapi_document_matches_committed_contract

# PostgreSQL conformance + HTTP backend (optional locally; always runs in CI):
TEST_DATABASE_URL=postgres://postgres:postgres@localhost:5432/booking_test \
  cargo test -p booking-store-postgres --locked
TEST_DATABASE_URL=postgres://postgres:postgres@localhost:5432/booking_test \
  cargo test -p booking-http --features store-postgres --locked
```

## Documentation

The guides in `docs/` are also published as a searchable mdBook site:
**<https://manustik.github.io/booking-kit/>** (built from `docs-site/` and deployed to GitHub Pages
on every push to `main`).

1. [Scope and non-goals](docs/01-scope.md)
2. [Domain model](docs/02-domain-model.md)
3. [Public API (Rust + HTTP)](docs/03-public-api.md)
4. [PostgreSQL schema](docs/04-postgres-schema.md)
5. [Roadmap and governance](docs/05-roadmap.md)
6. [Operations guide](docs/06-operations.md)
7. [Vertical examples and adoption patterns](docs/07-verticals.md)
8. [Migration guide: 0.x to 1.0](docs/08-migration.md)
9. [Using booking-kit with LLMs and agents](docs/09-llm-guide.md)
10. [Embedding and custom stores](docs/10-embedding.md)

### Using booking-kit with LLMs and agents

The repository ships machine-friendly documentation for coding assistants, agents and tool-using
LLMs:

- [`llms.txt`](llms.txt) - concise index of every guide and contract with agent-focused one-liners
  (also served at <https://manustik.github.io/booking-kit/llms.txt>).
- [`llms-full.txt`](llms-full.txt) - one-file bundle of the README, `AGENTS.md` and `docs/01-10`
  for large-context models (<https://manustik.github.io/booking-kit/llms-full.txt>).
- [`openapi.json`](openapi.json) - exact HTTP contract, served at
  <https://manustik.github.io/booking-kit/openapi.json>.
- [`docs/09-llm-guide.md`](docs/09-llm-guide.md) - copy-paste system prompt, verified curl recipes,
  function-calling tool schemas, error-handling policy and safety guardrails.
- [`AGENTS.md`](AGENTS.md) - commands, design rules and workflow for AI coding agents editing this
  repository.

After editing docs or `openapi.json`, regenerate the bundles with `node scripts/build-llms.mjs`
(CI checks `--check`).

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
- `main` is protected: PR required, required checks `ci`, `coverage`, `msrv`,
  `conformance (ubuntu-latest)`, `conformance (windows-latest)`, `postgres`, `postgres 15`,
  `postgres 16`, `postgres 18`, `cargo-deny`, `fuzz`, `bench`, `docker` and `dependency-review`,
  linear history, no force pushes or deletions. Dependencies are bumped weekly by Dependabot;
  OpenSSF Scorecard and a `cargo-deny` security audit run weekly (and on pushes to `main` for
  Scorecard), uploading SARIF to code scanning; mutation testing (`cargo-mutants`, scheduled
  weekly / manual) runs in a matrix over core availability, schedule and service logic plus HTTP
  error mapping, uploading a report artifact per module. Workflow actions are pinned to commit SHAs
  with `persist-credentials: false` and least-privilege `permissions`. The `ci` job runs tests via
  `cargo-nextest` (+ doctests), a read-path load smoke test (`scripts/load-test.mjs`) against a
  freshly started `bookingd`, and a SQLite backup/restore drill (`scripts/restore-drill.mjs`);
  `coverage` enforces a minimum line coverage (80%) with `cargo-llvm-cov` and uploads the lcov report.

## License

[Apache-2.0](LICENSE).
