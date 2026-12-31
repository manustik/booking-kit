# 09 · Using booking-kit with LLMs and agents

This guide is for people who want an LLM, an AI coding assistant or an autonomous agent to
integrate, operate or generate code against `booking-kit` without guessing the contract.

It is written to be loaded into a model context, linked from a system prompt or handed to a coding
agent working in a repository that depends on `booking-kit`.

## 1. Feed the right context to the model

| Artifact | Live URL | Repository path | Use it for |
|---|---|---|---|
| `llms.txt` | [`/llms.txt`](https://manustik.github.io/booking-kit/llms.txt) | [`llms.txt`](https://github.com/manustik/booking-kit/blob/main/llms.txt) | Small index of every doc with one-line descriptions (the first thing to give an agent) |
| `llms-full.txt` | [`/llms-full.txt`](https://manustik.github.io/booking-kit/llms-full.txt) | [`llms-full.txt`](https://github.com/manustik/booking-kit/blob/main/llms-full.txt) | Single-file bundle of README, `AGENTS.md` and `docs/01`–`09` for large-context models |
| `openapi.json` | [`/openapi.json`](https://manustik.github.io/booking-kit/openapi.json) | [`openapi.json`](https://github.com/manustik/booking-kit/blob/main/openapi.json) | Source of truth for HTTP paths, request/response schemas, status codes and `429` responses |
| `AGENTS.md` | [`AGENTS.md`](https://github.com/manustik/booking-kit/blob/main/AGENTS.md) | [`AGENTS.md`](https://github.com/manustik/booking-kit/blob/main/AGENTS.md) | Conventions for coding agents that edit this repository |
| This guide | [`/09-llm-guide.html`](https://manustik.github.io/booking-kit/09-llm-guide.html) | `docs/09-llm-guide.md` | Recipes, system prompt, tool-calling guidance and error handling |

Practical tips:

- Give an agent **`llms.txt` first** and let it open only the chapters it needs; use
  `llms-full.txt` when the model has a large context window or the task spans several chapters.
- When generating an HTTP client or tool schemas, paste **only the relevant part of
  `openapi.json`** (or point a tool to the file). Do not paraphrase field names from memory.
- `llms.txt` and `llms-full.txt` are generated from the repository files by
  `node scripts/build-llms.mjs`; CI fails if they are stale.

## 2. What booking-kit is (and is not)

`booking-kit` is a **generalist booking kernel**: resources with capacity pools and policies,
schedules in IANA time zones, availability search, TTL holds, bookings with a small state machine,
atomic rescheduling and an outbox of events.

- It is **vertical-neutral**: a hotel room, a salon chair, a restaurant table, a padel court, a
  meeting room or a rental car are all modelled as resources. There are no domain-specific rules
  in the core.
- It does **not** implement payments, prices/taxes/discounts (a `QuoteProvider` hook stores opaque
  quotes), emails, reminders, webhooks, UI, channel sync or invoicing. Those belong in the product
  or in the optional [`booking-kit-companion`](https://github.com/manustik/booking-kit-companion).
- The **tenant always comes from the API key** on HTTP (never from a request field or URL path).
  There is no admin/cross-tenant endpoint in `bookingd`.
- Timestamps are RFC 3339 instants (UTC `Z` or an explicit offset); durations, TTLs and limits are
  **integer milliseconds**. Schedules carry an IANA timezone (for example `Europe/Andorra`).
- IDs are opaque UUID-shaped strings: return them, store them, never derive meaning from them.

Components:

| Piece | Language | Role |
|---|---|---|
| `booking-core` | Rust | Domain types, validation, availability engine, service layer, `Store` port |
| `booking-store-memory` / `-sqlite` / `-postgres` | Rust | Store implementations (tests, single-node SQLite, PostgreSQL with anti-overbooking constraints) |
| `booking-http` (`bookingd`) | Rust | Axum HTTP server + reusable router, OpenAPI 3.1, bearer API keys, idempotency, rate limiting, metrics, OTLP traces/metrics/logs |
| `booking-kit-companion` | Go (separate repo) | Optional automation: reminders, signed webhooks with retries/DLQ, iCal feed, dashboard |

## 3. Choose the integration path

| Goal | Use | Start with |
|---|---|---|
| A product, script or agent that manages bookings over HTTP | `bookingd` | Section 5 below, then `openapi.json` |
| A Rust service that embeds the kernel | `booking-core` + a store crate | Section 8 below, then `docs.rs` |
| A custom HTTP/router shape inside your own Rust service | `booking-http` router builders | `booking_http::build_router` / `build_router_with_rate_limit` |
| Reminders, signed webhooks, iCal subscription | `booking-kit-companion` | Section 9 below |
| React to every hold/booking change | Outbox: `GET /v1/events?after=<cursor>` | Section 5.11 |

## 4. Run `bookingd` locally

Single binary with SQLite (default feature):

```sh
cargo run -p booking-http -- api-key create --database booking.sqlite \
  --tenant 00000000-0000-4000-8000-000000000001 --label local
# Copy the printed token (shown once) into BOOKING_API_KEY.
cargo run -p booking-http -- serve --database booking.sqlite --bind 127.0.0.1:8080
```

Docker Compose with PostgreSQL (from the repository root):

```sh
docker compose up -d --build
docker compose run --rm bookingd api-key create \
  --tenant 00000000-0000-0000-0000-000000000001 --label local
```

Useful environment variables/flags for `serve`: `DATABASE_URL`, `BIND_ADDR`,
`BOOKING_RATE_LIMIT_RPS`/`--rate-limit-rps`, `BOOKING_RATE_LIMIT_BURST`, `--log-format json`,
`--otel-endpoint` (OTLP traces), `--otel-metrics-endpoint` / `--otel-logs-endpoint` (opt-in OTLP
metrics and logs), and the `BOOKING_*` input limits documented in
[`06-operations.md`](06-operations.md). Health probes: `GET /healthz`, `GET /readyz`.

## 5. End-to-end HTTP recipes

All `/v1/*` requests need `Authorization: Bearer <api-key>`. Write endpoints (`POST` holds,
confirm, bookings, cancel, reschedule) accept an `Idempotency-Key` header of 1–255 printable ASCII
characters without spaces.

```sh
export BOOKING_URL=http://127.0.0.1:8080
export BOOKING_API_KEY=bk_live_...   # keep this server-side; never put it in model output
export AUTH="Authorization: Bearer $BOOKING_API_KEY"
```

### 5.1 Create a resource

```sh
curl -sS -X POST "$BOOKING_URL/v1/resources" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{
    "kind": "staff",
    "name": "Ana",
    "policy": {
      "capacity": 1,
      "buffer_after_ms": 600000,
      "min_duration_ms": 1800000,
      "max_duration_ms": 7200000,
      "min_advance_ms": 3600000
    },
    "metadata": { "chair": 1 }
  }'
```

Returns `201` with the `Resource` (including `id`). `kind` is a lowercase slug you choose (`staff`,
`room`, `table`, `court`, `vehicle`, ...); the kernel never branches on it. `metadata` must be a
JSON object of at most 16 KiB serialized. The example dates in this section use Monday
`2027-07-19` (and the days after); replace them with a future weekday inside your resource schedule.

### 5.2 Set the schedule

```sh
curl -sS -X PUT "$BOOKING_URL/v1/resources/$RESOURCE_ID/schedule" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{
    "timezone": "Europe/Andorra",
    "windows": [
      {"weekday": "monday",    "start": "09:00:00", "end": "17:00:00"},
      {"weekday": "tuesday",   "start": "09:00:00", "end": "17:00:00"},
      {"weekday": "wednesday", "start": "09:00:00", "end": "17:00:00"},
      {"weekday": "thursday",  "start": "09:00:00", "end": "17:00:00"},
      {"weekday": "friday",    "start": "09:00:00", "end": "17:00:00"}
    ],
    "exceptions": []
  }'
```

Weekdays are lowercase English names; `windows` and `exceptions` are replaced atomically. The
schedule must exist before searching availability or creating holds/bookings on the resource.

### 5.3 Find slots

```sh
curl -sS -X POST "$BOOKING_URL/v1/availability/slots" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{
    "resource_ids": ["'$RESOURCE_ID'"],
    "from": "2027-07-20T07:00:00Z",
    "to": "2027-07-20T15:00:00Z",
    "duration_ms": 2700000,
    "step_ms": 900000,
    "units": 1,
    "limit": 20
  }'
```

Returns `200 { "slots": [ { "resource_id", "start", "end", "remaining_units" } ] }`. Pick a `from`
in the future inside the schedule; `from`/`to` are UTC instants even when the schedule uses a local
timezone. Defaults: `units = 1`; `limit` is bounded by the server's `max_slot_limit`.

### 5.4 Check exact availability

```sh
curl -sS -X POST "$BOOKING_URL/v1/availability/check" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{
    "items": [{
      "resource_id": "'$RESOURCE_ID'",
      "during": { "start": "2027-07-20T07:00:00Z", "end": "2027-07-20T07:45:00Z" },
      "units": 1
    }]
  }'
```

Returns `200 { "results": [ { "resource_id", "during", "units", "available", "remaining_units", "reason" } ] }`.
`available` is a boolean; when false, `reason` is one of `schedule_missing`, `resource_inactive`,
`outside_schedule`, `duration_not_allowed`, `advance_violation` or `insufficient_capacity`. The
batch count is bounded by the server (`max_availability_batch`, default 500).

### 5.5 Hold, then confirm (recommended checkout flow)

```sh
curl -sS -X POST "$BOOKING_URL/v1/holds" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: hold-attempt-1' \
  -d '{
    "allocations": [{
      "resource_id": "'$RESOURCE_ID'",
      "during": { "start": "2027-07-20T07:00:00Z", "end": "2027-07-20T07:45:00Z" },
      "units": 1
    }],
    "ttl_ms": 900000,
    "metadata": { "service": "Haircut", "customer_id": "c_123" }
  }'
```

Returns `201 Hold` with `id`, `status: "active"`, `expires_at` and the stored allocations
(`starts_at`, `ends_at`, `blocked_start`, `blocked_end`, `units`). Request allocations use
`during: { "start", "end" }`; responses expose the flattened instants.

```sh
curl -sS -X POST "$BOOKING_URL/v1/holds/$HOLD_ID/confirm" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: confirm-attempt-1' \
  -d '{ "metadata": { "payment_intent": "pi_123" } }'
```

Returns `201 Booking` with `status: "confirmed"` that carries the hold's allocations. A hold that
has expired or was released returns `409 hold_expired` / `hold_not_active`; create a new hold after
re-checking availability. Release a hold early with `DELETE /v1/holds/{id}` (idempotent). Holds are
purged lazily and by `bookingd sweep`.

### 5.6 Create a booking directly

```sh
curl -sS -X POST "$BOOKING_URL/v1/bookings" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: booking-attempt-1' \
  -d '{
    "allocations": [{
      "resource_id": "'$RESOURCE_ID'",
      "during": { "start": "2027-07-20T08:30:00Z", "end": "2027-07-20T09:15:00Z" },
      "units": 1
    }],
    "metadata": { "channel": "phone" }
  }'
```

Returns `201 Booking` (`status: "confirmed"`). Use this when no payment step (and therefore no
hold) is needed.

### 5.7 Read bookings

```sh
curl -sS "$BOOKING_URL/v1/bookings?resource_id=$RESOURCE_ID&status=confirmed&from=2027-07-19T00:00:00Z&to=2027-07-21T00:00:00Z&limit=50" \
  -H "$AUTH"
curl -sS "$BOOKING_URL/v1/bookings/$BOOKING_ID" -H "$AUTH"
```

Listings return `{ "items": [...], "next_cursor": "..." }` (newest first). Pass `?cursor=<next_cursor>`
for the next page; `status` accepts comma-separated values (`confirmed,cancelled,completed,no_show`).
`resource_id`, `from` and `to` filter by allocation and overlap.

### 5.8 Reschedule (atomic)

```sh
curl -sS -X POST "$BOOKING_URL/v1/bookings/$BOOKING_ID/reschedule" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: reschedule-attempt-1' \
  -d '{
    "allocations": [{
      "resource_id": "'$RESOURCE_ID'",
      "during": { "start": "2027-07-21T07:00:00Z", "end": "2027-07-21T07:45:00Z" },
      "units": 1
    }]
  }'
```

Only `confirmed` bookings can be rescheduled. The old allocations are released and the new ones
inserted in one transaction: if the new slot is not available the request fails (`409
insufficient_capacity`) and nothing changes. A successful reschedule emits
`booking.rescheduled` with the booking and `previous_allocations`.

### 5.9 Cancel, complete, no-show

```sh
curl -sS -X POST "$BOOKING_URL/v1/bookings/$BOOKING_ID/cancel" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: cancel-attempt-1' \
  -d '{ "reason": "customer requested" }'

curl -sS -X POST "$BOOKING_URL/v1/bookings/$BOOKING_ID/complete" -H "$AUTH"
curl -sS -X POST "$BOOKING_URL/v1/bookings/$BOOKING_ID/no-show" -H "$AUTH"
```

These return `200 Booking`. All three require a `confirmed` booking (`409 invalid_transition`
otherwise) and release active allocation capacity.

### 5.10 Other resource calls

- `GET /v1/resources` (optional `?kind=&active=`) → `{ "items": [...] }`; `GET /v1/resources/{id}`.
- `PATCH /v1/resources/{id}` with any of `name`, `policy`, `active`, `metadata`.
- `DELETE /v1/resources/{id}` → soft delete (`active: false`, idempotent). Existing holds/bookings
  stay valid and readable; new holds/bookings fail with `422 resource_inactive`.

### 5.11 Poll outbox events

```sh
curl -sS "$BOOKING_URL/v1/events?after=0&limit=100" -H "$AUTH"
```

Returns `{ "events": [...], "next_after": <number|null> }` ordered by `seq`. Persist `next_after` as
your cursor. Event kinds are `hold.created`, `hold.released`, `hold.confirmed`, `booking.created`,
`booking.cancelled`, `booking.completed`, `booking.no_show` and `booking.rescheduled` (the enum is
`#[non_exhaustive]`: tolerate unknown future kinds). Polling is the integration point for
reminders, emails, webhooks and analytics; the companion does this for you.

## 6. Copy-paste system prompt

Use this as the system/developer prompt (fill in the base URL and keep the API key in the tool
executor, not in the prompt):

```text
You manage bookings through booking-kit, a headless booking kernel exposed as an HTTP API
(OpenAPI 3.1 document: https://manustik.github.io/booking-kit/openapi.json).

Environment:
- API base URL: <BOOKING_URL>. Requests need "Authorization: Bearer <API_KEY>" (handled by your
  tools; never ask for or print the key).
- All timestamps are RFC 3339 instants with an explicit offset or Z. All durations and TTLs are
  integer milliseconds. Schedules use IANA timezones and weekday names in lowercase.

Rules:
1. Never invent fields or paths; if unsure, consult the OpenAPI document.
2. The tenant is implied by the API key. Never send tenant_id.
3. Before offering or creating a hold/booking, check availability with POST
   /v1/availability/slots (or /v1/availability/check for an exact interval). Do not assume a slot
   is free from previous results; availability changes.
4. Use the hold -> confirm flow when a payment or customer confirmation step exists:
   create hold with ttl_ms, then confirm the hold. Otherwise create a direct booking. Always send
   an Idempotency-Key on POST /v1/holds, /v1/holds/{id}/confirm, /v1/bookings,
   /v1/bookings/{id}/cancel and /v1/bookings/{id}/reschedule. Use one unique key per logical
   operation and reuse the SAME key when retrying that exact request. Never reuse a key with a
   different body.
5. Opaque IDs (resource_id, hold id, booking id) must be copied exactly from responses.
6. Interpret errors from application/problem+json: prefer the "code" field, then "status" and
   "errors" (field/message). On 409 insufficient_capacity re-check availability and propose another
   slot; on 409 hold_expired/hold_not_active create a new hold; on 409 invalid_transition fetch the
   booking and verify its status; on 409 idempotency_conflict generate a new key for the changed
   request; on 409 idempotency_in_progress retry the same request with the same key after a short
   delay; on 429 wait Retry-After seconds; on 422 adjust the input according to "errors"; on 5xx
   retry only idempotent reads or requests with the same Idempotency-Key.
7. Only confirmed bookings can be rescheduled, cancelled, completed or marked no-show.
8. Do not promise payments, prices, taxes, emails or webhooks: pricing is opaque quote metadata
   and notifications are a separate integration. Use metadata only for small JSON objects
   (<= 16 KiB) and never store secrets or card data in it.
```

## 7. Tool / function calling

There is no official MCP server yet; the supported path is to expose the HTTP endpoints as tools
(or MCP tools) in your own runtime. Keep the API key and base URL in the **tool executor**, and
give the model only validated tool arguments. Validate arguments against `openapi.json` before
calling `bookingd`.

Suggested tool set (least privilege first):

| Tool | HTTP call | Notes |
|---|---|---|
| `list_resources` | `GET /v1/resources` | Optional `kind`, `active` filters |
| `find_slots` | `POST /v1/availability/slots` | Model chooses resources/time window/duration; enforce sane ranges |
| `check_availability` | `POST /v1/availability/check` | Exact intervals |
| `list_bookings` / `get_booking` | `GET /v1/bookings`, `/v1/bookings/{id}` | Bound `limit`; return `next_cursor` |
| `create_hold` | `POST /v1/holds` | Executor supplies `Idempotency-Key` |
| `confirm_hold` / `release_hold` | `POST /v1/holds/{id}/confirm`, `DELETE /v1/holds/{id}` | Require the customer to have completed the payment step |
| `create_booking` | `POST /v1/bookings` | Direct booking when no hold is needed |
| `reschedule_booking` / `cancel_booking` | `POST /v1/bookings/{id}/reschedule`, `/cancel` | Destructive; consider requiring explicit human confirmation in the UI |
| `complete_booking` / `mark_no_show` | `POST /v1/bookings/{id}/complete`, `/no-show` | Staff-side actions |
| `list_events` | `GET /v1/events?after=&limit=` | For automation/inspection, not customer chat |

Illustrative tool schemas (derived from `openapi.json`; treat the OpenAPI document as the source
of truth):

```json
{
  "name": "find_slots",
  "description": "Find bookable start times for one or more resources in a time window.",
  "input_schema": {
    "type": "object",
    "required": ["resource_ids", "from", "to", "duration_ms", "step_ms"],
    "properties": {
      "resource_ids": { "type": "array", "items": { "type": "string", "format": "uuid" }, "minItems": 1, "maxItems": 32 },
      "from": { "type": "string", "format": "date-time" },
      "to": { "type": "string", "format": "date-time" },
      "duration_ms": { "type": "integer", "minimum": 1 },
      "step_ms": { "type": "integer", "minimum": 1 },
      "units": { "type": "integer", "minimum": 1 },
      "limit": { "type": "integer", "minimum": 1 }
    }
  }
}
```

```json
{
  "name": "create_hold",
  "description": "Temporarily reserve exact intervals for one customer until they pay or confirm.",
  "input_schema": {
    "type": "object",
    "required": ["allocations"],
    "properties": {
      "allocations": {
        "type": "array",
        "minItems": 1,
        "maxItems": 32,
        "items": {
          "type": "object",
          "required": ["resource_id", "during"],
          "properties": {
            "resource_id": { "type": "string", "format": "uuid" },
            "during": {
              "type": "object",
              "required": ["start", "end"],
              "properties": {
                "start": { "type": "string", "format": "date-time" },
                "end": { "type": "string", "format": "date-time" }
              }
            },
            "units": { "type": "integer", "minimum": 1 }
          }
        }
      },
      "ttl_ms": { "type": "integer", "minimum": 1 },
      "metadata": { "type": "object" }
    }
  }
}
```

Executor rules that keep LLM-driven retries safe:

- Generate the `Idempotency-Key` in code: for example a UUID per tool call, reused only when the
  executor retries the same HTTP request after a network error or 5xx/timeout.
- Retry `429` only after `Retry-After` seconds; never retry `401`, `404` or `422` unchanged.
- Keep the tool output small: return IDs, status, timestamps and slot lists, not full metadata
  blobs, and never return tokens or authorization headers.
- Enforce per-call limits (`limit`, batch sizes) regardless of what the model asks for.

## 8. Error handling cheat sheet

All API errors are `application/problem+json` with `type`, `title`, `status`, `code`, `detail` and
(when relevant) `errors: [{ "field", "message" }]`. Branch on `code`.

| Status | `code` | Meaning | What the agent should do |
|---|---|---|---|
| 400 / 422 | `validation_error` | Malformed JSON/shape (400) or invalid field values (422) | Read `errors` and fix the request; do not retry unchanged |
| 401 | `unauthorized` | Missing/invalid/revoked API key | Fix executor credentials; do not retry or reveal keys |
| 404 | `not_found` | Unknown id, or belongs to another tenant (no existence leak) | Re-list/re-fetch valid ids; do not probe other ids |
| 409 | `insufficient_capacity` | Slot taken concurrently | Re-check availability and offer alternatives |
| 409 | `hold_expired`, `hold_not_active` | Hold can no longer be confirmed | Create a new hold after re-checking availability |
| 409 | `invalid_transition` | Action not allowed from the current booking status | Fetch the booking and confirm its status |
| 409 | `idempotency_conflict` | Same key reused with a different body | Use a fresh key for the changed request |
| 409 | `idempotency_in_progress` | First request with that key is still running | Retry the same request with the same key shortly |
| 413 | `payload_too_large` | Body over 64 KiB | Shrink the body (metadata is limited to 16 KiB) |
| 422 | `schedule_missing`, `resource_inactive`, `outside_schedule`, `duration_not_allowed`, `advance_violation`, `overlapping_allocations`, `quote_rejected` | Semantic rejection | Adjust time window, duration, resource or metadata |
| 429 | `rate_limited` | Per-tenant rate limit (when enabled) | Wait `Retry-After` seconds, then retry |
| 500 / 503 | `internal_error` / `unavailable` | Store failure or not ready | Back off and retry reads / same-key writes; surface an incident if persistent |

## 9. Safety and guardrails

- **Keep API keys and ingestion tokens out of the model context.** Inject `Authorization` in the
  tool executor; never log it. `bookingd` stores only SHA-256 hashes of keys; manage them with
  `bookingd api-key list|rotate|revoke --tenant <tenant-uuid>` (`rotate` atomically replaces a
  key and prints the new token once).
- **The tenant is the key.** A model given one tenant's key cannot read or write another tenant's
  data (cross-tenant ids return `404`).
- **Problem details never include stack traces or secrets**; details of internal store errors go to
  `bookingd` logs only. Logs contain request id, trace id, method, path, status and latency, not
  bodies or tokens.
- **Metadata is product data.** Treat it as sensitive if it contains customer PII; it is stored
  verbatim and returned in API responses and outbox events.
- **Elevated/ops surfaces:** `/metrics`, `/healthz`, `/readyz` are unauthenticated by design;
  restrict them at the network layer. Keep `ADMIN_TOKEN` and `ICAL_TOKEN` of the companion out of
  LLM tool access unless the task is explicitly operational.
- **Limits are real:** request bodies are capped at 64 KiB; metadata at 16 KiB; 32 allocations per
  hold/booking/reschedule; default query range 31 days, allocation duration 366 days; pages max
  200; idempotency keys 255 chars. See [`06-operations.md`](06-operations.md#input-limits-and-dos-bounds).
- **Production posture:** terminate TLS in front of `bookingd`, enable `--rate-limit-rps` (or do
  global limiting at the proxy), keep backups of SQLite/PostgreSQL, and send OTLP telemetry (traces, metrics, logs) only to a
  collector you trust.

## 10. Rust embedding (when the agent writes code)

```sh
cargo add booking-core booking-store-sqlite tokio
```

```rust,ignore
use std::sync::Arc;
use booking_core::{BookingService, ServiceConfig, SystemClock};
use booking_store_sqlite::SqliteStore;

let store = SqliteStore::connect("booking.sqlite").await?;
let service = BookingService::new(store, Arc::new(SystemClock), ServiceConfig::default());
// Then use typed commands/queries: create_resource, set_schedule, find_slots, create_hold,
// confirm_hold, create_booking, reschedule_booking, cancel_booking, list_events, ...
```

- `ServiceConfig::default()` carries the same input limits as `bookingd`; tune it explicitly if
  needed.
- Every store must pass `booking-conformance`; the examples in `crates/booking-examples` and the
  reference flows in `crates/booking-conformance/src/lib.rs` are executable documentation. See
  [`10-embedding.md`](10-embedding.md) and `cargo run -p booking-examples --example embed --locked`
  for a complete embedded flow and the custom-store checklist.
- Public enums are `#[non_exhaustive]`: downstream code must include wildcard match arms.
- API docs: <https://docs.rs/booking-core>, <https://docs.rs/booking-http>,
  <https://docs.rs/booking-store-sqlite>, <https://docs.rs/booking-store-postgres>.

## 11. Automation companion

Reminders, signed webhooks (with backoff, DLQ and retry API), iCal feed, dashboard, metrics and
optional SQLite state live in the separate
[`booking-kit-companion`](https://github.com/manustik/booking-kit-companion) repository. It only
needs `BOOKING_URL`, `BOOKING_API_KEY` and target URLs/secrets; it never writes to `bookingd`.
An agent that needs notifications should deploy the companion or consume `GET /v1/events` itself,
not add notification logic to the kernel.

## 12. Keeping LLM docs in sync

- Edit the human docs under `docs/` (including this guide), `README.md` and `AGENTS.md`.
- Regenerate the LLM bundle and index: `node scripts/build-llms.mjs` (it writes `llms.txt`,
  `llms-full.txt` and their copies under `docs-site/src/`).
- CI runs `node scripts/build-llms.mjs --check` and fails if the generated files are stale.
- `openapi.json` is generated from the handlers; see `README.md` for the contract test/update
  command.
