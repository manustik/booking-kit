# 03 · Public API (Rust + HTTP)

> Stable public API as of **1.0.0**. The Rust surface and the HTTP contract (`openapi.json`) are
> covered by semver from 1.0.0; extensible enums are `#[non_exhaustive]` so new variants are
> additive. See [`08-migration.md`](08-migration.md) for the changes from 0.x.

## 1. Crate graph

```text
                 booking-core  (domain, engine, ports; no I/O, no runtime)
                 ▲      ▲      ▲
   booking-store-memory  booking-store-sqlite  booking-store-postgres
                 ▲                      ▲
                 └──── booking-http (bookingd binary + library) ────┘
```

- `booking-core` has no async runtime dependency, no database code and no HTTP code. It owns every
  invariant and all pure time math.
- Stores implement the port defined in `booking-core::store`.
- `booking-http` depends on one store selected by Cargo feature (`store-sqlite`, `store-postgres`).
- A shared `booking-conformance` test suite (dev-only crate or `tests/` module) is run against
  every store implementation.

Common dependencies of `booking-core`: `jiff` (civil dates, IANA zones, instants, DST-aware
arithmetic), `uuid` (v7 ids), `serde` / `serde_json` (DTOs and opaque metadata), `thiserror`
(errors), `async-trait` (object-safe async store port). All public enums are `#[non_exhaustive]`
where forward compatibility matters.

## 2. `booking-core` — types

```rust
#![forbid(unsafe_code)]

pub struct TenantId(Uuid);
pub struct ResourceId(Uuid);
pub struct HoldId(Uuid);
pub struct BookingId(Uuid);
pub struct EventId(Uuid);
pub struct EventSeq(i64);

/// Half-open interval [start, end). Invariant: start < end.
pub struct TimeRange { pub start: Timestamp, pub end: Timestamp }

pub struct Resource {
    pub id: ResourceId,
    pub tenant_id: TenantId,
    pub kind: ResourceKind,
    pub name: String,
    pub policy: ResourcePolicy,
    pub active: bool,
    pub metadata: serde_json::Value,   // always a JSON object
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

pub struct ResourcePolicy {
    pub capacity: NonZeroU32,
    pub buffer_before: Duration,
    pub buffer_after: Duration,
    pub min_duration: Option<Duration>,
    pub max_duration: Option<Duration>,
    pub min_advance: Option<Duration>,
    pub max_advance: Option<Duration>,
}

pub struct Schedule {
    pub resource_id: ResourceId,
    pub timezone: String,                    // IANA id
    pub windows: Vec<WeeklyWindow>,
    pub exceptions: Vec<ScheduleException>,
}

pub struct WeeklyWindow { pub weekday: Weekday, pub start: civil::Time, pub end: civil::Time }
pub struct ScheduleException { pub local_date: civil::Date, pub closed: bool, pub windows: Vec<CivilWindow> }
pub struct CivilWindow { pub start: civil::Time, pub end: civil::Time }

pub struct AllocationRequest {
    pub resource_id: ResourceId,
    pub during: TimeRange,
    pub units: NonZeroU32,                   // Default: 1
}

pub struct Allocation {                      // stored form, returned in holds/bookings
    pub resource_id: ResourceId,
    pub starts_at: Timestamp,                // actual [starts_at, ends_at)
    pub ends_at: Timestamp,
    pub blocked_start: Timestamp,            // [starts_at - buffer_before, ends_at + buffer_after)
    pub blocked_end: Timestamp,
    pub units: NonZeroU32,
}
// `Allocation::during()` / `Allocation::blocked()` return the two intervals as `TimeRange`.

#[non_exhaustive]
pub enum BookingStatus { Confirmed, Cancelled, Completed, NoShow }

#[non_exhaustive]
pub enum HoldStatus { Active, Confirmed, Released, Expired }
```

## 3. `booking-core` — commands, queries and service

All operations carry `tenant_id`; the store scopes every statement by it.

