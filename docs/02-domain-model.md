# 02 · Domain model

## 1. Ubiquitous language

| Term | Definition |
|---|---|
| **Tenant** | Isolation boundary. Every resource, hold, booking and event belongs to exactly one tenant. |
| **Resource** | Anything that can be reserved: a room type, a room, a table pool, a staff member, a court, an item type. |
| **Resource kind** | Free-form lowercase slug (`room`, `table`, `staff`, `court`, …). Only used for filtering and product metadata; the kernel never branches on it. |
| **Resource policy** | Capacity and timing rules attached to a resource: capacity pool, buffers, duration bounds, advance bounds. |
| **Schedule** | When a resource may be booked: weekly local-time windows in an IANA time zone plus per-date exceptions. |
| **Allocation** | One resource reserved for one time interval within a request, hold or booking: `(resource, [start, end), units)`. A booking has one or more allocations. |
| **Blocked interval** | The interval actually consumed for capacity: `[start − buffer_before, end + buffer_after)`. Buffers are snapshotted at write time. |
| **Hold** | A short-lived, expiring reservation of allocations while the customer completes checkout. |
| **Booking** | A confirmed reservation with a lifecycle (`confirmed`, `cancelled`, `completed`, `no_show`). |
| **Slot** | A candidate `[start, end)` returned by `find_slots` for a fixed duration and step. |
| **Outbox event** | Immutable record of a domain event, written in the same transaction as the mutation. |

## 2. Time model

This is the part most booking systems get wrong, so it is specified first.

- **Instants vs civil time.** Allocations, holds and bookings are stored as **instants** (UTC
  `Timestamp`). Schedules and exceptions are authored in **civil local time** in the schedule's IANA
  time zone. There is no floating local time stored for allocations.
- **Intervals are half-open**: `[start, end)`, with `start < end`. Adjacent intervals do not overlap.
- **Duration type** is an exact duration (`std::time::Duration`, serialized as integer milliseconds
  with `_ms` suffix). Civil stepping inside slot generation uses civil arithmetic (see §8).
