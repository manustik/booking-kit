# 05 · Roadmap and governance

## 1. Repository layout

```text
booking-kit/
|-- Cargo.toml                  # [workspace] + workspace lints and dependencies
|-- crates/
|   |-- booking-core/           # pure domain, engine, service layer, Store port
|   |-- booking-store-memory/
|   |-- booking-store-sqlite/
|   |-- booking-store-postgres/
|   |-- booking-conformance/    # shared test suite (not published)
|   |-- booking-http/           # lib + bookingd binary
|   `-- booking-examples/       # vertical examples (not published)
|-- fuzz/                       # cargo-fuzz workspace (excluded from the main workspace)
|-- docs/                       # 01-scope .. 08-migration
|-- openapi.json                # committed contract for bookingd
|-- Dockerfile
|-- docker-compose.yml
|-- CHANGELOG.md
|-- CONTRIBUTING.md
|-- CODE_OF_CONDUCT.md
|-- SECURITY.md
|-- LICENSE                     # Apache-2.0
`-- .github/workflows/ci.yml, publish.yml (+ issue/PR templates)
```
## 2. Milestones

Each milestone ends with a tagged release on crates.io; `bookingd` also builds and smoke-tests its
Docker image in CI.

### v0.1.0 — Pure core + memory store — **implemented**

Crates in this repo: `booking-core`, `booking-store-memory`, `booking-conformance`.
Delivered: workspace + lints, domain types, resource/schedule validation, DST-aware schedule
resolution (Europe/Andorra, America/New_York, Australia/Lord_Howe in the suite), capacity sweep,
slot generation, batch availability, service layer, `Store` port, memory store with serialized
write transactions, and the conformance suite (lifecycle, capacity pools, multi-resource
atomicity, events, pagination, parallel no-overbooking race).

**Deliverables**

- Workspace, lints (`#![forbid(unsafe_code)]`), clippy `-D warnings`, rustfmt, docs with
  `-D warnings`.
- `booking-core`: ids, time types, `Resource`/`ResourcePolicy`, `Schedule`, `Allocation`, `Hold`,
  `Booking`, errors, schedule resolution (DST policy), capacity sweep, slot generation, batch
  availability, service layer, `Store` port.
- `booking-store-memory`: reference implementation using the same transaction contract.
- `booking-conformance`: first version of the shared test suite (validation, schedule resolution
  across `Europe/Andorra`, `America/New_York`, `Australia/Lord_Howe`, slots, holds, bookings,
  events).
- `cargo doc` with examples on every public item.

**Definition of done:** `cargo test --workspace`, `clippy -D warnings`, `fmt --check` green on
Linux/macOS/Windows; docs build without warnings; crates publishable.

### v0.2.0 — Durable stores — **implemented**

Delivered:

- `booking-store-sqlite`: WAL, `BEGIN IMMEDIATE` write transactions, embedded migrations,
  STRICT tables, lazy expiration, conformance test.
- `booking-store-postgres`: embedded migrations (btree_gist + `EXCLUDE USING gist` over
  materialized unit rows), resource row locks sorted by id, lazy expiration, schema-isolated
  conformance test (`TEST_DATABASE_URL`), `tls-rustls-ring` for managed Postgres.
- `booking-core` inserts the owning hold/booking before its allocation rows (FK ordering).
- CI job `postgres` (PostgreSQL service container) in addition to `ci` and `msrv`.
- Additional quality items originally listed here (proptest coverage of sweep/DST math, cargo-fuzz
  targets, Criterion benchmarks) move to v0.2.x/v0.4 as non-blocking hardening tasks.

**Definition of done:** all three stores pass the same conformance suite (`memory` and `sqlite` in
the main `ci` job, `postgres` in its own job); `msrv` job green.

### v0.3.0 — `bookingd` reference server — **implemented**

Delivered:

- `booking-http` (`bookingd` binary + reusable axum router): `AuthTenant` bearer API-key extractor
  (SHA-256 hashes at rest, `bookingd api-key create`), problem+json error mapping for every domain
  and store error, idempotency keys (24 h TTL, replay header, conflict/in-progress, 60 s stale
  reclaim, release on failure, state in `idempotency_keys`), cursor pagination, all endpoints from
  `docs/03-public-api.md`, `/healthz` and `/readyz`, 64 KiB request body limit, graceful shutdown.