```rust
pub struct ServiceConfig {
    pub default_hold_ttl: Duration,   // 15 min
    pub max_hold_ttl: Duration,       // 60 min
    pub max_allocations: usize,       // 32
    pub max_slot_limit: usize,        // 1000
    pub max_availability_batch: usize,// 500
    pub default_page_size: u32,       // 50
    pub max_page_size: u32,           // 200
    pub max_query_range: Duration,    // 31 days (find_slots span / check item duration)
    pub max_allocation_duration: Duration // 366 days (hold, booking, reschedule allocations)
}

pub trait Clock: Send + Sync { fn now(&self) -> Timestamp; }   // SystemClock + test clock
pub trait IdGenerator: Send + Sync { /* resource_id, hold_id, booking_id, event_id */ }
pub trait QuoteProvider: Send + Sync {
    async fn quote(&self, request: QuoteRequest) -> Result<QuoteSnapshot, Error>;
}

pub struct BookingService<S> { /* store: S, clock, config, ids, quote_provider */ }

impl<S: Store> BookingService<S> {
    pub fn new(store: S, clock: Arc<dyn Clock>, config: ServiceConfig) -> Self;
    pub fn with_id_generator(self, ids: Arc<dyn IdGenerator>) -> Self;   // default: UuidV7Generator
    pub fn with_quote_provider(self, provider: Arc<dyn QuoteProvider>) -> Self;

    // Resources and schedules
    pub async fn create_resource(&self, cmd: CreateResource) -> Result<Resource, Error>;
    pub async fn update_resource(&self, cmd: UpdateResource) -> Result<Resource, Error>;
    pub async fn get_resource(&self, tenant: TenantId, id: ResourceId) -> Result<Resource, Error>;
    pub async fn list_resources(&self, filter: ResourceFilter) -> Result<Vec<Resource>, Error>;
    pub async fn set_schedule(&self, cmd: SetSchedule) -> Result<Schedule, Error>;
    pub async fn get_schedule(&self, tenant: TenantId, id: ResourceId) -> Result<Option<Schedule>, Error>;

    // Availability (never mutates)
    pub async fn find_slots(&self, query: SlotQuery) -> Result<Vec<Slot>, Error>;
    pub async fn check_availability(&self, tenant: TenantId, items: Vec<AvailabilityQuery>)
        -> Result<Vec<AvailabilityResult>, Error>;

    // Holds
    pub async fn create_hold(&self, cmd: CreateHold) -> Result<Hold, Error>;
    pub async fn get_hold(&self, tenant: TenantId, id: HoldId) -> Result<Hold, Error>;
    pub async fn release_hold(&self, tenant: TenantId, id: HoldId) -> Result<Hold, Error>;
    pub async fn confirm_hold(&self, cmd: ConfirmHold) -> Result<Booking, Error>;

    // Bookings
    pub async fn create_booking(&self, cmd: CreateBooking) -> Result<Booking, Error>;
    pub async fn get_booking(&self, tenant: TenantId, id: BookingId) -> Result<Booking, Error>;
    pub async fn list_bookings(&self, filter: BookingFilter) -> Result<Page<Booking>, Error>;
    pub async fn cancel_booking(&self, cmd: CancelBooking) -> Result<Booking, Error>;
    pub async fn reschedule_booking(&self, cmd: RescheduleBooking) -> Result<Booking, Error>;
    pub async fn complete_booking(&self, tenant: TenantId, id: BookingId) -> Result<Booking, Error>;
    pub async fn mark_no_show(&self, tenant: TenantId, id: BookingId) -> Result<Booking, Error>;

    // Events
    pub async fn list_events(&self, tenant: TenantId, after: Option<EventSeq>, limit: u32)
        -> Result<Vec<OutboxEvent>, Error>;
}
```

Representative commands (all fields validated by the service, never by stores):