- **Resolving local times to instants** (DST policy, deterministic and tested):
  - A local time that **does not exist** (spring-forward gap) is shifted forward by the length of
    the gap (jiff's "compatible" resolution). If a whole window collapses, it contributes nothing.
  - A local time that **occurs twice** (fall-back fold): for a window `start` use the **earlier**
    occurrence; for a window `end` use the **later** occurrence. A window therefore covers the
    whole ambiguous hour rather than closing early.
  - Window resolution happens on the **local start date** of the window. Weekly windows that cross
    midnight belong to the date on which they start.
- **Merging**: resolved availability windows that overlap or touch (`prev.end >= next.start`) are
  merged into continuous intervals before any validation or slot generation.
- **Data stored**: `timestamptz` in Postgres; integer microseconds since Unix epoch in SQLite.
  The API always exchanges RFC 3339 timestamps with offset.

## 3. Resource and ResourcePolicy

```text
Resource
├─ id: ResourceId            UUIDv7, globally unique
├─ tenant_id: TenantId
├─ kind: ResourceKind        slug: [a-z][a-z0-9_-]{0,31}
├─ name: String              1..=120 chars, display only
├─ policy: ResourcePolicy
├─ active: bool              default true
├─ metadata: JSON object     opaque, ≤ 16 KiB, never interpreted by the kernel
├─ created_at, updated_at: Timestamp
```

| Policy field | Type | Default | Rule |
|---|---|---|---|
| `capacity` | `NonZeroU32` | `1` | Max concurrent units. Hard sanity limit: 100 000. |
| `buffer_before` | `Duration` | `0` | Prep time blocked before the allocation. Max 7 days. |
| `buffer_after` | `Duration` | `0` | Cleanup/turn time blocked after the allocation. Max 7 days. |
| `min_duration` | `Option<Duration>` | `None` | Must be `> 0`. |
| `max_duration` | `Option<Duration>` | `None` | If both set: `max >= min`. |
| `min_advance` | `Option<Duration>` | `None` | Earliest allowed start is `now + min_advance`. |
| `max_advance` | `Option<Duration>` | `None` | Latest allowed start is `now + max_advance`. If both set: `max >= min`. |

**Rules**

- An inactive resource cannot receive new holds or bookings. Existing holds/bookings remain valid.
- Lowering `capacity` below current simultaneous occupancy is allowed; the kernel simply stops
  accepting new allocations until usage drops (availability never goes negative).
- `metadata` is returned verbatim. Products may store prices, external ids, service ids, etc. The
  kernel never indexes or filters on it in the MVP.

## 4. Schedule

One schedule per resource (upsert replaces it atomically). If a resource has no schedule, bookings
are only possible with `allow_outside_schedule = true`.

```text
Schedule
├─ resource_id
├─ timezone: String          IANA id, validated (e.g. "Europe/Andorra")
├─ windows: [WeeklyWindow]   max 64 entries
│   ├─ weekday: Mon..Sun
│   ├─ start: civil Time     HH:MM(:SS), 00:00 allowed
│   └─ end:   civil Time     HH:MM(:SS), 24:00 not representable
└─ exceptions: [ScheduleException]   max 400 entries, unique local_date
    ├─ local_date: civil Date
    ├─ closed: bool
    └─ windows: [CivilWindow]  non-empty iff !closed
```

**Window semantics**

- If `end > start`: window covers `[date + start, date + end)` on that local date.
- If `end <= start`: window crosses midnight into the next local day:
  `[date + start, date + 1 day + end)`. `start == end` means a full local day
  (`00:00`→`00:00` = 24 hours; on DST days that is 23 or 25 real hours — correct by construction).
- Multiple windows per day are allowed (split shifts, lunch/dinner). Overlapping or touching windows
  are merged after resolution.
- **Exceptions replace the weekly windows of that local date** (the date on which a window starts).
  `closed = true` → no windows; `closed = false` → exactly the listed windows. A window starting on
  a non-exception date may still cross into an exception date; that tail is unaffected because the
  closure applies to windows whose start date is the exception date. This is the rule for holidays
  and eve-of-holiday special hours.
- **No RRULE in the MVP.** Products expand recurring special days (e.g. local holidays) into
  exceptions; full RFC 5545 recurrence is a post-v1 extension.
- A schedule with zero weekly windows is valid and means "never available".

## 5. Allocations, capacity and blocked intervals

**Input (`AllocationRequest`)**: `resource_id`, `during` (`start`, `end`), `units` (default `1`).

**Stored allocation** keeps both intervals as instants:

- `actual = [starts_at, ends_at)` - what the customer sees and what must fit in the schedule.
- `blocked = [blocked_start, blocked_end) = [starts_at - buffer_before, ends_at + buffer_after)` -
  what consumes capacity.
  Buffers come from the resource policy **at write time** and are snapshotted. Later policy changes
  do not retroactively move existing blocks (a candidate booking uses the current policy buffers).

**Capacity invariant**

> For every resource and every instant `t`, the sum of units of active allocations whose `blocked`
> interval contains `t` is `≤ resource.capacity`.

A resource with capacity 1 is a normal exclusive resource. A capacity pool (`capacity = N`)
represents `N` interchangeable units; a request with `units = k` needs `k` units free over the
**entire** blocked interval (peak usage + k ≤ capacity). Stores materialize one row per unit
(`unit_index` 0..capacity−1); see the schema doc.

**Request-level validation** (in addition to capacity):

- At least 1 allocation, at most 32 per request.
- Every `start < end`.
- Requested duration within `[min_duration, max_duration]` if set.
- `units ≥ 1` and `units ≤ resource.capacity`.
- Advance bounds relative to `now`: `start >= now + min_advance`, `start <= now + max_advance`.
- Two allocations for the same resource are rejected if their blocked intervals overlap
  (`OverlappingAllocations`) — merge them into one with summed units instead.
- Schedule containment (unless `allow_outside_schedule = true`): the **actual** interval must lie
  entirely inside one continuous merged availability interval of the resource's schedule. Buffers
  are allowed to extend past the window boundary (e.g. cleaning after closing) as long as capacity
  allows.
- `allow_outside_schedule` bypasses **only** schedule containment. Capacity, duration and advance
  rules are always enforced.

## 6. Holds

```text
Hold
├─ id: HoldId
├─ tenant_id
├─ status: active | confirmed | released | expired
├─ allocations: [Allocation]
├─ expires_at: Timestamp = created_at + ttl
├─ created_at: Timestamp
├─ ended_at: Option<Timestamp>
├─ confirmed_booking_id: Option<BookingId>
└─ metadata: JSON object
```

- **TTL**: request may specify `ttl`; otherwise `ServiceConfig.default_hold_ttl` (default 15 min).
  Must satisfy `0 < ttl ≤ ServiceConfig.max_hold_ttl` (default 60 min). Out of range → validation
  error, never silent clamp.
- **Active hold** blocks the same capacity as a confirmed booking until `expires_at`.
- **Lazy expiry**: there is no required background job. Expired holds are ignored by reads and
  purged at the start of every mutating transaction. An optional sweeper can delete them for
  housekeeping. An expired hold releases capacity even if its row still says `active`.
- **Release**: `active → released`; idempotent (`released` → `Ok`, `expired` → `Ok`); a confirmed
  hold cannot be released (`HoldNotActive`).
- **Confirm**: atomically `active ∧ expires_at > now` → create booking (`confirmed`), transfer
  allocations to the booking, hold becomes `confirmed` with `confirmed_booking_id`. If expired or
  already not active → `HoldExpired` / `HoldNotActive`. Confirmation never re-checks the schedule:
  the allocations were valid when the hold was made and capacity was continuously reserved.
  Booking `metadata` comes from the confirm command; hold `metadata` stays on the hold. When a
`QuoteProvider` is configured, the hold carries its opaque snapshot in `quote` and confirming
copies that snapshot to the booking.

## 7. Bookings

```text
Booking
├─ id: BookingId
├─ tenant_id
├─ status: confirmed | cancelled | completed | no_show
├─ allocations: [Allocation]     ≥ 1, immutable after creation (reschedule is post-MVP)
├─ created_at, updated_at: Timestamp
├─ cancelled_at / completed_at / no_show_at: Option<Timestamp>
├─ cancel_reason: Option<String>
└─ metadata: JSON object
```

**State machine**

| From → To | Operation | Capacity effect | Repeat behaviour |
|---|---|---|---|
| `confirmed → cancelled` | `cancel_booking(reason?)` | Allocations become inactive → capacity freed | Idempotent: cancelling a cancelled booking returns it unchanged |
| `confirmed → completed` | `complete_booking()` | None (terminal, history kept) | `InvalidTransition` |
| `confirmed → no_show` | `mark_no_show()` | None: keeps blocking until `ends_at` | `InvalidTransition` |
| any terminal → anything | — | — | `InvalidTransition` (except idempotent cancel above) |

Notes:

- `completed` and `no_show` keep their allocations active forever as history; they are in the past,
  so they never conflict with future capacity. Marking a no-show does not free the remaining slot
  mid-window (walk-in reuse is product logic and a post-v1 extension).
- Metadata is immutable after creation (including across reschedules).
- **Reschedule** (`reschedule_booking`, v0.4): only `confirmed` bookings; inside one transaction
  the old allocations are deactivated, the new ones validated (schedule, duration, advance,
  overlaps) and capacity-checked against everyone else, then inserted and the booking updated
  (`updated_at`, same id/metadata/history). Any failure rolls everything back and emits no event.
  On success a `booking.rescheduled` event is appended with `{ booking, previous_allocations }`.
  Reads of a rescheduled booking return the active (new) allocations; cancelled bookings with no
  active rows still return their historical allocations. If a `QuoteProvider` is configured, the
  reschedule recomputes `QuoteSnapshot` (passing `booking_id = Some(id)` and the existing booking
  metadata) and replaces `quote`; without a provider the previous snapshot is preserved.
  `booking.rescheduled` carries the new snapshot inside `booking`.
- Cancellation is allowed in any state where the booking is `confirmed`, regardless of whether the
  stay/appointment already started (products enforce cancellation policies).

## 8. Availability

### 8.1 `find_slots` — fixed-duration slot search

```text
SlotQuery
├─ tenant_id
├─ resource_ids: [ResourceId]    1..=32, same tenant
├─ from, to: Timestamp           search bounds
├─ duration: Duration            > 0, exact
├─ step: Duration                > 0
├─ units: NonZeroU32             default 1
└─ limit: Option<usize>          default 200, hard max 1000
```

Returns `Slot { resource_id, start, end, remaining_units }`, sorted by `(start, resource_id)`.

1. For each resource, resolve its schedule between the local dates covering `[from, to]` into
   merged instant windows (buffers/tails included).
2. For each window, generate candidate starts on a **civil wall-clock grid anchored at the window's
   local start time**:
   - `step` that is an exact multiple of 24 h advances by civil days (same local time next day);
   - any other `step` advances by civil time within the window (09:00, 09:15, 09:30, …).
   - Candidates that resolve into a DST gap use the same shift-forward policy as windows;
     duplicates produced by the shift are removed.
   - A candidate is kept only if `start >= from`, `start + duration <= to`, and the **actual**
     `[start, start + duration)` lies inside the window.
3. Enforce the resource policy: duration bounds, `units ≤ capacity`, advance bounds relative to
   `now`.
4. Capacity check over the candidate's blocked interval using the resource's current buffers:
   compute the peak usage of active allocations (bookings + unexpired active holds) overlapping the
   blocked interval; slot is available iff `peak + units ≤ capacity`. `remaining_units` is
   `capacity − peak`.
5. Apply `limit` after sorting. Deduplicate candidates that resolve to the same instant.

Hotel-style date ranges do **not** use `find_slots` (their duration varies by date); they use
`check_availability` per candidate interval (next section).

### 8.2 `check_availability` — batch exact checks

```text
AvailabilityQuery  { resource_id, during: TimeRange, units }
AvailabilityResult { resource_id, during, units, available: bool,
                     remaining_units: u32, reason: Option<UnavailableReason> }

UnavailableReason = outside_schedule | insufficient_capacity
                  | duration_not_allowed | advance_violation 
                  | resource_inactive | schedule_missing
```

Each query is evaluated with the same rules as creating a hold/booking (without persisting
anything). Up to 500 queries per call. This is the primitive for lengths of stay, rentals and any
"is this exact interval bookable?" question. `remaining_units` is computed over the candidate's
blocked interval and is 0 when unavailable for capacity.

## 9. Domain events (outbox)

Events are immutable JSON records appended in the same transaction as the mutation. Each has a
global monotonic `seq` (per store), a UUIDv7 `id`, `tenant_id`, `kind`, optional `booking_id` /
`hold_id`, `occurred_at`, and a `payload` snapshot (the full serialized hold or booking).

| `kind` | Emitted when |
|---|---|
| `hold.created` | A hold is created |
| `hold.released` | A hold is released by the caller |
| `hold.confirmed` | A hold is confirmed into a booking |
| `booking.created` | A booking is created directly, or confirmed from a hold (`payload.source = "direct" \| "hold"`) |
| `booking.cancelled` | A booking is cancelled |
| `booking.completed` | A booking is marked completed |
| `booking.no_show` | A booking is marked no-show |
| `booking.rescheduled` | A confirmed booking is rescheduled (`{ booking, previous_allocations }`) |

`hold.expired` is not emitted (expiry is lazy). Consumers read the feed with
`list_events(after_seq, limit)`; delivery via webhooks is a separate companion runtime.

## 10. Errors

| Variant | Meaning | HTTP |
|---|---|---|
| `Validation(ValidationError)` | Malformed or out-of-range input (fields listed) | 400 / 422 |
| `NotFound` | Unknown id, wrong tenant, or inaccessible entity | 404 |
| `ScheduleMissing` | Schedule containment required but resource has no schedule | 422 |
| `ResourceInactive` | Resource exists but is deactivated | 422 |
| `OutsideSchedule` | Actual interval not inside a continuous availability window | 422 |
| `DurationNotAllowed` | Outside `[min_duration, max_duration]` | 422 |
| `AdvanceViolation` | Before `min_advance` or after `max_advance` | 422 |
| `InsufficientCapacity` | Not enough free units over the blocked interval | 409 |
| `OverlappingAllocations` | Same resource with overlapping blocked intervals in one request | 422 |
| `HoldExpired` | Confirm attempted on an expired hold | 409 |
| `HoldNotActive` | Confirm/release not valid for the hold's current status | 409 |
| `InvalidTransition` | Booking state change not allowed | 409 |
| `IdempotencyConflict` (HTTP layer) | Same key, different request body | 409 |
| `Store(StoreError)` | Backend failure; `Conflict` after retry exhaustion maps to 409 | 500 / 503 |

Wrong-tenant ids are always reported as `NotFound` (never reveal that the id exists elsewhere).

## 11. Invariants (the kernel's contract)

1. **No overbooking.** For every resource and instant, active units ≤ capacity, under arbitrary
   concurrency.
2. **Inactive allocations consume nothing.** Cancelled bookings, released/expired holds and hold
   rows whose `expires_at <= now` never consume capacity.
3. **Atomicity.** Hold creation, hold confirmation, booking creation/cancel and event append are
   each a single transaction; partial failure leaves no trace.
4. **Tenant isolation.** Every read and write is scoped by `tenant_id`; cross-tenant access is
   indistinguishable from "not found".
5. **Time correctness.** Intervals are half-open instants; schedule rules resolve in the schedule's
   IANA zone with the documented DST policy.
6. **Explicit validation.** Every rule in this document returns an error instead of silently
   adjusting the request.
7. **History is append-only for events.** The kernel never updates outbox rows; old events are only
   pruned by the explicit maintenance sweep (`bookingd sweep --outbox-retention-days`).
8. **Schedule containment is about the actual interval; capacity is about the blocked interval.**
9. **Reschedule is all-or-nothing.** Old allocations stay active if the new ones fail any check;
   a successful reschedule emits exactly one `booking.rescheduled` event.
10. **Resources are soft-deleted.** `active = false` prevents new holds/bookings but never
    invalidates existing ones; the API has no hard delete.
