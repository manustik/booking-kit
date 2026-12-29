# 07 · Vertical examples: one kernel, five businesses

The kernel is deliberately vertical-neutral. To show what that means in practice — and to give
you a starting point you can copy — `crates/booking-examples` ships **five runnable, deterministic
examples** built on the same public API (`booking-core` + `booking-store-sqlite`):

| Vertical | Example command | Main idea |
|---|---|---|
| Hotel | `cargo run -p booking-examples -- hotel` | Room-type pool, stay-length batch availability, quote snapshot |
| Hair salon | `cargo run -p booking-examples -- salon` | Staff calendar, slot grid, buffers, reschedule, re-quote |
| Restaurant | `cargo run -p booking-examples -- restaurant` | Table pool, lunch/dinner windows, time turns, party sizes |
| Padel court | `cargo run -p booking-examples -- court` | Adjacent half-open bookings, overlap rejection, duration bounds |
| Equipment rental | `cargo run -p booking-examples -- rental` | Stock pool, batch pickup calendar, hold release, advance limits |

Run one, several or all of them:

```sh
cargo run -p booking-examples -- hotel
cargo run -p booking-examples -- all
cargo run -p booking-examples -- --help
```

Each run:

- uses a **real SQLite store** (`SqliteStore::connect` on a temporary file, migrations and WAL
  included) that is removed when the process exits;
- uses a **fixed clock** (`2026-07-14T06:00:00Z`, Tuesday 08:00 in `Europe/Andorra`, UTC+2 in
  summer) so output never depends on the current date;
- uses a **sequential `IdGenerator`** (`00000000-0000-7000-8000-000000000001`, `…002`, …) so IDs in
  the output are stable; production users get time-ordered UUIDv7 by default;
- all times printed are **UTC instants** (`07:00Z` is 09:00 in Andorra during CEST);
- is covered by `crates/booking-examples/tests/scenarios.rs`, which runs every vertical on SQLite
  and asserts the key lines reproduced below. Docs and behaviour cannot silently drift.

> The examples intentionally contain **no business rules inside the kernel**. Pricing is a
> product-side adapter (`QuoteProvider`), and everything else specific to a vertical stays in
> `metadata` or in your product (see "What stays in the product" in each section).

## The shared vocabulary in one table

| Kernel concept | Hotel | Salon | Restaurant | Court | Rental |
|---|---|---|---|---|---|
| `Resource` (kind) | `room_type` “Double Room” | `staff` “Ana” | `table_4` “Tables for 4” | `court` “Court 1” | `equipment` “City e-bike” |
| `capacity` (pool of interchangeable units) | 4 rooms of that type | 1 (one person) | 3 tables for 4 | 1 court | 2 e-bikes |
| `Schedule` (IANA zone + local windows) | 24/7 (`00:00`→`00:00`), closed 2026-08-20 | Mon–Fri 09:00–17:00 | daily 13:00–15:30 and 20:00–23:00 | daily 07:00–23:00 | 24/7 |
| Timing policy | none | `buffer_after=10m`, duration 30–120m, `min_advance=60m` | `buffer_after=15m` | duration 60–90m | `max_advance=90 days` |
| Search primitive | `check_availability` batch (length of stay varies) | `find_slots` (45m, step 15m) | `find_slots` (90m turn, step 15m) | `find_slots` (90m, step 30m) | `check_availability` batch (pickup calendar) |
| Checkout flow | hold (TTL 15m) → confirm | hold (TTL 15m) → confirm → reschedule | hold → confirm, plus a direct booking | direct bookings | direct booking, hold, release |
| Pricing hook | `HotelQuoteProvider` (nights × rate + tax) | `SalonQuoteProvider` (service + surcharge) | — (product concern) | — | — |
| Product metadata | guest, nights, nightly rate, tax bps | service, base price, long hair, customer, channel | party size, guest, tables | players | customer, `asset_tag` |
| Outbox events | `hold.created`, `hold.confirmed`, `booking.created`, `booking.cancelled` | + `booking.rescheduled` | `hold.created`, `hold.confirmed`, `booking.created`, `booking.cancelled` | `booking.created`, `booking.cancelled` | `booking.created`, `hold.created`, `hold.released`, `booking.cancelled` |

