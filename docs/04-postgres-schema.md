# 04 · PostgreSQL schema (and SQLite notes)

PostgreSQL is the production store. This document is the reference schema and the concurrency
design. Migrations will live as hand-written SQL under `crates/booking-store-postgres/migrations/`
and be embedded with `sqlx::migrate!`.

## 0. Prerequisites

- PostgreSQL 15+ (CI tests 15, 16, 17 and 18).
- `btree_gist` extension (needed for the exclusion constraint). On managed providers where the
  extension cannot be installed, use the fallback described in §5.
- Dedicated database **or** dedicated schema (recommended: `booking`) so the kernel never mixes its
  tables with product tables. The kernel does not join product tables.

## 1. Schema

```sql
create extension if not exists btree_gist;

-- ---------------------------------------------------------------- resources
create table resources (
  id                  uuid primary key,
  tenant_id           uuid not null,
  kind                text not null,
  name                text not null,
  capacity            integer not null default 1 check (capacity between 1 and 100000),
  buffer_before_ms    bigint not null default 0 check (buffer_before_ms >= 0),
  buffer_after_ms     bigint not null default 0 check (buffer_after_ms >= 0),
  min_duration_ms     bigint check (min_duration_ms > 0),
  max_duration_ms     bigint check (max_duration_ms > 0),
  min_advance_ms      bigint check (min_advance_ms >= 0),
  max_advance_ms      bigint check (max_advance_ms >= 0),
  active              boolean not null default true,
  metadata            jsonb not null default '{}'::jsonb,
  created_at          timestamptz not null,
  updated_at          timestamptz not null,
  check (max_duration_ms is null or min_duration_ms is null or max_duration_ms >= min_duration_ms),
  check (max_advance_ms  is null or min_advance_ms  is null or max_advance_ms  >= min_advance_ms),
  check (jsonb_typeof(metadata) = 'object')
);

create index resources_tenant_kind_idx on resources (tenant_id, kind) where active;

-- ---------------------------------------------------------------- schedules
create table schedules (
  resource_id  uuid primary key references resources(id) on delete cascade,
  tenant_id    uuid not null,
  timezone     text not null,               -- validated IANA id
  updated_at   timestamptz not null
);

create table schedule_windows (
  resource_id  uuid not null references schedules(resource_id) on delete cascade,
  tenant_id    uuid not null,
  weekday      smallint not null check (weekday between 1 and 7),   -- ISO-8601: 1 = Monday
  start_time   time not null,
  end_time     time not null,
  primary key (resource_id, weekday, start_time, end_time)
);

create table schedule_exceptions (
  resource_id  uuid not null references schedules(resource_id) on delete cascade,
  tenant_id    uuid not null,
  local_date   date not null,
  closed       boolean not null,
  windows      jsonb not null default '[]'::jsonb,   -- [{"start":"09:00:00","end":"14:00:00"}]
  primary key (resource_id, local_date),
  check (jsonb_typeof(windows) = 'array'),
  check ((closed and jsonb_array_length(windows) = 0)
      or (not closed and jsonb_array_length(windows) > 0))
);

-- ---------------------------------------------------------------- holds / bookings
create type hold_status as enum ('active', 'confirmed', 'released', 'expired');
create type booking_status as enum ('confirmed', 'cancelled', 'completed', 'no_show');

create table holds (
  id                    uuid primary key,
  tenant_id             uuid not null,
  status                hold_status not null default 'active',
  expires_at            timestamptz not null,
  created_at            timestamptz not null,
  ended_at              timestamptz,
  confirmed_booking_id  uuid,
  metadata              jsonb not null default '{}'::jsonb,
  quote                 jsonb,                 -- 0002_quotes.sql: opaque QuoteProvider snapshot
  check (status <> 'confirmed' or confirmed_booking_id is not null),
  check (jsonb_typeof(metadata) = 'object')
);

create index holds_expires_active_idx on holds (expires_at) where status = 'active';
create index holds_tenant_created_idx on holds (tenant_id, created_at desc);

create table bookings (
  id             uuid primary key,
  tenant_id      uuid not null,
  status         booking_status not null default 'confirmed',
  created_at     timestamptz not null,
  updated_at     timestamptz not null,
  cancelled_at   timestamptz,
  completed_at   timestamptz,
  no_show_at     timestamptz,
  cancel_reason  text,
  metadata       jsonb not null default '{}'::jsonb,
  quote          jsonb,                        -- 0002_quotes.sql: opaque QuoteProvider snapshot
  check (jsonb_typeof(metadata) = 'object')
);

alter table holds
  add constraint holds_confirmed_booking_fk
  foreign key (confirmed_booking_id) references bookings(id);

create index bookings_tenant_created_idx on bookings (tenant_id, created_at desc, id desc);
create index bookings_tenant_status_idx  on bookings (tenant_id, status);

-- ---------------------------------------------------------------- allocations
-- One row per materialized unit. This is what makes capacities > 1 work with a
-- single exclusion constraint and no triggers.
create table resource_allocations (
  id          bigint generated always as identity primary key,
  tenant_id   uuid not null,
  resource_id uuid not null references resources(id),
  allocation_index integer not null default 0 check (allocation_index >= 0),
  unit_index  integer not null check (unit_index >= 0),
  hold_id     uuid references holds(id) on delete cascade,
  booking_id  uuid references bookings(id) on delete cascade,
  starts_at   timestamptz not null,             -- actual allocation
  ends_at     timestamptz not null,
  blocked     tstzrange not null,               -- [starts_at - buffer_before, ends_at + buffer_after)
  active      boolean not null default true,
  check (starts_at < ends_at),
  check (blocked @> tstzrange(starts_at, ends_at, '[)')),
  check ((hold_id is not null)::int + (booking_id is not null)::int = 1),
  exclude using gist (resource_id with =, unit_index with =, blocked with &&) where (active)
);

create index allocations_hold_idx on resource_allocations (hold_id) where hold_id is not null;
create index allocations_booking_idx on resource_allocations (booking_id) where booking_id is not null;
create index allocations_resource_blocked_idx
  on resource_allocations using gist (resource_id, blocked) where active;
```

