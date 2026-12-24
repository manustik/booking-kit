# 05 · Roadmap and governance

## 1. Repository layout (planned)

```text
booking-kit/
├─ Cargo.toml                  # [workspace] + workspace lints
├─ rust-toolchain.toml         # stable + rustfmt + clippy
├─ crates/
│  ├─ booking-core/
│  ├─ booking-store-memory/
│  ├─ booking-store-sqlite/
│  ├─ booking-store-postgres/
│  ├─ booking-conformance/     # shared test suite (dev-dependency)
│  └─ booking-http/            # lib + src/bin/bookingd.rs
├─ examples/
│  ├─ hotel/
│  ├─ salon/
│  ├─ restaurant/
│  ├─ padel-court/
│  └─ equipment-rental/
├─ docs/
│  ├─ 01-scope.md … 05-roadmap.md
│  ├─ architecture.md
│  └─ deployment.md
├─ migrations/                 # copied into each SQL store crate
├─ openapi.json                # committed contract for bookingd
├─ Dockerfile
├─ docker-compose.yml
├─ CHANGELOG.md
├─ CONTRIBUTING.md
├─ CODE_OF_CONDUCT.md
├─ SECURITY.md
├─ LICENSE                      # Apache-2.0
└─ .github/workflows/ci.yml (+ release.yml, issues templates)
```

## 2. Milestones

Each milestone ends with a tagged release on crates.io (and GHCR image once `bookingd` exists).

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

### v0.3.0 — `bookingd` reference server

**Deliverables**

- `booking-http`: axum router, bearer API-key auth (hashed keys, `api-key create` CLI),
  problem+json error mapping, idempotency keys, cursor pagination, `/healthz`, `/readyz`.
- Committed `openapi.json` generated from handlers; CI checks drift.
- Dockerfile (multi-stage, minimal runtime image), `docker-compose.yml` with Postgres, quickstart
  with `curl`.
- Examples for the five verticals (each a small binary using `booking-core` + SQLite, plus one
  `bookingd` walkthrough in docs).

**Definition of done:** `docker compose up` + README requests produce a confirmed booking in
under 15 minutes; HTTP integration tests cover every endpoint and error code.

### v0.4.0 — Operations and extensions

- Reschedule booking (atomic swap of allocations, `booking.rescheduled` event).
- Safeguards: `delete_resource` policy (refuse or soft-delete if allocations exist), outbox prune
  helper, idempotency cleanup helper.
- Optional Prometheus metrics endpoint (`/metrics`) and structured `tracing` spans.
- Housekeeping CLI: `bookingd sweep` (delete expired holds/old idempotency rows), backup/restore
  notes for SQLite/Postgres.
- Concurrency tuning notes for Postgres (pool size, statement timeouts).

### v0.5.0 — Extension points

- `QuoteProvider`-style extension hook: the service can call a caller-supplied pricing adapter
  before persisting a hold/booking and store its opaque snapshot (kernel still owns no pricing).
- Pluggable ID/clock generators documented for deterministic tests.
- Optional webhook subscription table + signed delivery is **not** planned here; it is the job of
  the Go companion runtime that consumes `/v1/events`.

### v1.0.0 — Stability

- Freeze the public API; resolve every `TODO` in docs; semver guarantee.
- Full conformance matrix (Linux/macOS/Windows, Postgres 15/16/17, SQLite current).
- Security review of `bookingd` (auth, idempotency, input limits, DoS bounds such as max body size
  and metadata size).
- Docs site or mdBook, migration guide from 0.x, `CONTRIBUTING` walkthrough.

### After v1.0 — Go companion (separate repo)

A deliberately small Go project consuming `booking-kit` events: reminder scheduling, signed
outbound webhooks with retries/backoff/DLQ, iCal feed export. Chosen for Go practice and because it
is a real automation pain; not part of the Rust kernel.

## 3. Versioning and release process

- Semver for every crate. Pre-1.0: minor bumps may break, always listed under `### Breaking` in
  `CHANGELOG.md`. Post-1.0: no breaking changes without a major.
- `CHANGELOG.md` kept by hand (Keep a Changelog format) until release tooling is set up; then
  `release-plz` (or `cargo-release`) opens release PRs.
- Publish order on release: `booking-core` → stores → `booking-http`; CI uses `cargo publish
  --dry-run` for all crates before tagging.
- Tags: `vX.Y.Z`. Crates.io tokens and registry credentials are secrets → register them in the
  global sensitive-data registry (`DATOS_SENSIBLES.md`) when created; never commit them.
- MSRV: latest stable minus two minor versions; bumped only in minor releases and documented.
- `docs.rs` metadata: `all-features = false`, explicit feature list, docs build checked in CI.

## 4. Open-source governance

- **License:** `Apache-2.0` (`LICENSE`).
- **Contributions:** DCO sign-off (`git commit -s`), no CLA (inbound = outbound). Rules and
  workflow are in `CONTRIBUTING.md`.
- **Code of conduct:** Contributor Covenant 2.1 (`CODE_OF_CONDUCT.md`).
- **Security:** `SECURITY.md` with GitHub private vulnerability reporting; no real customer data or
  secrets in tests/fixtures; fuzz targets for parsers are a v0.2 deliverable.
- **Issue/PR templates:** `.github/ISSUE_TEMPLATE/*` and `.github/PULL_REQUEST_TEMPLATE.md`.
- **Ownership:** `.github/CODEOWNERS` assigns `@manustik`.
- **Dependencies:** Dependabot (cargo + GitHub Actions, weekly) and `deny.toml` for `cargo deny
  check` (license allow-list, bans, registry sources).
- **Repository rules on `main`:** pull request required, required check `ci`, linear history (no
  merge commits), conversation resolution required, no force pushes, no branch deletion.
- **CI (`.github/workflows/ci.yml`):** three required jobs:
  - `ci` on the **canonical toolchain 1.100.1**: `rustfmt --check`, `clippy --locked -- -D
    warnings`, `cargo test --workspace --locked`, `cargo doc --no-deps --locked` with
    `RUSTDOCFLAGS=-D warnings`;
  - `msrv` on **1.89.0**: `cargo test --workspace --locked` (guards `rust-version` in `Cargo.toml`);
  - `postgres` on **1.100.1** with a PostgreSQL 17 service container: runs the conformance suite
    against `booking-store-postgres` using `TEST_DATABASE_URL`.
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
| 5 | SQLite in the first durable release | Still planned: SQLite + Postgres together in v0.2. |
| 6 | OpenAPI tooling | Decide during v0.3 spike; contract committed either way. |
| 7 | Telemetry | `tracing` in v0.3, Prometheus in v0.4. |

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