---

## 1. Hotel — room-type pool, stay length and a quote snapshot

**Why it is different.** A stay is not a fixed-duration slot: checkout is two nights and 21 hours
after check-in, and the length changes with the dates. Hotels also sell *types* of rooms (a pool)
and need a price breakdown attached to the reservation before payment.

**Mapping**

- Resource `room_type` “Double Room”, `capacity = 4` (four identical double rooms), metadata
  `{ "beds": 2, "view": "courtyard" }`.
- Schedule: every day `00:00`→`00:00` in `Europe/Andorra` (a full local day, 23–25 real hours on
  DST days); one exception: **closed on 2026-08-20** for maintenance.
- Check-in 15:00 / check-out 12:00 local are converted to instants by the product: the stay is
  simply `[check-in instant, check-out instant)`.
- `check_availability` (not `find_slots`) evaluates candidate stays in one batch.
- A product `QuoteProvider` receives `{ nights, nightly_cents, tax_bps }` from the request metadata
  and returns an opaque snapshot with subtotal, tax and total. Confirming the hold copies the
  snapshot to the booking.

**What the example demonstrates**

1. Batch availability for a 2-night stay (3 units) and for a stay that crosses the closed date
   (`outside_schedule`).
2. Hold for 3 of 4 rooms with a quote snapshot (`total_cents=25080` = 24000 + 4.5% tax).
3. Confirm → booking carries the same snapshot (no re-quote).
4. A second hold for 2 units is rejected (`insufficient_capacity`); a hold for the last unit
   succeeds with a different rate plan (`nightly_cents=10500` → `total_cents=21945`).
5. With 4/4 units booked, availability reports `remaining_units=0`.
6. Cancelling the first booking frees 3 units (`remaining_units=3`).

**What stays in the product:** rate plans and seasons, tourist tax filing, deposits, room
assignment, folios, invoicing, OTA/channel sync. The `QuoteProvider` snapshot is where the product
attaches its price breakdown.

**Code:** `crates/booking-examples/src/lib.rs` → `hotel()`. Key calls: `check_availability`,
`create_hold`, `confirm_hold`, `cancel_booking`, `list_events`.

### Captured output

```text
== hotel: room type pool, stay-length availability and a quote snapshot ==
1. resource 'Double Room' (kind room_type, capacity 4, 24/7 in Europe/Andorra, closed 2026-08-20 for maintenance)
2. batch check 2026-08-10T13:00:00Z -> available=true remaining_units=4
3. batch check 2026-08-19T13:00:00Z / 2026-08-21T10:00:00Z crosses the closed date -> available=false reason=outside_schedule
4. hold 00000000-0000-7000-8000-000000000002 (3 of 4 units, expires 2026-07-14T06:15:00Z): quote={"currency":"EUR","nightly_cents":12000,"nights":2,"rescheduled":false,"subtotal_cents":24000,"tax_bps":450,"tax_cents":1080,"total_cents":25080}
5. booking 00000000-0000-7000-8000-000000000004 confirmed from hold; quote copied: total_cents=25080
6. hold for 2 more units rejected: insufficient_capacity (3 of 4 units already booked)
7. last unit held and booking 00000000-0000-7000-8000-000000000009 confirmed; second quote total_cents=21945
8. availability with 4/4 units booked -> available=false remaining_units=0 reason=insufficient_capacity
9. booking 00000000-0000-7000-8000-000000000004 cancelled (guest changed plans); availability -> available=true remaining_units=3
10. events: hold.created, hold.confirmed, booking.created, hold.created, hold.confirmed, booking.created, booking.cancelled
11. product side: rate plans, tourist tax filing, room assignment, folios and OTA/channel sync stay outside the kernel; the QuoteProvider snapshot is where the product stores its price breakdown
```