### Why this shape

- **Per-unit rows + exclusion constraint.** `EXCLUDE USING gist (resource_id WITH =, unit_index
  WITH =, blocked WITH &&) WHERE (active)` makes overlapping active allocations on the same unit
  *impossible at the database level*, including capacities > 1 (they simply use more `unit_index`
  values) and including the `blocked` buffers. The application still checks first for good errors;
  the constraint is the backstop no code path can bypass.
- **Rows are grouped back into allocations by `allocation_index`.** A request with `units = k`
  materializes `k` rows that share `(hold_id | booking_id, allocation_index)`. Reads aggregate
  them back into one `Allocation { units: k }` (`GROUP BY allocation_index, resource_id`).
- **Rescheduling deactivates old rows and inserts new ones** in the same transaction. Reads of a
  booking prefer active rows; if none are active (cancelled booking) they fall back to all rows so
  historical allocations remain visible. `booking_id` + inactive rows stay for history.
- **Blocked is stored, not generated.** Buffers are snapshotted at write time, so policy changes
  never rewrite history.
- **Holds are rows too.** A hold owns allocation rows (`hold_id`), so confirming a hold is an
  in-place owner swap (`hold_id → booking_id`) with no capacity gap and no re-check.
- **Expiry is lazy.** `expires_at` is not used in the constraint; expired holds are deactivated at
  the start of every write transaction (§2). No cron is required for correctness.

## 2. Lazy purge of expired holds

First statement of every mutating transaction:

```sql
with expired as (
  update holds
     set status = 'expired', ended_at = expires_at
   where status = 'active' and expires_at <= $now
  returning id
)
update resource_allocations a
   set active = false
  from expired e
 where a.hold_id = e.id and a.active;
```

Reads never rely on the purge: availability queries only count rows where
`hold_id is null` (bookings) **or** the hold is still `active` and `expires_at > now`:

```sql
select a.resource_id, a.blocked, a.starts_at, a.ends_at
  from resource_allocations a
  left join holds h on h.id = a.hold_id
 where a.tenant_id = $tenant
   and a.resource_id = any($resources)
   and a.active
   and a.blocked && tstzrange($from, $to, '[)')
   and (a.hold_id is null or (h.status = 'active' and h.expires_at > $now));
```

## 3. Write flows

### 3.1 Create hold / direct booking