- Storage features: `store-sqlite` (default) and `store-postgres`; the same code serves both,
  selected by `DATABASE_URL` scheme. Server tables are created at startup (`CREATE TABLE IF NOT
  EXISTS`) in the same database.
- Committed `openapi.json` generated with utoipa 6 from the handlers; the `api` test fails on drift
  (regenerate with `UPDATE_OPENAPI=1`).
- `Dockerfile` (multi-stage, non-root, TLS roots, PostgreSQL + SQLite features) and
  `docker-compose.yml` (PostgreSQL 17 with healthcheck + bookingd). CI job `docker` builds the
  image, runs it against PostgreSQL and smoke-tests `api-key create`, resource creation and
  schedule upsert with real HTTP requests.
- Tests: `tests/api.rs` (9 integration tests over the SQLite backend: auth, tenant isolation,
  full hold→confirm→cancel flow, idempotency replay/conflict/release, expiry, validation errors,
  filters/pagination, OpenAPI drift, raw TCP smoke test), `tests/cli.rs` (API-key CLI + hashed
  storage check), `tests/postgres_backend.rs` (HTTP flow + idempotency against PostgreSQL).
- Vertical example binaries are deferred to v0.3.x / v0.4 (non-blocking quality work).

**Definition of done met:** `docker build` + container against PostgreSQL passes in CI; HTTP
integration tests cover every endpoint and error class; all checks green.

### v0.4.0 — Operations and extensions — **implemented**

Delivered:

- **Reschedule**: `BookingService::reschedule_booking` + `StoreTx::{deactivate_booking_allocations,
  update_booking_reschedule}` + `booking.rescheduled` event (`{ booking, previous_allocations }`).
  Atomic swap inside one transaction, self-exclusion from capacity, rollback leaves old
  allocations and emits no event. HTTP `POST /v1/bookings/{id}/reschedule` with `Idempotency-Key`.
  New conformance scenario `rescheduling_lifecycle` (release old slot, block new slot, failed
  reschedule rollback, outside schedule, overlapping request, terminal states, tenant isolation).
- **Soft delete**: `DELETE /v1/resources/{id}` sets `active = false` (idempotent); existing holds
  and bookings stay valid, new ones get `422 resource_inactive`. No hard delete in the API.
- **Maintenance**: `Backend::sweep` + `bookingd sweep [--outbox-retention-days N]` — purges
  expired holds in a transaction, deletes expired idempotency keys, optionally prunes old outbox
  events; returns counts.
- **Observability**: `GET /metrics` Prometheus text counters (`bookingd_http_requests_total`,
  `bookingd_http_responses_total{class=...}`) + one structured `http_request` log line per request
  (method, path, status, elapsed_ms).
- **Operations docs**: [`docs/06-operations.md`](06-operations.md) — backends, reschedule/resource
  lifecycle, sweep, metrics, structured logs, tuning (pool, locks, SQLite single writer, timeouts),
  SQLite/Postgres backup & restore, security checklist and current limitations.
- Tests: conformance 9th scenario (all stores incl. PostgreSQL CI), HTTP tests for reschedule
  (idempotency replay, old slot free, new slot blocked, failed reschedule no-op/no event, terminal
  transition), soft delete, metrics counters, sweep pruning, CLI `sweep`, OpenAPI drift.
- Deferred to v0.5+: `QuoteProvider` hook, pluggable ID/clock generators, proptest/fuzz/Criterion
  hardening, vertical example binaries, API key revoke CLI, release automation (crates.io token
  pending).

### v0.5.0 — Extension points — **implemented**

Delivered:

- **`QuoteProvider` pricing hook**: `QuoteProvider` trait + `QuoteRequest { tenant_id,
  booking_id, allocations, metadata }` and opaque `QuoteSnapshot(serde_json::Value)`. Enabled with
  `BookingService::with_quote_provider`. The provider is called before persisting a hold, a direct
  booking or a reschedule; the snapshot is stored on `Hold.quote` / `Booking.quote` (new nullable
  `quote` columns in holds/bookings via `0002_quotes.sql` in SQLite and PostgreSQL), included in
  events and returned by the API. Confirming a hold copies the hold snapshot to the booking;
  rescheduling recomputes it when a provider is configured (otherwise the previous snapshot is
  preserved). `Error::QuoteRejected` aborts the operation (nothing persisted, no event) and maps to
  HTTP `422 quote_rejected`.
- **Pluggable identifiers**: `IdGenerator` trait (resource, hold, booking, event ids) with default
  `UuidV7Generator`; `BookingService::with_id_generator` for deterministic tests/integrations.
  Clock injection (`Clock`/`SystemClock`) was already available.
- **API-key revocation**: `Backend::revoke_api_key(tenant, key_id, now)` and
  `bookingd api-key revoke --tenant <uuid> --id <uuid>`; revoked keys stop authenticating
  immediately.
- Tests: conformance scenario `quote_provider_and_id_generator` (snapshots on hold/confirm/direct
  booking/reschedule, rejection leaves no allocation/event, deterministic ids, no-provider
  behaviour and snapshot preservation), HTTP `quote_provider_snapshots_over_http`, CLI revocation
  flow; OpenAPI regenerated for 0.5.0.
- Deferred to v0.6.0: vertical example binaries, proptest/fuzz/Criterion hardening, webhook
  subscription/delivery (explicitly out of scope of the Rust kernel), optional web dashboard.

### v0.6.0 — Vertical examples and property tests — **implemented**

Delivered:

- **`booking-examples`** (`publish = false`): five runnable vertical scenarios on a real temporary
  SQLite store with a fixed clock and sequential ids (`crates/booking-examples/src/lib.rs`):
  - `hotel`: room-type capacity pool (4), 24/7 schedule with a closed-date exception, batch
    `check_availability` for stay-length intervals (check-in 15:00 / check-out 12:00 local),
    `HotelQuoteProvider` (nights × rate + tax), pool exhaustion, cancellation freeing capacity.
  - `salon`: staff resource with weekly shifts, 15-minute slot grid, 10-minute cleanup buffer,
    `SalonQuoteProvider` (service + long-hair surcharge), reschedule with re-quote and preserved
    booking metadata.
  - `restaurant`: 3-table capacity pool (`table_4`), daily lunch/dinner windows, 90-minute turns,
    party sizes via `units`, between-services `outside_schedule`, freed unit resold.
  - `court`: exclusive court, `min_duration=60m`/`max_duration=90m`, back-to-back half-open
    bookings, overlap rejection and `duration_not_allowed`.
  - `rental`: 2-unit e-bike stock pool, `max_advance=90 days`, batch pickup-calendar availability
    checks, hold reservation/release and cancellation.
  - CLI `cargo run -p booking-examples -- <hotel|salon|restaurant|court|rental|all>` prints
    deterministic reports; `tests/scenarios.rs` runs all five on SQLite and asserts documented
    markers so CI keeps docs and behaviour in sync.
- **`docs/07-verticals.md`**: per-vertical mapping tables, kernel calls, captured output,
  product-side responsibilities and adoption tips, plus shared patterns (`find_slots` vs
  `check_availability`, pools vs individual units, holds, QuoteProvider, events, DST, deterministic
  tests) and a checklist for writing a new vertical.
- **`proptest` properties** (`crates/booking-core/tests/properties.rs`): `peak_usage` matches a
  brute-force occupancy sweep; `merge_ranges` is sorted, disjoint, covers inputs and preserves
  coverage at every boundary/midpoint; full-day schedule windows over 2024–2027 in UTC,
  Europe/Andorra, America/New_York and Australia/Lord_Howe resolve to exactly one
  midnight-to-midnight window with valid 23–25 h DST day lengths.
- README and docs updated with the vertical examples section.

Deferred to v1.0.0: `cargo-fuzz` targets, Criterion benchmarks, WebSocket/SSE dashboard, plugin
crate layout.