> **Adoption tip:** model a room type as a capacity pool when guests do not care which physical
> room they get; use one resource per room instead when you assign rooms at booking time. You can
> also combine both: a capacity pool for inventory and a product table mapping bookings to rooms.

---

## 2. Hair salon — staff calendar, buffers and reschedule

**Why it is different.** Appointments are short, start on a grid (every 15 minutes), need cleanup
time after the service, and get moved to another time frequently.

**Mapping**

- Resource `staff` “Ana”, `capacity = 1`, metadata `{ "chair": 2 }`.
- Schedule Mon–Fri 09:00–17:00 in `Europe/Andorra` (split shifts or holidays are just more
  windows/exceptions).
- Policy: `buffer_after = 10m`, `min_duration = 30m`, `max_duration = 120m`,
  `min_advance = 60m`.
- `find_slots` with `duration = 45m`, `step = 15m`, `units = 1`.
- `SalonQuoteProvider` builds a snapshot from `{ service, base_cents, long_hair }`: base 2500 plus
  a 1000 long-hair surcharge.

**What the example demonstrates**

1. Ten slots between 09:00 and 12:00 local (07:00Z–09:15Z, every 15 minutes).
2. A 15-minute hold for 09:00–09:45 local with a quote (`total_cents=3500`) and confirmation. The
   booking metadata keeps the pricing fields so a later reschedule can be re-quoted.
3. After the booking, the 10-minute buffer blocks 07:00Z–07:45Z: the next available start is
   **08:00Z** (10:00 local), six slots remain.
4. Rescheduling to 10:15–11:00 local keeps the booking id and metadata and **recomputes** the
   quote (the snapshot now has `"rescheduled":true`).
5. Events: `hold.created`, `hold.confirmed`, `booking.created`, `booking.rescheduled`.

**What stays in the product:** service catalogue, variants/combos, staff skills, deposits and
no-show policies, Web Push reminders, loyalty and invoicing.

**Code:** `crates/booking-examples/src/lib.rs` → `salon()`. Key calls: `find_slots`,
`create_hold`, `confirm_hold`, `reschedule_booking`, `list_events`.

### Captured output

```text
== salon: staff calendar, slot search, buffers, reschedule and quote snapshot ==
1. resource 'Ana' (kind staff, capacity 1, Mon-Fri 09:00-17:00 Europe/Andorra, buffer_after=10m, duration 30..120m, min_advance=60m)
2. find_slots 45m every 15m between 09:00 and 12:00 local: 07:00Z, 07:15Z, 07:30Z, 07:45Z, 08:00Z, 08:15Z, 08:30Z, 08:45Z, 09:00Z, 09:15Z (10 slots)
3. hold 00000000-0000-7000-8000-000000000002 (15m TTL): quote={"base_cents":2500,"currency":"EUR","long_hair_surcharge_cents":1000,"rescheduled":false,"service":"cut+wash","total_cents":3500}
4. booking 00000000-0000-7000-8000-000000000004 confirmed (09:00-09:45 local); quote copied from the hold (booking metadata keeps the pricing fields for future re-quotes)
5. next available starts after booking + 10m buffer: 08:00Z, 08:15Z, 08:30Z, 08:45Z, 09:00Z, 09:15Z (6 slots); 07:00Z-07:45Z are blocked (appointment plus cleanup)
6. rescheduled booking 00000000-0000-7000-8000-000000000004 to 10:15-11:00 local; same id, quote recomputed: {"base_cents":2500,"currency":"EUR","long_hair_surcharge_cents":1000,"rescheduled":true,"service":"cut+wash","total_cents":3500}
7. events: hold.created, hold.confirmed, booking.created, booking.rescheduled
8. product side: service catalogue, variants and combos, staff skills, deposits/no-show rules, Web Push reminders and invoicing stay in the product
```