```text
BEGIN (READ COMMITTED)
 1. purge expired holds                              (§2)
 2. SELECT ... FROM resources WHERE tenant_id=$t AND id = ANY($ids)
      ORDER BY id FOR UPDATE                          -- locks resources in id order
 3. load schedules for those resources
 4. service validates allocations (schedule, duration, advance, overlaps)
 5. load active allocations overlapping requested blocked intervals
 6. compute peak usage; choose free unit indexes (lowest free first); if not
    enough free units -> rollback, return InsufficientCapacity
 7. INSERT resource_allocations (one row per unit per allocation)
      -> exclusion violation (SQLSTATE 23P01) should be impossible while holding
         the resource locks; map to Conflict and retry the whole tx up to 3 times
 8. INSERT holds or bookings
 9. INSERT outbox_events
COMMIT
```

Locking every touched resource row (`FOR UPDATE`, sorted by id) serializes writers per resource and
prevents deadlocks between multi-resource bookings (e.g. staff + room). Throughput is more than
enough for booking workloads (one row lock per resource, milliseconds per transaction).

`create_booking` from a hold: same as confirm (§3.2) but no hold.

### 3.2 Confirm hold

```text
BEGIN
 1. purge expired holds
 2. SELECT ... FROM holds WHERE id=$id AND tenant_id=$t FOR UPDATE
      -> must be status='active' and expires_at > now, else HoldExpired / HoldNotActive
 3. lock all resources referenced by the hold's allocations, sorted by id (defensive;
    allocation rows already exist)
 4. INSERT booking
 5. UPDATE resource_allocations
       SET hold_id = NULL, booking_id = $booking
     WHERE hold_id = $hold AND active
 6. UPDATE holds SET status='confirmed', ended_at=$now, confirmed_booking_id=$booking
 7. INSERT outbox_events ('hold.confirmed', 'booking.created')
COMMIT
```

### 3.3 Release hold

```text
BEGIN
  UPDATE resource_allocations SET active = false WHERE hold_id = $id AND active;
  UPDATE holds SET status='released', ended_at=$now WHERE id=$id AND tenant_id=$t AND status='active';
  -- 'released' or 'expired' -> Ok (idempotent); 'confirmed' -> HoldNotActive
COMMIT
```

### 3.4 Cancel booking

```text
BEGIN
  SELECT ... FROM bookings WHERE id=$id AND tenant_id=$t FOR UPDATE
  if status = 'cancelled' -> return as-is (idempotent)
  if status in ('completed','no_show') -> InvalidTransition
  UPDATE bookings SET status='cancelled', cancelled_at=$now, cancel_reason=$reason, updated_at=$now
  UPDATE resource_allocations SET active=false WHERE booking_id=$id AND active
  INSERT outbox_events ('booking.cancelled')
COMMIT
```

`complete_booking` and `mark_no_show` only update the booking row + outbox; allocations stay active
as history.

## 4. Unit selection for capacity pools

For a resource with `capacity = N`, each allocation with `units = k` needs `k` distinct
`unit_index` values (0..N−1) that are free over the whole blocked interval. Inside the transaction,
after loading overlapping active allocations, the service builds per-resource usage per unit over
time (sweep-line over interval endpoints) and picks the lowest free indexes deterministically. For
`N = 1` it is trivially index 0 and the exclusion constraint alone decides the race.

## 5. `btree_gist` requirement

The migration always runs `CREATE EXTENSION IF NOT EXISTS btree_gist`; the current implementation
has no fallback mode without the exclusion constraint. Pre-install the extension in `public` (or
allow the migration role to install it) before starting the store. Correctness would still rely
on the resource row locks (`FOR UPDATE`, sorted) in §3.1 plus the single-writer model if the
constraint were removed, but that is not a supported configuration.

## 6. Outbox events

```sql
create table outbox_events (
  seq          bigint generated always as identity primary key,
  id           uuid not null unique,
  tenant_id    uuid not null,
  kind         text not null,
  booking_id   uuid,
  hold_id      uuid,
  payload      jsonb not null,
  occurred_at  timestamptz not null
);

create index outbox_tenant_seq_idx on outbox_events (tenant_id, seq);
```

`payload` example (`booking.created`):