```rust
pub struct CreateHold {
    pub tenant_id: TenantId,
    pub allocations: Vec<AllocationRequest>,
    pub ttl: Option<Duration>,                 // None -> default_hold_ttl
    pub allow_outside_schedule: bool,          // default false
    pub metadata: serde_json::Value,
}

pub struct ConfirmHold {
    pub tenant_id: TenantId,
    pub hold_id: HoldId,
    pub metadata: serde_json::Value,
}

pub struct CreateBooking {
    pub tenant_id: TenantId,
    pub allocations: Vec<AllocationRequest>,
    pub allow_outside_schedule: bool,          // default false
    pub metadata: serde_json::Value,
}

pub struct CancelBooking {
    pub tenant_id: TenantId,
    pub booking_id: BookingId,
    pub reason: Option<String>,
}

pub struct RescheduleBooking {
    pub tenant_id: TenantId,
    pub booking_id: BookingId,
    pub allocations: Vec<AllocationRequest>,
    pub allow_outside_schedule: bool,
}

pub struct BookingFilter {
    pub tenant_id: TenantId,
    pub resource_id: Option<ResourceId>,       // bookings having an allocation on this resource
    pub statuses: Vec<BookingStatus>,          // empty = all
    pub overlapping: Option<TimeRange>,        // bookings with >= 1 allocation overlapping this range
    pub cursor: Option<String>,                // opaque keyset cursor
    pub limit: Option<u32>,                    // default 50, max 200
}
```

`Page<T> { items: Vec<T>, next_cursor: Option<String> }`. The cursor encodes the last
`(created_at, id)` and is stable under inserts.

Pure helper functions are public too, so products can reuse the math without a store:
`resolve_schedule_windows(&Schedule, from, to) -> Vec<TimeRange>`, `resolve_windows(...)`,
`merge_ranges(&mut [TimeRange]) -> Vec<TimeRange>`, `peak_usage(&[AllocationRow], TimeRange) -> u32`.

## 4. `booking-core` — store port (conceptual)

The store provides **transactional primitives**; the service layer (in `booking-core`) owns all
business rules. Every mutation is: `begin → purge_expired_holds → validate/load → write → append
events → commit`.

```rust
#[async_trait]
pub trait Store: Send + Sync {
    async fn begin(&self) -> Result<Box<dyn StoreTx>, StoreError>;
    async fn snapshot(&self) -> Result<Box<dyn StoreTx>, StoreError>; // read-only use
}

#[async_trait]
pub trait StoreTx: Send {
    // Housekeeping
    async fn purge_expired_holds(&mut self, now: Timestamp) -> Result<(), StoreError>;

    // Resources / schedules
    async fn insert_resource(&mut self, r: &Resource) -> Result<(), StoreError>;
    async fn update_resource(&mut self, r: &Resource) -> Result<(), StoreError>;
    async fn lock_resource(&mut self, tenant: TenantId, id: ResourceId) -> Result<Option<Resource>, StoreError>;
    async fn get_resource(&mut self, tenant: TenantId, id: ResourceId) -> Result<Option<Resource>, StoreError>;
    async fn list_resources(&mut self, filter: &ResourceFilter) -> Result<Vec<Resource>, StoreError>;
    async fn put_schedule(&mut self, s: &Schedule) -> Result<(), StoreError>;
    async fn get_schedule(&mut self, tenant: TenantId, id: ResourceId) -> Result<Option<Schedule>, StoreError>;

    // Allocations (unit rows are materialized by the store)
    async fn active_allocations(&mut self, tenant: TenantId, resources: &[ResourceId], range: TimeRange, now: Timestamp)
        -> Result<Vec<AllocationRow>, StoreError>;
    async fn insert_allocations(&mut self, owner: AllocationOwner<'_>, allocations: &[Allocation])
        -> Result<(), StoreError>;          // maps unique/exclusion violation -> StoreError::Conflict

    // Holds / bookings
    async fn insert_hold(&mut self, h: &Hold) -> Result<(), StoreError>;
    async fn get_hold(&mut self, tenant: TenantId, id: HoldId) -> Result<Option<Hold>, StoreError>;
    async fn transition_hold(&mut self, tenant: TenantId, id: HoldId, to: HoldStatus, at: Timestamp) -> Result<(), StoreError>;
    async fn confirm_hold(&mut self, tenant: TenantId, hold_id: HoldId, booking: &Booking, at: Timestamp) -> Result<(), StoreError>;
    async fn insert_booking(&mut self, b: &Booking) -> Result<(), StoreError>;
    async fn get_booking(&mut self, tenant: TenantId, id: BookingId) -> Result<Option<Booking>, StoreError>;
    async fn list_bookings(&mut self, filter: &BookingFilter, page: PageRequest) -> Result<Vec<Booking>, StoreError>;
    async fn set_booking_status(&mut self, tenant: TenantId, id: BookingId, status: BookingStatus,
                                at: Timestamp, reason: Option<&str>, release_allocations: bool) -> Result<(), StoreError>;
    async fn deactivate_booking_allocations(&mut self, tenant: TenantId, booking_id: BookingId) -> Result<(), StoreError>;
    async fn update_booking_reschedule(&mut self, booking: &Booking) -> Result<(), StoreError>;

    // Outbox
    async fn append_events(&mut self, events: &[NewEvent]) -> Result<(), StoreError>;
    async fn list_events(&mut self, tenant: TenantId, after: Option<EventSeq>, limit: u32) -> Result<Vec<OutboxEvent>, StoreError>;

    async fn commit(self: Box<Self>) -> Result<(), StoreError>;
    async fn rollback(self: Box<Self>) -> Result<(), StoreError>;
}
```