> **Adoption tip:** `buffers` are part of the capacity footprint, not of the customer interval.
> The appointment is 09:00–09:45, but cleaning keeps the resource occupied until 09:55. If your
> services have different durations, either store the duration in your service catalogue and pass
> it in `duration`, or create one resource per service type.

---

## 3. Restaurant — table capacity pool and turns

**Why it is different.** Restaurants book **tables for a turn** (for example 90 minutes) and have
two service windows per day. Several parties can be seated at once, and parties larger than one
table can take several pool units.

**Mapping**

- Resource pool `table_4` “Tables for 4”, `capacity = 3` (three interchangeable 4-seat tables),
  metadata `{ "seats": 4 }`.
- Schedule: every day lunch 13:00–15:30 and dinner 20:00–23:00 in `Europe/Andorra` (14 weekly
  windows, well under the limit of 64).
- Policy: `buffer_after = 15m` (turnaround/cleaning).
- `find_slots` with `duration = 90m` and `step = 15m`.
- Party size is product metadata; a party that needs two tables uses `units = 2`.

**What the example demonstrates**

1. Dinner slots every 15 minutes between 20:00 and 23:00 local (seven starts, 18:00Z–19:30Z).
2. A 17:00–18:30 local request falls **between services** → `outside_schedule`.
3. Hold + confirm for a party of 4 (`units=1`, metadata `{ "party": 4, "guest": "Lopez" }`).
4. Direct booking for a party of 8 taking two units: the 3-table pool is now 3/3 used.
5. A third party of 4 is rejected with `insufficient_capacity` (0 of 3 units free).
6. Cancelling the first booking frees one unit; a replacement hold + confirm resells it.

**What stays in the product:** POS/cash sessions, kitchen display, QR menu and AI menu assistant,
delivery, concrete table assignment with joins/seats, and no-show/waiver policies.

**Code:** `crates/booking-examples/src/lib.rs` → `restaurant()`. Key calls: `find_slots`,
`check_availability`, `create_hold`, `confirm_hold`, `create_booking`, `cancel_booking`.

### Captured output

```text
== restaurant: table capacity pool, lunch/dinner windows and turns ==
1. resource pool 'Tables for 4' (kind table_4, capacity 3, daily lunch 13:00-15:30 and dinner 20:00-23:00 Europe/Andorra, buffer_after=15m)
2. find_slots dinner turns of 90m every 15m: 18:00Z, 18:15Z, 18:30Z, 18:45Z, 19:00Z, 19:15Z, 19:30Z (7 slots)
3. check 17:00-18:30 local (between services) -> available=false reason=outside_schedule
4. hold + confirm booking 00000000-0000-7000-8000-000000000004 for 4 guests (units=1 of 3)
5. direct booking 00000000-0000-7000-8000-000000000007 for 8 guests (units=2; the pool is now 3/3 used)
6. third party of 4 at 20:00 rejected: insufficient_capacity (0 of 3 units free)
7. booking 00000000-0000-7000-8000-000000000004 cancelled; availability for the turn -> available=true remaining_units=1
8. freed unit resold: booking 00000000-0000-7000-8000-000000000012 confirmed for 4 guests at 20:00
9. events: hold.created, hold.confirmed, booking.created, booking.created, booking.cancelled, hold.created, hold.confirmed, booking.created
10. product side: POS/cash sessions, kitchen display, QR menu and AI assistant, delivery and concrete table assignment with seats/joins stay in the product
```

> **Adoption tip:** use a pool per table size (`table_2`, `table_4`, `table_6`) and let the product
> pick a size for the party. If you later need specific tables (window, terrace), create one
> resource per physical table instead of a pool — the rest of the integration stays the same.

---

## 4. Padel court — adjacent intervals and duration bounds