### v1.0.0 - Stability - **implemented**

Delivered:

- **Public API frozen under semver.** Extensible public enums are `#[non_exhaustive]`
  (`HoldStatus`, `BookingStatus`, `EventKind`, `UnavailableReason`, `IdempotencyBegin`); `docs/03`
  documents the stable Rust + HTTP surface; migration guide in `docs/08-migration.md`.
- **Security review and hardening of `bookingd`:**
  - request bodies over 64 KiB return `413 payload_too_large` as `application/problem+json`
    (documented in OpenAPI for every endpoint with a body);
  - `ServiceConfig` limits `max_query_range` (default 31 days) and `max_allocation_duration`
    (default 366 days), schedule-resolution cap `MAX_SCHEDULE_RESOLUTION_DAYS` (3660 days) and
    existing collection/field limits are tabulated with threat-model guidance in `docs/06`;
  - `sqlx` upgraded 0.8.6 -> 0.9.1 with `libsqlite3-sys` 0.39.1 (SQLite 3.54.1), fixing
    RUSTSEC-2026-0459 / CVE-2026-119375; store SQL built from static fragments audited and wrapped
    in `sqlx::AssertSqlSafe`; **MSRV raised to 1.94** (sqlx 0.9.1);
  - conformance scenario and HTTP tests covering batch, metadata, allocation, query-range and
    body-size limits.
- **Conformance matrix:** Ubuntu and Windows on every PR/push (`conformance`), PostgreSQL
  15/16/17 (`postgres`, `postgres 15`, `postgres 16`), `cargo-deny`, and the fuzz smoke job. macOS
  conformance (`conformance (macos-latest)`) is opt-in via `workflow_dispatch` with `macos=true`
  because GitHub-hosted macOS runners can queue for a long time; run
  `cargo test --workspace --locked` locally on macOS as well.
- **Fuzzing and benchmarks:** `fuzz/` cargo-fuzz workspace with `schedule_parse_validate`,
  `policy_parse_validate` and `allocation_request_parse`; Criterion benchmarks for `peak_usage`,
  `merge_ranges` and `resolve_schedule_windows` (`cargo bench -p booking-core --bench core`), plus
  in-process `booking-http` router benchmarks for `GET /v1/resources` and
  `POST /v1/availability/slots` against temporary SQLite
  (`cargo bench -p booking-http --bench http`).
- **Docs:** migration guide `docs/08-migration.md`, stable API docs, operations security and
  limits tables, vertical guide, updated README/roadmap/CHANGELOG.

Delivered after 1.0 (see below): reference demo app, mdBook docs site, the Go companion and
release-plz release PR automation. Still deferred: WebSocket/SSE dashboard and plugin crate layout.

### After v1.0 - Adoption and ecosystem

- `demo/` reference product: static salon booking UI + zero-dependency Node launcher over
  `bookingd` (slot search, 10-minute hold, confirm/release, cancel, bookings, outbox feed; headless
  `--smoke` check in CI). Delivered.
- Docs site: mdBook (`docs-site/`, mdBook 0.5.4) built and deployed to GitHub Pages by
  `.github/workflows/docs.yml` at <https://manustik.github.io/booking-kit/>. Delivered.
- Go companion: <https://github.com/manustik/booking-kit-companion>. Delivered.

### After v1.0 - Go companion (separate repo) - **implemented**

A deliberately small Go project consuming `booking-kit` events: reminder scheduling, signed
outbound webhooks with retries/backoff/DLQ, iCal feed export. Chosen for Go practice and because it
is a real automation pain; not part of the Rust kernel.

Delivered at <https://github.com/manustik/booking-kit-companion> (Go 1.24+, no third-party Go
modules): cursor-based polling of `GET /v1/events` with persisted state; 24h/1h reminders with
cancel/reschedule handling; HMAC-SHA256 signed webhooks with exponential backoff, dead-letter queue
and `POST /api/dlq/{id}/retry`; RFC 5545 iCal feed of confirmed bookings; JSON admin API with
optional bearer tokens; JSON atomic state file; unit tests with `-race`, CI on Go 1.24 and stable,
and an end-to-end run against `bookingd` (events, signed webhooks, injected failure → DLQ → retry,
iCal).

