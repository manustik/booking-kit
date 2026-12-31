# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Before 1.0, minor releases may contain breaking changes; they are always listed under
`Changed` / `Removed`.

## [Unreleased]

## [1.4.1](https://github.com/manustik/booking-kit/compare/v1.4.0...v1.4.1) - 2026-12-31

### Other

- add concurrency transition races and expand mutation testing matrix ([#66](https://github.com/manustik/booking-kit/pull/66))

## [1.4.0](https://github.com/manustik/booking-kit/compare/v1.3.0...v1.4.0) - 2026-12-31

### Added

- *(release)* generate CycloneDX SBOMs for binaries and raise coverage gate ([#65](https://github.com/manustik/booking-kit/pull/65))
- *(http)* harden rate limiting, trace propagation and API key lifecycle ([#63](https://github.com/manustik/booking-kit/pull/63))
- *(http)* add optional OTLP metrics and logs export ([#61](https://github.com/manustik/booking-kit/pull/61))
- *(http)* add in-process Criterion benchmarks ([#55](https://github.com/manustik/booking-kit/pull/55))

### Other

- add embedding and custom store guide ([#64](https://github.com/manustik/booking-kit/pull/64))
- add social card, Open Graph tags and Pista Padel screenshot ([#39](https://github.com/manustik/booking-kit/pull/39))

## [1.3.0] - 2026-12-29

Distribution, observability stack, quality gates and a complete reference product (additive minor
release; no breaking changes).

### Added

- **Reference product — Pista Pádel Club** (`examples/padel-club/`): a complete vertical product on
  `bookingd` + `booking-kit-companion` with a static booking UI, zero-dependency Node product API
  (catalog, priced availability, `hold → simulated card payment → confirm`, reference lookup and
  idempotent cancellation, admin day view + companion notifications), HMAC-verified webhook and
  reminder hooks, Docker Compose stack (PostgreSQL 18 + `bookingd:1.3.0` + `companion:0.3.0`),
  README and a CI-run end-to-end test (`node --test examples/padel-club/test/product.test.mjs`).
- **Distribution**: every `v*` tag now publishes `bookingd` release binaries for Linux
  (x86_64/aarch64), macOS (aarch64/x86_64) and Windows (x86_64) with `SHA256SUMS` and build
  provenance attestations, and a multi-arch (`linux/amd64`, `linux/arm64`) container image with
  SBOM, provenance attestations and a keyless cosign signature. Verification commands and the
  release checklist are documented in `docs/06-operations.md`.
- **Quality gates**: `coverage` CI job (`cargo-llvm-cov`, lcov artifact, `--fail-under-lines 60`,
  job summary), `cargo-nextest` + doctests in the `ci` job (`.config/nextest.toml`), PostgreSQL 18
  added to the CI matrix, weekly `Security audit` workflow (`cargo-deny`), weekly/manual
  `Mutation testing` workflow (`cargo-mutants`, report artifact), and a CI-run SQLite backup/restore
  drill (`scripts/restore-drill.mjs`) documented in the operations runbook.
- **Local observability stack**: `observability/` adds a Compose overlay with Prometheus (scrape +
  alert rules), Grafana (provisioned `bookingd overview` dashboard), Tempo + OpenTelemetry
  Collector (OTLP traces) and Loki + Grafana Alloy (JSON Docker logs), with documentation and CI
  validation of the Compose overlay and Prometheus config/rules.
- **LLM/agent documentation**: `docs/09-llm-guide.md` (system prompt, verified HTTP recipes,
  function-calling tool schemas, error-handling policy, safety guardrails and Rust embedding
  notes), `AGENTS.md` for coding agents working in the repository, and generated `llms.txt` /
  `llms-full.txt` bundles (also published on the docs site together with `openapi.json`).
  `scripts/build-llms.mjs` regenerates them and `--check` runs in CI and the docs workflow.

## [1.2.0] - 2026-12-28

Observability, request/trace correlation, optional OpenTelemetry OTLP tracing and CI/security
hardening (additive minor release; no breaking changes).

### Added

- **Request and trace correlation**: every `bookingd` response carries `x-request-id` (safe
  client-supplied values echoed, otherwise a UUID); structured logs include `request_id` and, with
  tracing enabled, `trace_id`. Responses carry a W3C `traceparent` header when OTLP trace export is
  active.
- **Latency histogram**: `GET /metrics` now exports `bookingd_http_request_duration_seconds`
  (Prometheus histogram buckets, `_sum`, `_count`) in addition to the request/status counters.
- **Optional OpenTelemetry tracing (`otel` Cargo feature, default on)**: `bookingd serve
  --otel-endpoint <url>` / `BOOKING_OTEL_ENDPOINT` or the standard `OTEL_EXPORTER_OTLP_ENDPOINT` /
  `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` environment variables enable OTLP/HTTP protobuf trace export.
  Each HTTP request produces an `http_request` server span and each store round trip a child
  `store.query` span (`db.system`, `db.operation.name`, no SQL text or bodies). Pending spans are
  flushed on graceful shutdown. Build with `--no-default-features --features store-sqlite` to omit
  the OpenTelemetry dependencies.

### Security / CI

- All GitHub Actions in workflows are pinned to commit SHAs with `persist-credentials: false` and
  least-privilege permissions; added OpenSSF Scorecard (weekly + `main`, SARIF upload) and
  Dependency Review workflows.
- Fuzzing adds `resource_parse_validate` and `availability_sweep` targets (5 targets, 2000 runs
  each in CI); Criterion benchmarks run in CI in `--quick` mode; `scripts/load-test.mjs` adds a
  zero-dependency read-path load smoke test of `bookingd` to CI.

## [1.1.0] - 2026-12-28

Operational controls, optional rate limiting, JSON logs and documentation polish (additive minor
release; no breaking changes).

### Added

- **`bookingd serve` runtime controls** (all with matching env vars): `--max-hold-ttl-ms`
  (`BOOKING_MAX_HOLD_TTL_MS`), `--default-hold-ttl-ms`, `--max-allocations`,
  `--max-slot-limit`, `--max-availability-batch`, `--max-page-size`, `--max-query-range-ms`,
  `--max-allocation-duration-ms`, plus global `--log-format json` (`LOG_FORMAT`) for structured
  JSON logs. Invalid/zero limits and `default_hold_ttl > max_hold_ttl` are rejected at startup.
- **Optional per-tenant rate limiting**: `RateLimiter` / `RateLimitDecision`,
  `AppState::with_rate_limiter` and `build_router_with_rate_limit`; `bookingd serve
  --rate-limit-rps` / `--rate-limit-burst` (default burst = RPS). Exhausted tenant buckets return
  `429 rate_limited` problem+json with `Retry-After`; health endpoints and `/metrics` are exempt;
  disabled by default. OpenAPI documents `429` on all `/v1` endpoints.
- `docs/06-operations.md`: runtime-controls table, rate-limiting section,
  `booking-kit-companion` automation section; `docs/03` rate-limit conventions; docs landing page
  architecture diagram and use cases.
- Published crate `homepage` metadata now points at the documentation site.

## [1.0.1] - 2026-12-28

Documentation, adoption and metadata release; no runtime or API changes.

### Added

- `demo/`: reference product demo - a static salon booking UI (HTML/CSS/JS, no build step) plus a
  zero-dependency Node launcher (`node demo/run.mjs`) that runs `bookingd` on an ephemeral SQLite
  database, seeds two stylists and proxies `/v1` same-origin. Covers slot search, 10-minute hold,
  confirm/release, cancel, bookings list and outbox feed; `--smoke` runs the full flow headlessly
  in CI. See `demo/README.md`.
- `docs-site/` mdBook (0.5.4) project and `.github/workflows/docs.yml`: the `docs/` guides are
  published as a searchable docs site on GitHub Pages (<https://manustik.github.io/booking-kit/>),
  built on PRs touching docs and deployed on pushes to `main`.
- Companion service in a separate repository: <https://github.com/manustik/booking-kit-companion>
  (Go 1.24+, no third-party modules) consumes `GET /v1/events` for reminders, HMAC-signed webhooks
  with retries/DLQ, an iCal feed and an admin API; README and roadmap link to it.

### Changed

- CI `workflow_dispatch` now accepts a `macos` boolean input (default `false`): manual runs skip
  the opt-in macOS conformance job unless `macos=true`, so they do not block on GitHub-hosted
  macOS runner queueing (the macOS job also still runs locally on a Mac).
- Added crates.io metadata (`homepage`, `documentation`, `keywords`, `categories`) to the five
  published crates and crates.io/docs.rs/MSRV badges to the README.
- Repository rules on `main` now require every CI job (`ci`, `msrv`, both `conformance` OS jobs,
  `postgres` 15/16/17, `cargo-deny`, `fuzz`, `docker`); docs updated.

## [1.0.0] - 2026-12-28

First stable release: the public Rust API and the HTTP contract (`openapi.json` 1.0.0) are frozen
under semver, with security hardening, fuzzing, benchmarks and a wider conformance matrix.

### Breaking

- **MSRV raised from 1.89 to 1.94** (required by sqlx 0.9.1); the CI `msrv` job and
  `CONTRIBUTING.md` now use Rust 1.94.0.
- `HoldStatus`, `BookingStatus`, `EventKind`, `UnavailableReason` (booking-core) and
  `IdempotencyBegin` (booking-http) are `#[non_exhaustive]`; downstream `match` expressions need a
  wildcard arm.
- `ServiceConfig` gained `max_query_range` (default 31 days for `find_slots` spans and
  `check_availability` items) and `max_allocation_duration` (default 366 days for holds, bookings
  and reschedules). Longer ranges are rejected with `validation_error` (`422` over HTTP); raise the
  fields for verticals that need longer stays. Struct literals must specify the new fields or
  `..Default::default()`.
- `resolve_schedule_windows` now rejects `from >= to` and ranges over `MAX_SCHEDULE_RESOLUTION_DAYS`
  (3660 days) instead of resolving unbounded spans.
- Request bodies over 64 KiB now return `413 payload_too_large` as `application/problem+json`
  (previously a bare axum rejection); `413` is documented in OpenAPI for every endpoint with a body.
- `sqlx` upgraded 0.8.6 -> 0.9.1 and `libsqlite3-sys` 0.30.1 -> 0.39.1 (bundles SQLite 3.54.1),
  fixing RUSTSEC-2026-0459 / CVE-2026-119375. Store SQL built from static fragments is wrapped in
  `sqlx::AssertSqlSafe`; no schema changes. See `docs/08-migration.md` for the upgrade recipe.

### Added

- Criterion benchmarks for the pure hot paths of `booking-core`
  (`crates/booking-core/benches/core.rs`): `peak_usage` (100 / 1,000 / 10,000 rows), `merge_ranges`
  (same sizes) and `resolve_schedule_windows` (1 month / 12 months in `Europe/Andorra`). Run with
  `cargo bench -p booking-core --bench core`.
- `cargo-fuzz` targets in the separate `fuzz/` workspace (`schedule_parse_validate`,
  `policy_parse_validate`, `allocation_request_parse`) covering JSON parsing, validation, schedule
  resolution and allocation buffer arithmetic with bounded inputs; see `fuzz/README.md`.
- `docs/08-migration.md`: upgrade guide from 0.x to 1.0.
- Conformance scenario `input_limits` and HTTP test `input_hardening_limits` covering schedule,
  query-range, allocation, batch, metadata and body-size limits.
- `docs/06-operations.md`: "Input limits and DoS bounds" table and expanded security checklist.

### Security

- Bounded per-request schedule resolution and new `ServiceConfig` range/allocation limits close an
  unbounded day-by-day resolution DoS vector.
- `bookingd` renders oversized bodies as `413 payload_too_large` problem+json.
- `sqlx` 0.9.1 / `libsqlite3-sys` 0.39.1 fix RUSTSEC-2026-0459 (SQLite CVE-2026-119375); dynamic
  SQL strings in the stores were audited and asserted safe.

### Changed

- Workspace version and published crates bumped to **1.0.0**; `openapi.json` version `1.0.0`.
- Stable public API documented in `docs/03-public-api.md`; README, roadmap/governance, SECURITY.md
  and CONTRIBUTING.md updated for 1.0.

### CI

- Conformance matrix: tests run on Ubuntu and Windows (`conformance`) on every PR and push, and the
  PostgreSQL suites run against PostgreSQL 15, 16 and 17 (`postgres`, `postgres 15`,
  `postgres 16`). macOS (`conformance (macos-latest)`) is opt-in via `workflow_dispatch` (release
  checklist) or locally because GitHub-hosted macOS runners can queue for a long time.
- New `cargo-deny` job (`deny.toml`, with `allow-wildcard-paths` and the `CDLA-Permissive-2.0`
  license for `webpki-roots`) checks licenses, advisories, bans and registry sources.
- New `fuzz` job installs cargo-fuzz 0.13.2 + nightly and smoke-runs each target for 1,000 inputs.
- `CONTRIBUTING.md` documents the CI jobs.
## [0.6.0] - 2026-12-28

Vertical examples and property-based tests.

### Added

- `booking-examples` crate (not published): five deterministic, runnable scenarios on a real
  temporary SQLite store — hotel (pool + stay-length batch availability + `HotelQuoteProvider`),
  salon (staff calendar, slot grid, buffers, reschedule + `SalonQuoteProvider`), restaurant
  (3-table pool, lunch/dinner windows, party sizes via units), court (back-to-back half-open
  bookings, duration bounds) and rental (stock pool, batch pickup calendar, hold release,
  `max_advance`). CLI: `cargo run -p booking-examples -- <hotel|salon|restaurant|court|rental|all>`.
- `docs/07-verticals.md`: extensive vertical guide with mapping tables, kernel calls, captured
  outputs, product-side boundaries, adoption tips, shared patterns and a new-vertical checklist.
- `crates/booking-examples/tests/scenarios.rs`: runs every vertical on SQLite and asserts the
  documented output markers (keeps docs and behaviour in sync in CI).
- `proptest` properties in `crates/booking-core/tests/properties.rs`: `peak_usage` vs brute-force
  occupancy, `merge_ranges` coverage/disjointness invariants, and full-day DST windows (UTC,
  Europe/Andorra, America/New_York, Australia/Lord_Howe, 2024–2027).
- README vertical examples section and docs/05 v0.6.0 milestone.

### Changed

- Workspace version bumped to 0.6.0.
- CI `publish.yml` uses crates.io Trusted Publishing (OIDC) instead of a long-lived token (the
  repository secret and token were removed).

## [0.5.0] - 2026-12-28

Extension points: pricing snapshots, deterministic identifiers and API-key revocation.

### Added

- **`QuoteProvider` pricing hook** (`booking-core::pricing`): `QuoteProvider` trait,
  `QuoteRequest { tenant_id, booking_id, allocations, metadata }` and opaque
  `QuoteSnapshot(serde_json::Value)`. Enabled with `BookingService::with_quote_provider`.
  - Called before persisting a hold, a direct booking or a reschedule; the snapshot is stored on
    `Hold.quote` / `Booking.quote` (omitted from JSON when absent) and included in outbox event
    payloads and HTTP responses.
  - Confirming a hold copies its snapshot to the booking; rescheduling recomputes it when a
    provider is configured and preserves the previous snapshot otherwise.
  - `Error::QuoteRejected(String)` aborts the operation without persisting anything or emitting
    events; HTTP maps it to `422 quote_rejected`.
- **Pluggable identifiers**: `IdGenerator` trait (`resource_id`, `hold_id`, `booking_id`,
  `event_id`) with default `UuidV7Generator`; `BookingService::with_id_generator` for deterministic
  tests/integrations. Clock injection was already available via `Clock`.
- **API-key revocation**: `Backend::revoke_api_key(tenant, key_id, now)` and
  `bookingd api-key revoke --tenant <uuid> --id <uuid>`; revoked keys stop authenticating
  immediately.
- **Migrations** `0002_quotes.sql` for SQLite (`quote` TEXT JSON) and PostgreSQL (`quote` jsonb) on
  `holds` and `bookings`.
- Tests: conformance scenario `quote_provider_and_id_generator` (snapshots on holds, confirm,
  direct booking, reschedule; provider rejection leaves no allocation/event; deterministic ids;
  no-provider behaviour), HTTP test `quote_provider_snapshots_over_http` (422 `quote_rejected`,
  snapshot in reschedule event), CLI revocation test; OpenAPI regenerated for 0.5.0.

### Changed

- Workspace version bumped to 0.5.0.
- README, `docs/02`, `docs/03`, `docs/04`, `docs/05`, `docs/06` updated.

## [0.4.1] - 2026-12-24

Packaging and release automation patch.

### Added

- `.github/workflows/publish.yml`: manual `Publish to crates.io` workflow (`workflow_dispatch`
  with a `tag` input). It checks out the tag, verifies the tag matches the workspace version, runs
  fmt/clippy/tests/docs, then publishes in dependency order
  (`booking-core` → `booking-store-memory` → `booking-store-sqlite` →
  `booking-store-postgres` → `booking-http`) using `CARGO_REGISTRY_TOKEN`, waiting for each crate
  to be visible on crates.io and skipping versions already published so retries are safe.

### Fixed

- Store crates' dev-dependency on the unpublished `booking-conformance` crate is now path-only,
  so it is stripped when packaging and does not block `cargo publish` verification.
- Workspace crates now inherit `readme = "README.md"` so the crates.io pages show the project
  README.

### Changed

- Workspace version bumped to 0.4.1.

## [0.4.0] - 2026-12-24

Operations milestone: atomic rescheduling, resource soft-delete, Prometheus metrics, structured
request logs, maintenance sweep and an operations guide.

### Added

- **Reschedule booking**:
  - `BookingService::reschedule_booking(RescheduleBooking)` replaces the allocations of a
    `confirmed` booking atomically; keeps id, metadata, creation time and history. Failed
    reschedules roll back and emit no event.
  - New store primitives `StoreTx::deactivate_booking_allocations` and
    `StoreTx::update_booking_reschedule` (implemented in memory, SQLite and PostgreSQL);
    rescheduling excludes the booking's own old rows from capacity checks.
  - New event `booking.rescheduled` with `{ booking, previous_allocations }`.
  - HTTP `POST /v1/bookings/{id}/reschedule` with `Idempotency-Key` support.
  - Conformance scenario `rescheduling_lifecycle` (old slot released, new slot blocked, failed
    reschedule rollback/no event, outside schedule, overlapping request, terminal states,
    cross-tenant isolation) running against all stores.
  - SQL reads for bookings prefer active rows and fall back to historical rows for cancelled
    bookings, so rescheduled bookings return only current allocations.
- **Soft delete**: `DELETE /v1/resources/{id}` sets `active = false` (idempotent, no hard delete).
- **Maintenance**: `Backend::sweep(now, outbox_retention_days)` and
  `bookingd sweep [--outbox-retention-days N]` print purged holds / deleted expired idempotency
  keys / pruned outbox events counts.
- **Observability**: `GET /metrics` (Prometheus text exposition: `bookingd_http_requests_total`,
  `bookingd_http_responses_total{class="2xx|4xx|5xx|other"}`), request middleware recording
  counters and structured `http_request` logs (`method`, `path`, `status`, `elapsed_ms`).
- **Docs**: `docs/06-operations.md` (backends, reschedule/resource lifecycle, sweep, metrics,
  logs, tuning, SQLite/PostgreSQL backup & restore, security checklist, limitations).
- **Tests**: HTTP integration tests for reschedule/idempotency/rollback/soft-delete/metrics/sweep,
  CLI `sweep` test, OpenAPI drift coverage for the new endpoints.

### Changed

- Workspace version bumped to 0.4.0.
- `docs/02`, `docs/03`, `docs/04`, `docs/05` and README updated; PostgreSQL `btree_gist`
  requirement is documented as mandatory (no fallback mode in the current implementation).

## [0.3.0] - 2026-12-24

The reference HTTP server `bookingd` (`booking-http`), with OpenAPI contract, API-key
authentication, idempotent mutations, Docker image and Compose stack.

### Added

- `booking-http` crate: reusable axum router (`build_router`) and `bookingd` binary with `serve`
  and `api-key create` subcommands (`clap`, `DATABASE_URL` / `BIND_ADDR` env vars).
- Bearer API-key authentication: 256-bit random `bk_…` tokens, only SHA-256 hashes stored;
  `AuthTenant` extractor maps each key to exactly one tenant; revoked/unknown keys fail with
  `401 unauthorized` problem+json.
- RFC 9457 `application/problem+json` errors mapping every domain/store error to stable `code`s
  and HTTP statuses; validation errors include a field list.
- `Idempotency-Key` support on `POST /v1/holds`, hold confirm, direct bookings and cancel
  (24 h TTL, replay with `Idempotency-Replayed: true`, `409 idempotency_conflict`,
  `409 idempotency_in_progress`, 60 s stale reclaim, failed operations release the key).
- Full v1 API: resources CRUD/list, schedule get/put, availability slots/check, holds
  create/get/release/confirm, bookings create/get/list/complete/no-show/cancel, events feed;
  `/healthz` and `/readyz`; 64 KiB body limit; cursor pagination and filters on bookings.
- OpenAPI 3.1 document generated with utoipa from the handlers, committed as `openapi.json`;
  drift test plus `UPDATE_OPENAPI=1` regeneration workflow.
- Dockerfile (multi-stage, `rust:1.100.1-bookworm` → `debian:bookworm-slim`, non-root user, TLS
  roots, SQLite + PostgreSQL backends) and `docker-compose.yml` (PostgreSQL 17 + bookingd).
- CI: `postgres` job also runs `booking-http --features store-postgres`; new `docker` job builds
  the image, runs it against PostgreSQL and smoke-tests the API over real HTTP.
- Tests: 9 HTTP integration tests over SQLite, 2 CLI tests (including hashed-at-rest check), and a
  PostgreSQL backend HTTP/idempotency flow.

### Fixed

- `booking-core`: `ResourceKind` deserialization now validates the slug (custom `Deserialize`
  using `ResourceKind::new`); HTTP `POST /v1/resources` still reports invalid kinds as `422`
  validation errors with field `kind`.
- `booking-core`: `ResourcePolicy` JSON fields are optional and fall back to their defaults
  (`capacity = 1`, zero buffers), so partial `policy` objects in `PATCH` requests work; explicit
  values are still validated.

### Changed

- `booking-core`: added `BookingService::now()` accessor (used by the HTTP layer for idempotency).
- Workspace version bumped to 0.3.0.
- Roadmap: v0.3.0 marked implemented; vertical example binaries deferred to v0.3.x/v0.4.

## [0.2.0] - 2026-12-24

Durable stores: SQLite and PostgreSQL, both passing the full shared conformance suite.

### Added

- `booking-store-sqlite`: embedded migrations (`0001_init.sql`, STRICT tables), WAL mode,
  `BEGIN IMMEDIATE` serialized write transactions, `PRAGMA foreign_keys`, lazy expiry, events,
  filtered/paginated bookings, conformance test with temporary databases.
- `booking-store-postgres`: embedded migrations (`btree_gist`, `EXCLUDE USING gist` over
  materialized unit rows, `allocation_index` grouping), `FOR UPDATE` resource row locks sorted by
  id, lazy expiry, outbox events, filtered/paginated bookings, `tls-rustls-ring`, schema-isolated
  conformance test driven by `TEST_DATABASE_URL`.
- CI job `postgres` with a PostgreSQL service container running the conformance suite.
- `allocation_index` in the PostgreSQL schema and the SQLite schema to reconstruct allocations
  with `units > 1` from per-unit rows.

### Changed

- `booking-core`: the service now inserts the owning hold/booking row before its allocation rows
  (required by foreign keys in SQL stores); no public API change.
- Workspace version bumped to 0.2.0.
- Roadmap: hardening items (proptest, fuzz, benchmarks) moved from v0.2.0 to later non-blocking
  tasks.

## [0.1.0] - 2026-12-24

Initial public release of the pure core and the reference in-memory store.

### Added

- Workspace with `booking-core`, `booking-store-memory` and `booking-conformance`.
- `booking-core`:
  - Strongly typed UUIDv7 identifiers (`TenantId`, `ResourceId`, `HoldId`, `BookingId`, `EventId`,
    `EventSeq`).
  - `Resource`, `ResourceKind` and `ResourcePolicy` with capacity pools, `buffer_before` /
    `buffer_after`, duration bounds and advance bounds; explicit validation (no silent clamping).
  - `Schedule` with weekly local-time windows, overnight windows, per-date exceptions
    (closed/custom hours), IANA time zones and documented DST resolution (compatible start, later
    end, merged continuous windows).
  - Half-open `TimeRange` on UTC instants; civil wall-clock slot grid in `find_slots`; batch exact
    checks in `check_availability` with `UnavailableReason` diagnostics.
  - Holds with validated TTL, lazy expiry (no cron required), idempotent release and atomic
    confirmation into a booking.
  - Bookings with the `confirmed` → `cancelled` / `completed` / `no_show` state machine, idempotent
    cancellation, and capacity release on cancel.
  - Multiple allocations per request (multi-resource bookings) and capacity pools (`units`), with
    overlap rejection for repeated resources.
  - Outbox events (`hold.created`, `hold.released`, `hold.confirmed`, `booking.created`,
    `booking.cancelled`, `booking.completed`, `booking.no_show`) written in the same transaction.
  - Filtered, cursor-paginated booking listing and tenant-scoped store port (`Store`, `StoreTx`).
- `booking-store-memory`: serialized-write reference store implementing the port.
- `booking-conformance`: shared test suite covering resources/schedules, DST (Europe/Andorra,
  America/New_York, Australia/Lord_Howe), holds/expiry, booking lifecycle, capacity pools,
  multi-resource atomicity, availability/slots, events and pagination, and parallel no-overbooking
  races.
- Apache-2.0 license, design docs in `docs/`, CI workflow, contribution and security policies.

[Unreleased]: https://github.com/manustik/booking-kit/compare/v1.3.0...HEAD
[1.3.0]: https://github.com/manustik/booking-kit/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/manustik/booking-kit/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/manustik/booking-kit/compare/v1.0.1...v1.1.0
[1.0.1]: https://github.com/manustik/booking-kit/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/manustik/booking-kit/compare/v0.6.0...v1.0.0
[0.6.0]: https://github.com/manustik/booking-kit/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/manustik/booking-kit/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/manustik/booking-kit/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/manustik/booking-kit/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/manustik/booking-kit/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/manustik/booking-kit/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/manustik/booking-kit/releases/tag/v0.1.0