**Why it is different.** A court is exclusive and booked in fixed blocks (60 or 90 minutes) that
can be **back-to-back** for different customers. The kernel treats intervals as half-open
(`[start, end)`), which makes adjacency free.

**Mapping**

- Resource `court` “Court 1”, `capacity = 1`, metadata `{ "surface": "synthetic", "indoor": false }`.
- Schedule: every day 07:00–23:00 in `Europe/Andorra`.
- Policy: `min_duration = 60m`, `max_duration = 90m`.
- `find_slots` with `duration = 90m`, `step = 30m`; direct `create_booking` for reservations.

**What the example demonstrates**

1. 90-minute matches every 30 minutes between 18:00 and 21:00 local → four starts (16:00Z–17:30Z).
2. Two back-to-back bookings at 18:00–19:00 and 19:00–20:00 local are **both accepted**.
3. A request for 19:30–21:00 overlaps the second booking → `insufficient_capacity`.
4. A 120-minute request violates `max_duration` → `duration_not_allowed`.
5. A check for 18:30–19:30 (straddling both bookings) reports `available=false`,
   `remaining_units=0`.
6. Cancelling the first booking makes 16:00Z the only available 60-minute slot in the
   18:00–20:00 local range.

**What stays in the product:** light/night rates, memberships, tournaments, access codes for the
court gate and loyalty.

**Code:** `crates/booking-examples/src/lib.rs` → `court()`. Key calls: `find_slots`,
`create_booking`, `check_availability`, `cancel_booking`.

### Captured output

```text
== court: court booking, adjacent half-open slots and duration bounds ==
1. resource 'Court 1' (kind court, capacity 1, daily 07:00-23:00 Europe/Andorra, min_duration=60m, max_duration=90m)
2. find_slots 90m matches every 30m between 18:00 and 21:00 local: 16:00Z, 16:30Z, 17:00Z, 17:30Z (4 slots)
3. two back-to-back bookings created (half-open intervals): 00000000-0000-7000-8000-000000000002 18:00-19:00 local, 00000000-0000-7000-8000-000000000004 19:00-20:00 local
4. booking 19:30-21:00 local rejected: insufficient_capacity (overlaps 19:00-20:00)
5. booking 20:00-22:00 local (120m) rejected: duration_not_allowed
6. check 18:30-19:30 local (straddles both bookings) -> available=false remaining_units=0 reason=insufficient_capacity
7. booking 00000000-0000-7000-8000-000000000002 cancelled; find_slots 60m every 30m between 18:00 and 20:00 local -> 16:00Z (1 slots)
8. product side: light/night pricing, memberships, tournaments and court access codes stay in the product
```

> **Adoption tip:** if you sell 60 and 90-minute matches, set `min_duration = 60`,
> `max_duration = 90` and keep `step = 30m` (for 60-minute starts and 90-minute starts at the same
> grid) or run two `find_slots` queries — one per duration — and merge the results.

---

## 5. Equipment rental — stock pool and a pickup calendar

**Why it is different.** Rentals run over days or weekends, availability is checked for several
candidate periods at once, stock is a pool of physical items, and bookings can be far in the
future — a natural place for `max_advance`.

**Mapping**

- Resource pool `equipment` “City e-bike”, `capacity = 2` (two e-bikes in stock), metadata
  `{ "model": "EB-2026", "battery_km": 80 }`.
- Schedule: 24/7 (`00:00`→`00:00`) in `Europe/Andorra`; `max_advance = 90 days`.
- `check_availability` batch models a pickup calendar: several proposed pickup/return intervals in
  one call.
- Direct bookings for confirmed reservations, plus a short hold while a customer decides.

**What the example demonstrates**

1. Batch pickup calendar check: weekend A (Jul 17–20) and weekend B (Jul 24–27) are available
   (`remaining_units=2`); a January 2027 period exceeds `max_advance` → `advance_violation`.