## 3. Versioning and release process

- Semver for every crate. Pre-1.0: minor bumps may break, always listed under `### Breaking` in
  `CHANGELOG.md`. Post-1.0: no breaking changes without a major.
- **Release PR automation:** `.github/workflows/release-plz.yml` runs `release-plz release-pr` on
  every push to `main`, configured by `release-plz.toml`. From Conventional Commits since the last
  tag it keeps one release PR open with the next workspace version (`Cargo.toml` +
  `Cargo.lock`) and the root `CHANGELOG.md` (aggregated from the five published crates, compare
  links use the single `vX.Y.Z` tag). Do not edit `CHANGELOG.md` by hand for unreleased changes:
  PR titles (squash-merge subjects) must be Conventional Commits such as `feat(http): ...`,
  `fix(core): ...` or `feat(core)!: ...`.
- The release PR carries CI checks when the optional `RELEASE_PLZ_TOKEN` secret (fine-grained PAT
  with Contents and Pull requests read/write) is configured; with the default `GITHUB_TOKEN` the
  PR is still created, but its checks only run after closing and reopening it once. Because
  `openapi.json` embeds `info.version`, the release branch must also regenerate the committed
  contract (`UPDATE_OPENAPI=1 cargo test -p booking-http --test api openapi_document_matches_committed_contract`)
  and push it as a maintainer, which triggers the PR checks. Tagging and publishing remain manual
  (`vX.Y.Z` tag + `publish.yml`) because `publish.yml` is the crates.io Trusted Publisher workflow
  and tags pushed by `GITHUB_TOKEN` do not trigger other workflows.
- Publish order on release: `booking-core` → stores → `booking-http`; CI uses `cargo publish
  --dry-run` for all crates before tagging.
- Tags: `vX.Y.Z`. Crates.io tokens and registry credentials are secrets → register them in the
  global sensitive-data registry (`DATOS_SENSIBLES.md`) when created; never commit them.
- MSRV is pinned in `Cargo.toml` (`rust-version`), tested in CI and raised only with a documented
  release note (1.94 since 1.0.0, required by sqlx 0.9.1).
- `docs.rs` metadata: `all-features = false`, explicit feature list, docs build checked in CI.

## 4. Open-source governance

- **License:** `Apache-2.0` (`LICENSE`).
- **Contributions:** DCO sign-off (`git commit -s`), no CLA (inbound = outbound). Rules and
  workflow are in `CONTRIBUTING.md`.
- **Code of conduct:** Contributor Covenant 2.1 (`CODE_OF_CONDUCT.md`).
- **Security:** `SECURITY.md` with GitHub private vulnerability reporting; no real customer data or
  secrets in tests/fixtures; fuzz targets in `fuzz/` cover schedule, policy and allocation parsing;
  `cargo-deny` tracks advisories and license policy.
- **Issue/PR templates:** `.github/ISSUE_TEMPLATE/*` and `.github/PULL_REQUEST_TEMPLATE.md`.
- **Ownership:** `.github/CODEOWNERS` assigns `@manustik`.
- **Dependencies:** Dependabot (cargo + GitHub Actions, weekly) and `deny.toml` for `cargo deny
  check` (license allow-list, bans, registry sources).
- **Repository rules on `main`:** pull request required, linear history (no merge commits),
  conversation resolution required, no force pushes, no branch deletion, and required checks `ci`,
  `msrv`, `conformance (ubuntu-latest)`, `conformance (windows-latest)`, `postgres`,
  `postgres 15`, `postgres 16`, `cargo-deny`, `fuzz` and `docker`.