```json
{
  "source": "hold",
  "booking": {
    "id": "0198c3c4-...",
    "status": "confirmed",
    "created_at": "2026-07-14T07:05:00Z",
    "allocations": [{
      "resource_id": "0198c3a1-...",
      "starts_at": "2026-07-14T07:00:00Z",
      "ends_at": "2026-07-14T07:45:00Z",
      "blocked_start": "2026-07-14T06:50:00Z",
      "blocked_end": "2026-07-14T07:55:00Z",
      "units": 1
    }],
    "metadata": { "payment_intent": "pi_123" }
  }
}
```

The feed is `SELECT ... WHERE tenant_id=$t AND seq > $after ORDER BY seq LIMIT $n`. There is no
forced retention yet; v0.4 adds a documented prune helper (events are meant to be consumed or
copied by the product).

## 7. HTTP-layer tables (`bookingd` only)

These tables are created by `bookingd` at startup with `CREATE TABLE IF NOT EXISTS` (in both SQLite
and PostgreSQL), not by the core store migrations; pure library embedders do not need them. The
SQLite variants store UUIDs as `TEXT`, timestamps as `INTEGER` microseconds (`*_us`), hashes as
`BLOB` and responses as `TEXT`; `response_body` is `text` in both backends.

```sql
create table api_keys (
  id            uuid primary key,
  tenant_id     uuid not null,
  key_hash      bytea not null unique,        -- sha256 of a 256-bit random key
  label         text,
  created_at    timestamptz not null,
  last_used_at  timestamptz,
  revoked_at    timestamptz
);

create table idempotency_keys (
  tenant_id       uuid not null,
  scope           text not null,               -- e.g. 'POST /v1/holds'
  key             text not null,
  state           text not null check (state in ('in_progress', 'completed')),
  request_hash    bytea not null,              -- sha256 of canonical request body
  response_status smallint,
  response_body   jsonb,
  created_at      timestamptz not null,
  expires_at      timestamptz not null,
  primary key (tenant_id, scope, key),
  check (state = 'in_progress' or (response_status is not null and response_body is not null))
);

create index idempotency_expires_idx on idempotency_keys (expires_at);
```

Why SHA-256 for API keys: they are 256-bit random values, so a fast hash is appropriate and allows
O(1) lookup; argon2 is for low-entropy secrets such as passwords.

Idempotency flow: `INSERT ... state='in_progress' ON CONFLICT DO NOTHING`; if the row existed and
is `completed`, compare `request_hash` (match → replay stored response; mismatch → 409); if
`in_progress` and younger than 60 s → 409 `idempotency_in_progress`; the winner runs the operation
and updates the row in the same transaction as the mutation whenever possible.

## 8. SQLite store notes

- SDK requirement: SQLite 3.37+ (STRICT tables). WAL mode, `busy_timeout = 5000`,
  `foreign_keys = ON`.
- **Serialization**: every write transaction starts with `BEGIN IMMEDIATE`, which takes the
  database write lock up front. Under WAL there is still a single writer at a time, so
  check-then-insert inside the transaction is race-free; no exclusion constraint exists or is
  needed.
- **Types**: UUIDs as `TEXT`; instants as `INTEGER` microseconds since Unix epoch (UTC); durations
  as `INTEGER` milliseconds; booleans as `INTEGER` 0/1; metadata as `TEXT` JSON validated by
  `json_valid`.
- **Blocked intervals** are stored as two integer columns (`blocked_start_us`, `blocked_end_us`)
  with an index on `(resource_id, blocked_start_us, blocked_end_us) where active = 1`.
- Ranges are half-open everywhere: overlap test is
  `blocked_start_us < :end AND blocked_end_us > :start`.
- V1 schema lives in `crates/booking-store-sqlite/migrations/0001_init.sql`; `0002_quotes.sql`
  adds nullable `quote` TEXT columns (JSON validated) to `holds` and `bookings` (embedded via
  `sqlx::migrate!`; PostgreSQL has the equivalent `0002_quotes.sql` with `jsonb`). STRICT tables and
  CHECK constraints mirror the Rust validation. Rows are grouped into allocations with
  `allocation_index` (same as PostgreSQL).
- The conformance test suite (`booking-conformance`) runs against memory, SQLite and PostgreSQL
  and includes the DST cases and the parallel-booking race test.
- PostgreSQL tests use an isolated schema per store instance (`TEST_DATABASE_URL`); `btree_gist`
  is installed once in `public` by the test harness and the CI service container.