2. Direct booking for 1 e-bike on weekend A (stock 1/2 used).
3. A 15-minute hold reserves the last unit; a check now reports `remaining_units=0` and
   `insufficient_capacity`.
4. Releasing the hold reopens availability (`remaining_units=1`) without creating a booking.
5. A second direct booking takes the freed unit (stock 2/2 used).
6. Cancelling the first booking frees one unit (`remaining_units=1`).
7. Events: `booking.created`, `hold.created`, `hold.released`, `booking.created`,
   `booking.cancelled`.

**What stays in the product:** deposits and insurance, daily/weekly rates, damage reports,
extensions and partial pickup/return rules, and reminders for pickup/return.

**Code:** `crates/booking-examples/src/lib.rs` → `rental()`. Key calls: `check_availability`,
`create_booking`, `create_hold`, `release_hold`, `cancel_booking`.

### Captured output

```text
== rental: stock pool, batch availability for candidate periods and hold release ==
1. resource pool 'City e-bike' (kind equipment, capacity 2, 24/7 Europe/Andorra, max_advance=90 days)
2. batch pickup calendar check: weekend A 2026-07-17T07:00:00Z -> available=true remaining_units=2; weekend B 2026-07-24T07:00:00Z -> available=true remaining_units=2; far future 2027-01-08T08:00:00Z -> available=false reason=advance_violation
3. direct booking 00000000-0000-7000-8000-000000000002 for 1 e-bike on weekend A (stock 1/2 used)
4. hold 00000000-0000-7000-8000-000000000004 reserves the last unit; check -> available=false remaining_units=0 reason=insufficient_capacity
5. hold 00000000-0000-7000-8000-000000000004 released (status=released); check -> available=true remaining_units=1
6. booking 00000000-0000-7000-8000-000000000007 takes the freed unit (stock 2/2 used)
7. booking 00000000-0000-7000-8000-000000000002 cancelled; check -> available=true remaining_units=1
8. events: booking.created, hold.created, hold.released, booking.created, booking.cancelled
9. product side: deposit/insurance, daily rates, damage reports and partial pickup/return policies stay in the product
```

---

## Patterns worth reusing

### `find_slots` vs `check_availability`

- Use **`find_slots`** when every booking has the same duration and starts on a grid: salons,
  courts, restaurants, clinics, classes.
- Use **`check_availability`** when the interval length depends on the dates or the customer:
  hotel stays, rentals, multi-day services. Pass up to 500 candidate intervals in one call.

### Resources: pools vs individual units

- A **capacity pool** (`capacity > 1`) represents interchangeable units: “any double room”,
  “any table for 4”, “two e-bikes in stock”. Requests reserve `units` and the kernel enforces the
  pool size atomically.
- **One resource per physical unit** when the customer chooses or the product assigns a specific
  unit (room 101, court with a roof, a named staff member).
- Multi-resource bookings (for example *staff + cabin*) are just multiple allocations in the same
  hold/booking — insertion is all-or-nothing.

### Holds, confirmation and idempotency

- Create a **hold** before payment with a short TTL (e.g. 10–15 minutes). Expired holds release
  capacity automatically (lazy expiry, no scheduler needed).
- **Confirm** converts the hold into a booking in one transaction. Over HTTP, send an
  `Idempotency-Key` on hold creation, confirmation, direct bookings, cancellation and reschedule;
  retries replay the original response.
- **Cancellation** is idempotent and frees capacity immediately. `completed` and `no_show` keep
  the allocation as history.

### Pricing with `QuoteProvider`

The kernel never interprets prices. Plug a `QuoteProvider` into `BookingService`:

```rust,ignore
let service = BookingService::new(store, clock, ServiceConfig::default())
    .with_quote_provider(Arc::new(MyPricingAdapter));
```

- The provider is called before persisting a hold, a direct booking or a reschedule.
- Return any JSON as `QuoteSnapshot` (amount, tax breakdown, currency, rate code…). It is stored
  on `Hold.quote` / `Booking.quote`, included in `GET` responses and in outbox event payloads.
