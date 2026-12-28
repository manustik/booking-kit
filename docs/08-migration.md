# 08 · Migration guide: 0.x to 1.0

`1.0.0` freezes the public Rust API and the HTTP contract (`openapi.json`) under semver. Most of
the work to upgrade is mechanical; this guide lists every behaviour and surface change since the
last 0.x line (`0.6.0`) and summarises the changes since earlier `0.x` releases.

## 1. Toolchain: MSRV 1.89 / 1.94

- **MSRV is now Rust 1.94** (was 1.89), required by `sqlx` 0.9.1. The canonical CI toolchain remains
  **1.100.1**.
- Update `rust-version` in any workspace/CI that still pins 1.89, and run
  `cargo update` if you commit a `Cargo.lock` that pins `sqlx` 0.8.x.

## 2. Dependency: sqlx 0.8 -> 0.9.1

The stores now use `sqlx` **0.9.1** and bundle SQLite **3.54.1** (`libsqlite3-sys` 0.39.1), which
fixes RUSTSEC-2026-0459 / CVE-2026-119375. If you depend on `sqlx` directly alongside
`booking-store-sqlite` or `booking-store-postgres`, align on 0.9.1.

- **Database files and schemas are unchanged.** No new migrations were added after `0.5.0`;
  existing SQLite files and PostgreSQL databases keep working and are opened as before.
- If you write custom SQLx code, sqlx 0.9 requires `sqlx::AssertSqlSafe(...)` for non-`'static`
  SQL strings; static strings and `QueryBuilder` work unchanged.

## 3. Rust API changes

### 3.1 `#[non_exhaustive]` enums

These public enums are now `#[non_exhaustive]` so future variants can be added without a breaking
change. Downstream `match` expressions must add a wildcard arm (`_ => ...`):

- `booking_core::HoldStatus`
- `booking_core::BookingStatus`
- `booking_core::EventKind`
- `booking_core::UnavailableReason`
- `booking_http::IdempotencyBegin`

Serde representation is unchanged. (`Weekday` remains exhaustive: the seven ISO weekdays are
fixed.)

### 3.2 New limits in `ServiceConfig`

`ServiceConfig` gained two fields with conservative defaults:

| Field | Default | Applies to |
|---|---|---|
| `max_query_range` | 31 days | `find_slots` `from..to` span and each `check_availability` item duration |
| `max_allocation_duration` | 366 days | each allocation in holds, direct bookings and reschedules |

- If you construct `ServiceConfig` with a struct literal, add the new fields or use
  `ServiceConfig { ..Default::default() }` (it implements `Default`).
- The defaults reject previously accepted requests that spanned more than a month or stayed longer
  than a year (with `422 validation_error` over HTTP). If your vertical legitimately needs longer
  ranges, raise the limits in your `ServiceConfig`; keep in mind `MAX_SCHEDULE_RESOLUTION_DAYS`
  (3660 days) is a hard ceiling for a single schedule resolution.
- Hosted `bookingd` uses `ServiceConfig::default()`, so the limits above apply out of the box.

### 3.3 Schedule resolution bounds

- `resolve_schedule_windows(&schedule, from, to)` now returns a validation error when
  `from >= to` or when the range exceeds `MAX_SCHEDULE_RESOLUTION_DAYS` (3660 days, about ten
  years). Previously the range was unbounded, which allowed unbounded day-by-day work.
- `Schedule::validate`, `resolve_windows`, `merge_ranges` and `peak_usage` keep their signatures
  and semantics.

### 3.4 `Store` implementors

No trait method was added or changed in 1.0.0. If you maintain an out-of-tree store, re-run the
full `booking_conformance::run_all` suite; it now includes the `input_limits` scenario.

## 4. HTTP changes (`bookingd`)

- Oversized request bodies (over 64 KiB) now return **`413 payload_too_large`**
  `application/problem+json` (`{ "type": ".../payload-too-large", "title": "Payload too large",
  "status": 413, "code": "payload_too_large", "detail": "..." }`). Previously axum returned a bare
  rejection without a problem body. The OpenAPI document lists `413` on every endpoint with a
  request body.
- The range/allocation limits from section 3.2 surface as `422 validation_error` with `errors`
  fields `to`, `items[i].during` or `allocations[i].during`.
- The OpenAPI description version is `1.0.0`. Endpoint paths, payload shapes, idempotency rules and
  the existing error codes from `0.6.0` are unchanged; `payload_too_large` is the only new code.
- **Upgrading through 0.4/0.5:** `0.5.0` added optional `quote` snapshots on holds/bookings/events
  (`QuoteProvider`), pluggable `IdGenerator`, migrations `0002_quotes.sql` (applied automatically
  by the stores when connecting to an older database) and `bookingd api-key revoke` /
  `Backend::revoke_api_key`. `0.6.0` only added examples, property tests and docs. See
  `CHANGELOG.md` for the full history.

## 5. Security and operations checklist

Before exposing `bookingd` to untrusted traffic, review
[`06-operations.md`](06-operations.md#input-limits-and-dos-bounds) and
[`06-operations.md`](06-operations.md#security-checklist):

- terminate TLS at a reverse proxy and add per-tenant/per-IP rate limits and timeouts (there is no
  built-in rate limiter);
- rotate API keys and treat the SQLite/PostgreSQL data as sensitive (it holds key hashes and
  customer metadata);
- keep `/healthz`, `/readyz` and `/metrics` on the private network;
- run the servers with `RUST_LOG` at a conservative level and do not log metadata or quote
  snapshots.

## 6. Upgrade recipe

```sh
# 1. Update to the 1.0.0 crates (align sqlx to 0.9.1 if you use it directly).
cargo update -p booking-core -p booking-store-sqlite -p booking-store-postgres -p booking-http
# 2. Fix non-exhaustive matches and ServiceConfig literals reported by the compiler.
cargo check --workspace --all-targets
# 3. Run the store conformance suite against your stores.
cargo test --workspace
```

If you host `bookingd`, the image from `1.0.0` is a drop-in replacement: no schema migration and no
new required environment variables.