Write-path orchestration for `create_hold` / `create_booking`:

1. `begin`, `purge_expired_holds(now)`.
2. Load + validate resources and schedules.
3. `lock_resource` for every distinct resource, **sorted by id** (deadlock-free).
4. Validate allocations (schedule, duration, advance, overlaps within request).
5. `active_allocations` overlapping each requested blocked interval → sweep-line peak usage.
6. Reject with `InsufficientCapacity` if `peak + units > capacity`.
7. `insert_allocations`; uniqueness/exclusion conflict is retried up to 3 times from step 1 (and
   mapped to `InsufficientCapacity` if it persists — e.g. an external rogue writer).
8. Insert hold/booking + `append_events`; `commit`.

The port is intentionally "broad" rather than aggregate-CRUD: stores stay dumb, invariants live in
one place, and every store can be audited against the same orchestration tests.

## 5. HTTP API (`bookingd`)

### Conventions

- Base path `/v1`. `Content-Type: application/json`. Timestamps are RFC 3339 with offset
  (`2026-07-14T09:00:00+02:00`); offsets are converted to UTC and stored as instants.
- Durations in JSON are integer **milliseconds** with `_ms` suffix (`duration_ms`, `ttl_ms`,
  `buffer_after_ms`, `step_ms`). No floating point.
- IDs are UUID strings.
- **Auth**: `Authorization: Bearer <api-key>`. The key maps to exactly one tenant; the tenant is
  never taken from the URL or body. Keys are 256-bit random values shown once at creation; only
  their SHA-256 hash is stored (`api_keys` table, managed with `bookingd api-key
  create|list|rotate|revoke`).
- **Errors**: `application/problem+json` (RFC 9457):

```json
{
  "type": "https://booking-kit.dev/problems/insufficient-capacity",
  "title": "Insufficient capacity",
  "status": 409,
  "code": "insufficient_capacity",
  "detail": "Resource 0198c3... does not have enough free units for the requested interval."
}
```

Semantic validation errors (`422 validation_error`) also include
`"errors": [{ "field": "allocations[0].during", "message": "..." }]`; that field is omitted when
empty.

- **Idempotency**: `POST` on holds, bookings, confirm, cancel and reschedule accepts
  `Idempotency-Key` (1..=255 printable ASCII without spaces). Scope = tenant + concrete
  method/path (parameterized routes include the entity id, e.g.
  `POST /v1/bookings/{id}/cancel`). The request hash is the SHA-256 of the raw request body bytes.
  Store request hash + response (24 h TTL). Rules:
  - same key + same body within 24 h → replay the stored response (`Idempotency-Replayed: true`);
  - same key + different body → `409 idempotency_conflict`;
  - same key while first request in flight → `409 idempotency_in_progress` (client retries after a
    short delay). Rows stuck `in_progress` for > 60 s may be reclaimed;
  - failed operations (4xx/5xx) release the key so the client can retry.