- **CI (`.github/workflows/ci.yml`):** required jobs and opt-in macOS run:
  - `ci` on the **canonical toolchain 1.100.1**: `rustfmt --check`, `clippy --locked -- -D
    warnings`, `cargo test --workspace --locked`, `cargo doc --no-deps --locked` with
    `RUSTDOCFLAGS=-D warnings`;
  - `msrv` on **1.94.0**: `cargo test --workspace --locked` (guards `rust-version` in `Cargo.toml`);
  - `conformance` on **Ubuntu and Windows**; `conformance (macos-latest)` is opt-in via
    `workflow_dispatch` with `macos=true` (GitHub-hosted macOS runners can queue for a long time);
  - `postgres` on **1.100.1** with a PostgreSQL 17 service container: conformance suite for
    `booking-store-postgres` plus `booking-http --features store-postgres` (SQLite router suite and
    PostgreSQL backend HTTP flow) using `TEST_DATABASE_URL`; `postgres 15` and `postgres 16` run
    the same suites against older supported majors;
  - `cargo-deny` checks licenses, advisories, bans (`allow-wildcard-paths` for workspace test
    helpers) and registry sources via `deny.toml`;
  - `fuzz` installs `cargo-fuzz` 0.13.2 and nightly and smoke-runs each target with
    `-runs=1000 -max_len=4096`;
  - `docker` on `ubuntu-latest` with PostgreSQL 17: builds the `bookingd` image, runs it against
    PostgreSQL, checks `/readyz`, creates an API key through the container and smoke-tests
    authenticated `POST /v1/resources` and `PUT /v1/resources/{id}/schedule` over real HTTP.
  Minimal `contents: read` permissions and per-ref concurrency cancellation. No
  `rust-toolchain.toml` is committed so each contributor uses their host's default toolchain;
  canonical pinning lives in CI.
- **"Good first issue"** labels for DST edge cases, store adapters, docs examples.
- **Release cadence:** small, frequent; one flagship repo, issues triaged weekly. Crates.io tokens,
  Dependabot secrets and registry credentials are secrets: register them in the global
  sensitive-data registry (`DATOS_SENSIBLES.md`) when created and never commit them.

## 5. Decisions (resolved before v0.1.0)

| # | Decision | Resolution |
|---|---|---|
| 1 | Crate and repository naming | Repository: `github.com/manustik/booking-kit` (umbrella/workspace name). Crates use the `booking-*` prefix: `booking-core`, `booking-store-memory`, `booking-store-sqlite`, `booking-store-postgres`, `booking-http`, `booking-conformance`. Re-check crates.io availability before the first publish; avoid `bookingkit` (existing brand). |
| 2 | License | **Apache-2.0** (`LICENSE`). |
| 3 | Date/time library | **`jiff` 1.x** with `serde` feature. |
| 4 | Async traits in the store port | **`async-trait`** (object-safe `Box<dyn StoreTx>`). |
| 5 | SQLite in the first durable release | Delivered: SQLite and PostgreSQL stores ship with embedded migrations and pass the shared conformance suite (and the HTTP backend tests). |
| 6 | OpenAPI tooling | Delivered: `utoipa`-generated `openapi.json` committed and checked for drift in CI. |
| 7 | Telemetry | Delivered: `tracing` logs and Prometheus `/metrics` in `bookingd`. |

## 5b. Implementation notes (v0.1.0)

- MSRV raised to 1.89 (required by `uuid` 1.30 with the `v7` feature); edition 2024.
- `Timestamp` is re-exported from `booking-core` so store crates do not need a direct `jiff`
  dependency.
- Lazy expiry sets `ended_at = expires_at` (logical expiry instant), not the purge time.
- `ServiceConfig` also carries `default_page_size` (50) and `max_page_size` (200).

## 6. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Scope creep into vertical features (pricing, deposits, OTA) | The non-goals table in `01-scope.md` is the gate; new features need a "generic for ≥2 verticals" argument |
| DST bugs | Explicit policy, dedicated test matrix, property tests, fuzz targets |
| Overbooking via races | DB exclusion constraint + row locks + race tests in CI on real Postgres/SQLite |
| Solo-maintainer fatigue | Small surface, strong docs, conformance suite as safety net, no promise of rapid community support |
| API instability before 1.0 | Semver discipline, `#[non_exhaustive]`, changelog, keep public types minimal |
| Name conflict | Resolve decision #1 before the first publish, not after |
