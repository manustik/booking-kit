-- booking-store-postgres initial schema.
-- Requires PostgreSQL 15+ and the btree_gist extension (for the exclusion constraint).

create extension if not exists btree_gist;

create table resources (
  id                  uuid primary key,
  tenant_id           uuid not null,
  kind                text not null,
  name                text not null,
  capacity            integer not null default 1 check (capacity between 1 and 100000),
  buffer_before_ms    bigint not null default 0 check (buffer_before_ms >= 0),
  buffer_after_ms     bigint not null default 0 check (buffer_after_ms >= 0),
  min_duration_ms     bigint check (min_duration_ms is null or min_duration_ms > 0),
  max_duration_ms     bigint check (max_duration_ms is null or max_duration_ms > 0),
  min_advance_ms      bigint check (min_advance_ms is null or min_advance_ms >= 0),
  max_advance_ms      bigint check (max_advance_ms is null or max_advance_ms >= 0),
  active              boolean not null default true,
  metadata            jsonb not null default '{}'::jsonb check (jsonb_typeof(metadata) = 'object'),
  created_at          timestamptz not null,
  updated_at          timestamptz not null,
  check (max_duration_ms is null or min_duration_ms is null or max_duration_ms >= min_duration_ms),
  check (max_advance_ms is null or min_advance_ms is null or max_advance_ms >= min_advance_ms)
);

create index resources_tenant_kind_idx on resources (tenant_id, kind) where active;

create table schedules (
  resource_id  uuid primary key references resources(id) on delete cascade,
  tenant_id    uuid not null,
  timezone     text not null,
  updated_at   timestamptz not null
);

create table schedule_windows (
  resource_id  uuid not null references schedules(resource_id) on delete cascade,
  tenant_id    uuid not null,
  weekday      smallint not null check (weekday between 1 and 7), -- ISO-8601: 1 = Monday
  start_time   time not null,
  end_time     time not null,
  primary key (resource_id, weekday, start_time, end_time)
);

create table schedule_exceptions (
  resource_id  uuid not null references schedules(resource_id) on delete cascade,
  tenant_id    uuid not null,
  local_date   date not null,
  closed       boolean not null,
  windows      jsonb not null default '[]'::jsonb,
  primary key (resource_id, local_date),
  check (jsonb_typeof(windows) = 'array'),
  check ((closed and jsonb_array_length(windows) = 0)
      or (not closed and jsonb_array_length(windows) > 0))
);

create table bookings (
  id             uuid primary key,
  tenant_id      uuid not null,
  status         text not null check (status in ('confirmed', 'cancelled', 'completed', 'no_show')),
  created_at     timestamptz not null,
  updated_at     timestamptz not null,
  cancelled_at   timestamptz,
  completed_at   timestamptz,
  no_show_at     timestamptz,
  cancel_reason  text,
  metadata       jsonb not null default '{}'::jsonb check (jsonb_typeof(metadata) = 'object')
);

create index bookings_tenant_created_idx on bookings (tenant_id, created_at desc, id desc);
create index bookings_tenant_status_idx on bookings (tenant_id, status);

create table holds (
  id                    uuid primary key,
  tenant_id             uuid not null,
  status                text not null check (status in ('active', 'confirmed', 'released', 'expired')),
  expires_at            timestamptz not null,
  created_at            timestamptz not null,
  ended_at              timestamptz,
  confirmed_booking_id  uuid references bookings(id),
  metadata              jsonb not null default '{}'::jsonb check (jsonb_typeof(metadata) = 'object'),
  check (status <> 'confirmed' or confirmed_booking_id is not null)
);

create index holds_expires_active_idx on holds (expires_at) where status = 'active';
create index holds_tenant_created_idx on holds (tenant_id, created_at desc);

-- One row per materialized unit. Rows of the same logical allocation share
-- (hold_id | booking_id, allocation_index).
create table resource_allocations (
  id                bigint generated always as identity primary key,
  tenant_id         uuid not null,
  resource_id       uuid not null references resources(id),
  allocation_index  integer not null default 0 check (allocation_index >= 0),
  unit_index        integer not null check (unit_index >= 0),
  hold_id           uuid references holds(id) on delete cascade,
  booking_id        uuid references bookings(id) on delete cascade,
  starts_at         timestamptz not null,
  ends_at           timestamptz not null,
  blocked           tstzrange not null,
  active            boolean not null default true,
  check (starts_at < ends_at),
  check (blocked @> tstzrange(starts_at, ends_at, '[)')),
  check ((hold_id is not null)::int + (booking_id is not null)::int = 1),
  exclude using gist (resource_id with =, unit_index with =, blocked with &&) where (active)
);

create index allocations_hold_idx on resource_allocations (hold_id) where hold_id is not null;
create index allocations_booking_idx on resource_allocations (booking_id) where booking_id is not null;
create index allocations_resource_blocked_idx
  on resource_allocations using gist (resource_id, blocked) where active;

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