- **Rate limiting**: when `bookingd` is started with `--rate-limit-rps` (or the router is built via
  `build_router_with_rate_limit`), every authenticated `/v1` request consumes one token per tenant
  from a token bucket (burst defaults to the RPS). Rate-limited `/v1` responses carry
  `RateLimit-Limit`, `RateLimit-Remaining` and `RateLimit-Reset` (delta-seconds until the bucket is
  full); exhausted buckets return `429 rate_limited` problem+json with a `Retry-After` header in
  seconds. Disabled by default; `/healthz`, `/readyz` and `/metrics` are never rate limited.
- **Observability headers**: every response includes `x-request-id` (a client-supplied value of
  1..=128 `A-Za-z0-9._-` characters is echoed; anything else is replaced by a generated UUID).
  When OTLP trace export is enabled, responses also include a W3C `traceparent` header and logs
  carry `request_id` and `trace_id`; a valid incoming W3C `traceparent` becomes the parent of the
  request span (invalid values are ignored). See [`06-operations.md`](06-operations.md#observability).
- **Pagination**: bookings use `limit` (default 50, max 200) + opaque `cursor`; response
  `{ "items": [...], "next_cursor": "..." }`. Resource listing returns `{ "items": [...] }`.
- **Health**: `GET /healthz` (process up), `GET /readyz` (store reachable; 503 problem when not).
- **Limits**: request bodies are capped at 64 KiB (`413 payload_too_large`, `application/problem+json`)
  and every collection/range has a documented bound (metadata 16 KiB, 32 allocations, 32 slot
  resources, 500 availability items, 31-day query range, 366-day allocation, 255-char idempotency
  key...). See [`06-operations.md`](06-operations.md#input-limits-and-dos-bounds) for the table.
- **OpenAPI**: generated from the handlers with utoipa (`booking_http::openapi()`) and committed as
  `openapi.json`; a test fails if the committed file drifts from the generated document.
- **Implemented** (`crates/booking-http`): all endpoints below, API keys hashed with SHA-256
  (`create`, `list`, `rotate` and `revoke` CLI), idempotency, problem+json errors, 64 KiB body
  limit, CLI subcommands `bookingd serve`, `bookingd api-key create|list|rotate|revoke` and
  `bookingd sweep`.
- **Quotes**: when a `QuoteProvider` is configured, holds and bookings carry an optional opaque
  `quote` JSON field (omitted when absent). Holds copy their snapshot to the booking on confirm;
  reschedule recomputes it when a provider is configured.

### Endpoints

| Method | Path | Purpose | Success |
|---|---|---|---|
| `GET` | `/healthz` | Process liveness (no auth) | `200 { "status": "ok" }` |
| `GET` | `/readyz` | Store reachability (no auth) | `200 { "status": "ready" }` |
| `POST` | `/v1/resources` | Create resource | `201 Resource` |
| `GET` | `/v1/resources/{id}` | Get resource | `200 Resource` |
| `GET` | `/v1/resources?kind=&active=` | List resources (not paginated) | `200 { items: Resource[] }` |
| `PATCH` | `/v1/resources/{id}` | Update policy/name/metadata/active | `200 Resource` |
| `DELETE` | `/v1/resources/{id}` | Soft delete (`active = false`, idempotent) | `200 Resource` |
| `PUT` | `/v1/resources/{id}/schedule` | Replace schedule atomically | `200 Schedule` |
| `GET` | `/v1/resources/{id}/schedule` | Get schedule | `200 Schedule` |
| `POST` | `/v1/availability/slots` | `find_slots` | `200 { slots: Slot[] }` |
| `POST` | `/v1/availability/check` | Batch `check_availability` | `200 { results: AvailabilityResult[] }` |
| `POST` | `/v1/holds` | Create hold (`Idempotency-Key`) | `201 Hold` |
| `GET` | `/v1/holds/{id}` | Get hold | `200 Hold` |
| `DELETE` | `/v1/holds/{id}` | Release hold (idempotent) | `200 Hold` |
| `POST` | `/v1/holds/{id}/confirm` | Confirm hold (`Idempotency-Key`) | `201 Booking` |
| `POST` | `/v1/bookings` | Create booking directly (`Idempotency-Key`) | `201 Booking` |
| `GET` | `/v1/bookings/{id}` | Get booking | `200 Booking` |
| `GET` | `/v1/bookings?resource_id=&status=&from=&to=&limit=&cursor=` | List bookings | `200 Page<Booking>` |
| `POST` | `/v1/bookings/{id}/cancel` | Cancel (`Idempotency-Key`) | `200 Booking` |
| `POST` | `/v1/bookings/{id}/reschedule` | Atomically replace allocations (`Idempotency-Key`) | `200 Booking` |
| `POST` | `/v1/bookings/{id}/complete` | Mark completed | `200 Booking` |
| `POST` | `/v1/bookings/{id}/no-show` | Mark no-show | `200 Booking` |
| `GET` | `/v1/events?after=&limit=` | Poll outbox | `200 { events: OutboxEvent[], next_after: number \| null }` |
| `GET` | `/metrics` | Prometheus counters (no auth, text exposition) | `200 text/plain` |

### Example: hold → confirm

```http
POST /v1/holds
Authorization: Bearer bk_live_...
Idempotency-Key: 7b1d0a2e-hold-attempt-1
Content-Type: application/json

{
  "allocations": [
    { "resource_id": "0198c3a1-...",
      "during": { "start": "2026-07-14T09:00:00+02:00", "end": "2026-07-14T09:45:00+02:00" },
      "units": 1 }
  ],
  "ttl_ms": 900000,
  "metadata": { "service_id": "cut-wash", "customer_id": "c_123" }
}
```

```json
HTTP/1.1 201 Created

{
  "id": "0198c3b0-...",
  "tenant_id": "0198c3a0-...",
  "status": "active",
  "expires_at": "2026-07-14T07:15:00Z",
  "created_at": "2026-07-14T07:00:00Z",
  "ended_at": null,
  "confirmed_booking_id": null,
  "allocations": [{
    "resource_id": "0198c3a1-...",
    "starts_at": "2026-07-14T07:00:00Z",
    "ends_at": "2026-07-14T07:45:00Z",
    "blocked_start": "2026-07-14T06:50:00Z",
    "blocked_end": "2026-07-14T07:55:00Z",
    "units": 1
  }],
  "metadata": { "service_id": "cut-wash", "customer_id": "c_123" }
}
```

`allocations` in requests take `"during": { "start", "end" }`; stored/returned allocations expose
the flattened `starts_at` / `ends_at` / `blocked_start` / `blocked_end` instants.

```http
POST /v1/holds/0198c3b0-.../confirm
Authorization: Bearer bk_live_...
Content-Type: application/json

{ "metadata": { "payment_intent": "pi_123" } }
```

```json
HTTP/1.1 201 Created

{ "id": "0198c3c4-...", "status": "confirmed", "allocations": [ ... ], "metadata": { "payment_intent": "pi_123" }, ... }
```

### HTTP status mapping

| Domain error | Status | `code` |
|---|---|---|
| Request body over 64 KiB | 413 | `payload_too_large` |
| Rate limit exceeded (optional limiter) | 429 | `rate_limited` |
| `Validation` | 400 (malformed JSON/shape) or 422 (semantic) | `validation_error` |
| `NotFound` | 404 | `not_found` |
| `ScheduleMissing` | 422 | `schedule_missing` |
| `ResourceInactive` | 422 | `resource_inactive` |
| `OutsideSchedule` | 422 | `outside_schedule` |
| `DurationNotAllowed` | 422 | `duration_not_allowed` |
| `AdvanceViolation` | 422 | `advance_violation` |
| `OverlappingAllocations` | 422 | `overlapping_allocations` |
| `InsufficientCapacity` / store conflict | 409 | `insufficient_capacity` |
| `HoldExpired` | 409 | `hold_expired` |
| `HoldNotActive` | 409 | `hold_not_active` |
| `InvalidTransition` | 409 | `invalid_transition` |
| `QuoteRejected` | 422 | `quote_rejected` |
| `IdempotencyConflict` / `IdempotencyInProgress` | 409 | `idempotency_conflict` / `idempotency_in_progress` |
| `Store(StoreError)` | 500 / 503 | `internal_error` / `unavailable` |
| Missing/invalid API key | 401 | `unauthorized` |