- A hold's snapshot is copied to the booking when confirmed. On reschedule the snapshot is
  recomputed if a provider is configured (the `QuoteRequest` carries `booking_id = Some(...)` and
  the existing booking metadata); without a provider the previous snapshot is preserved.
- Return `Error::QuoteRejected("reason")` to refuse the operation: nothing is persisted and no
  event is emitted (`422 quote_rejected` over HTTP).
- **Keep pricing inputs in the booking metadata** if you want re-quotes on reschedule to work; the
  salon example shows this pattern.

### Events as the integration boundary

Every committed mutation appends an event to the outbox in the same transaction:
`hold.created`, `hold.released`, `hold.confirmed`, `booking.created`, `booking.cancelled`,
`booking.completed`, `booking.no_show`, `booking.rescheduled`. Poll them with
`GET /v1/events?after=<seq>` in `bookingd` (or `service.list_events`). This is where reminders,
Web Push/email, invoices or webhooks plug in without coupling them to the booking transaction.

### Time zones and DST

All schedule rules are local civil time in an IANA zone; all stored/returned instants are UTC.
In the examples `Europe/Andorra` is UTC+2 in July (CEST). Use `jiff` to convert local dates/times
to instants (as `local(...)` does in `crates/booking-examples/src/lib.rs`); don't do manual
offset arithmetic. The DST policy is covered in [`02-domain-model.md`](02-domain-model.md) and
by property tests (`crates/booking-core/tests/properties.rs`).

### Deterministic tests

Inject `Clock` and `IdGenerator` into `BookingService` to get stable tests:

```rust,ignore
let service = BookingService::new(store, Arc::new(my_clock), ServiceConfig::default())
    .with_id_generator(Arc::new(my_sequential_ids));
```

`crates/booking-examples/src/lib.rs` contains tiny `FixedClock`, `SequentialIds` and
`QuoteProvider` implementations you can copy as a starting point (they are example-only code, not
a stable API).

## Writing your own vertical: checklist

1. **What is the bookable unit?** A person, a room type, a table pool, a court, an item pool?
   Choose a `kind` slug and a `capacity`.
2. **When can it be booked?** Write the weekly windows in local time with an IANA zone; add
   exceptions for holidays and maintenance. Use `00:00`→`00:00` for 24/7.
3. **What are the timing rules?** Duration bounds, buffers (cleaning, turnaround), minimum notice
   and how far ahead customers may book.
4. **Search or check?** Fixed duration → `find_slots`; variable length → `check_availability`.
5. **What happens at checkout?** Hold with TTL, then confirm; or direct booking. Add
   `Idempotency-Key` on the HTTP API.
6. **What is product metadata?** Party size, guests, services, room preferences, asset tags — put
   them in `metadata`, not in the kernel.
7. **Do you need a price?** Implement `QuoteProvider` and keep pricing inputs in booking metadata
   if reschedules should re-quote.
8. **What consumes events?** Reminders, push/email, invoices, webhooks: read the outbox feed.
9. **Write the deterministic test.** Fixed clock + sequential ids + SQLite in a temp dir, and
   assert the lines that appear in your docs (see `crates/booking-examples/tests/scenarios.rs`).

## Full reference product

For a complete vertical product built on `bookingd` + the companion — padel court booking UI,
product pricing, `hold → simulated payment → confirm`, reference lookup and cancellation, signed
companion event/reminder hooks, front-desk day view, Docker Compose and an end-to-end test — see
[`examples/padel-club`](https://github.com/manustik/booking-kit/tree/main/examples/padel-club).

## Running the checks for the examples

```sh
cargo test -p booking-examples
cargo run -p booking-examples -- all
```

The workspace CI also runs the examples on every PR (`cargo test --workspace --locked`), so the
documented output and the test markers stay in sync.
