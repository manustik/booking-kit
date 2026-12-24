-- booking-store-sqlite initial schema.
-- SQLite 3.37+ (STRICT tables). Instants are INTEGER microseconds since the Unix epoch (UTC).

CREATE TABLE resources (
    id                  TEXT PRIMARY KEY NOT NULL,
    tenant_id           TEXT NOT NULL,
    kind                TEXT NOT NULL,
    name                TEXT NOT NULL,
    capacity            INTEGER NOT NULL DEFAULT 1 CHECK (capacity BETWEEN 1 AND 100000),
    buffer_before_ms    INTEGER NOT NULL DEFAULT 0 CHECK (buffer_before_ms >= 0),
    buffer_after_ms     INTEGER NOT NULL DEFAULT 0 CHECK (buffer_after_ms >= 0),
    min_duration_ms     INTEGER CHECK (min_duration_ms IS NULL OR min_duration_ms > 0),
    max_duration_ms     INTEGER CHECK (max_duration_ms IS NULL OR max_duration_ms > 0),
    min_advance_ms      INTEGER CHECK (min_advance_ms IS NULL OR min_advance_ms >= 0),
    max_advance_ms      INTEGER CHECK (max_advance_ms IS NULL OR max_advance_ms >= 0),
    active              INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    metadata            TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(metadata)),
    created_at_us       INTEGER NOT NULL,
    updated_at_us       INTEGER NOT NULL,
    CHECK (max_duration_ms IS NULL OR min_duration_ms IS NULL OR max_duration_ms >= min_duration_ms),
    CHECK (max_advance_ms IS NULL OR min_advance_ms IS NULL OR max_advance_ms >= min_advance_ms)
) STRICT;

CREATE INDEX resources_tenant_kind_idx ON resources (tenant_id, kind) WHERE active = 1;

CREATE TABLE schedules (
    resource_id     TEXT PRIMARY KEY NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    tenant_id       TEXT NOT NULL,
    timezone        TEXT NOT NULL,
    updated_at_us   INTEGER NOT NULL
) STRICT;

CREATE TABLE schedule_windows (
    resource_id TEXT NOT NULL REFERENCES schedules(resource_id) ON DELETE CASCADE,
    tenant_id   TEXT NOT NULL,
    weekday     INTEGER NOT NULL CHECK (weekday BETWEEN 1 AND 7), -- ISO-8601: 1 = Monday
    start_time  TEXT NOT NULL,
    end_time    TEXT NOT NULL,
    PRIMARY KEY (resource_id, weekday, start_time, end_time)
) STRICT;

CREATE TABLE schedule_exceptions (
    resource_id TEXT NOT NULL REFERENCES schedules(resource_id) ON DELETE CASCADE,
    tenant_id   TEXT NOT NULL,
    local_date  TEXT NOT NULL,
    closed      INTEGER NOT NULL CHECK (closed IN (0, 1)),
    windows     TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(windows)),
    PRIMARY KEY (resource_id, local_date),
    CHECK ((closed = 1 AND json_array_length(windows) = 0) OR (closed = 0 AND json_array_length(windows) > 0))
) STRICT;

CREATE TABLE bookings (
    id              TEXT PRIMARY KEY NOT NULL,
    tenant_id       TEXT NOT NULL,
    status          TEXT NOT NULL CHECK (status IN ('confirmed', 'cancelled', 'completed', 'no_show')),
    created_at_us   INTEGER NOT NULL,
    updated_at_us   INTEGER NOT NULL,
    cancelled_at_us INTEGER,
    completed_at_us INTEGER,
    no_show_at_us   INTEGER,
    cancel_reason   TEXT,
    metadata        TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(metadata))
) STRICT;

CREATE INDEX bookings_tenant_created_idx ON bookings (tenant_id, created_at_us DESC, id DESC);
CREATE INDEX bookings_tenant_status_idx ON bookings (tenant_id, status);

CREATE TABLE holds (
    id                   TEXT PRIMARY KEY NOT NULL,
    tenant_id            TEXT NOT NULL,
    status               TEXT NOT NULL CHECK (status IN ('active', 'confirmed', 'released', 'expired')),
    expires_at_us        INTEGER NOT NULL,
    created_at_us        INTEGER NOT NULL,
    ended_at_us          INTEGER,
    confirmed_booking_id TEXT REFERENCES bookings(id),
    metadata             TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(metadata)),
    CHECK (status <> 'confirmed' OR confirmed_booking_id IS NOT NULL)
) STRICT;

CREATE INDEX holds_expires_active_idx ON holds (expires_at_us) WHERE status = 'active';
CREATE INDEX holds_tenant_created_idx ON holds (tenant_id, created_at_us DESC);

-- One row per materialized unit. Rows of the same logical allocation share
-- (hold_id | booking_id, allocation_index).
CREATE TABLE resource_allocations (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id         TEXT NOT NULL,
    resource_id       TEXT NOT NULL REFERENCES resources(id),
    allocation_index  INTEGER NOT NULL DEFAULT 0 CHECK (allocation_index >= 0),
    unit_index        INTEGER NOT NULL CHECK (unit_index >= 0),
    hold_id           TEXT REFERENCES holds(id) ON DELETE CASCADE,
    booking_id        TEXT REFERENCES bookings(id) ON DELETE CASCADE,
    starts_at_us      INTEGER NOT NULL,
    ends_at_us        INTEGER NOT NULL,
    blocked_start_us  INTEGER NOT NULL,
    blocked_end_us    INTEGER NOT NULL,
    active            INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    CHECK (starts_at_us < ends_at_us),
    CHECK (blocked_start_us <= starts_at_us AND blocked_end_us >= ends_at_us),
    CHECK ((hold_id IS NOT NULL) + (booking_id IS NOT NULL) = 1)
) STRICT;

CREATE INDEX allocations_hold_idx ON resource_allocations (hold_id) WHERE hold_id IS NOT NULL;
CREATE INDEX allocations_booking_idx ON resource_allocations (booking_id) WHERE booking_id IS NOT NULL;
CREATE INDEX allocations_resource_blocked_idx
    ON resource_allocations (resource_id, blocked_start_us, blocked_end_us) WHERE active = 1;

CREATE TABLE outbox_events (
    seq            INTEGER PRIMARY KEY AUTOINCREMENT,
    id             TEXT NOT NULL UNIQUE,
    tenant_id      TEXT NOT NULL,
    kind           TEXT NOT NULL,
    booking_id     TEXT,
    hold_id        TEXT,
    payload        TEXT NOT NULL CHECK (json_valid(payload)),
    occurred_at_us INTEGER NOT NULL
) STRICT;

CREATE INDEX outbox_tenant_seq_idx ON outbox_events (tenant_id, seq);
