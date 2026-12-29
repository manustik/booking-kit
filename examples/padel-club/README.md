# Pista Pádel Club — reference product on booking-kit

![Pista Pádel Club booking UI](../../docs-site/src/assets/pista-padel.png)

A complete, runnable vertical product built on **booking-kit** (`bookingd`), the optional
**booking-kit-companion** (signed webhooks, reminders, iCal) and a small product layer:

- **Public booking site** (`public/`): static HTML/CSS/JS (no framework, no external assets, strict
  CSP) served by the product server - day strip + duration picker, per-court tabs, time-of-day
  filters, slot board with prices, ticket-style checkout modal, confirmation screen, booking
  self-service and the admin view.
- **Product API** (`server.mjs`, Node standard library only): prices, checkout orchestration,
  order storage, companion webhook verification and admin endpoints.
- **Booking kernel** (`bookingd`, SQLite or PostgreSQL): resources, schedules, availability, holds,
  bookings, outbox events.
- **Automation companion**: polled outbox events are delivered as signed webhooks to the product
  (`/hooks/booking-kit`); reminders are delivered signed to `/hooks/reminders`. The admin view shows
  the received notifications.

```text
                     ┌────────────────────────────┐
  Browser  ────────► │ product (Node, this folder)│───────► bookingd (Rust) ──► PostgreSQL/SQLite
  (public/)          │ static UI · product API    │  Authorization: Bearer PRODUCT'S bookingd key
                     │ pricing · orders · admin   │◄─────── signed webhooks/reminders ─────┐
                     └────────────────────────────┘                                         │
                                                                     booking-kit-companion ─┘
                                                                     (polls GET /v1/events)
```

The product server is the only component that knows the `bookingd` API key; the browser talks only
to the product API. Pricing, payment simulation, customer data, references and admin views live in
the product layer — **none of this is in booking-kit**.

## What it demonstrates

| Feature | Where |
|---|---|
| Three padel courts (`padel_court` kind) with 07:00–23:00 `Europe/Madrid` schedules, seeded idempotently | `server.mjs` (`seed`) |
| Product pricing: 60 min €7 off-peak / €11 peak; 90 min €10 off-peak / €16 peak; peak = weekends & weekdays from 18:00 | `server.mjs` (`quotePrice`) |
| Availability with prices from `POST /v1/availability/slots` (30-minute grid) | `GET /api/availability` |
| Checkout: `POST /v1/holds` (10 min TTL, `Idempotency-Key`) → simulated card payment → `POST /v1/holds/{id}/confirm` | `POST /api/checkout` |
| Conflict handling: double-booking returns `409 slot_unavailable`; declined payment releases the hold; expired hold returns `409 hold_expired` | `server.mjs` (`mapBookingError`) |
| Booking lookup by reference + email (both required) | `GET /api/bookings/:reference` |
| Idempotent cancellation (`POST /v1/bookings/{id}/cancel` with a stable idempotency key) | `POST /api/bookings/:reference/cancel` |
| Companion webhooks and reminders verified with HMAC-SHA256 (comma-separated rotation lists supported) | `POST /hooks/booking-kit`, `POST /hooks/reminders` |
| Front-desk view: every booking for a day from `bookingd`, joined to product orders, plus companion notifications | `GET /api/admin/day`, `GET /api/admin/notifications` |
| Product state persisted atomically (`product-state.json`, `0600`) across restarts | `PRODUCT_DATA_DIR` |

## Quick start with Docker Compose

Requires Docker (published images `ghcr.io/manustik/bookingd:1.3.0` and
`ghcr.io/manustik/booking-kit-companion:0.3.0`).

```sh
cd examples/padel-club
cp .env.example .env                    # replace the secret/token placeholders
docker compose up -d postgres bookingd
docker compose exec bookingd api-key create \
  --tenant 00000000-0000-4000-8000-000000000001 --label pista-product
# paste the printed token into .env as BOOKING_API_KEY
docker compose up -d --build
```

Open <http://127.0.0.1:3000>:

1. **Book a court**: pick a date/duration, choose a slot, enter a name + email, pay with the demo
   card `4242 4242 4242 4242` (any future `MM/YY`, any 3-digit CVC). You get a reference such as
   `PAD-7K2M9Q`.
2. **My booking**: enter the reference + email to view the booking and cancel it (the slot becomes
   available again immediately; cancelling twice is idempotent).
3. **Admin**: enter `ADMIN_TOKEN` from `.env` and choose **Load day** to see the day's bookings
   (status, customer, reference, price, totals) and the webhooks/reminders received from the
   companion. The companion polls every 5 seconds, so notifications appear a few seconds after a
   booking or cancellation; reminders appear when a reminder becomes due (configure short offsets
   such as `REMINDERS=15m,5m` to see one during a demo — note reminders are only scheduled if
   `start - offset` is still in the future when the booking is created).

Stop with `docker compose down` (add `-v` to delete PostgreSQL/companion/product volumes).

## Run locally without Docker

From the repository root:

```sh
# 1. bookingd with SQLite (terminal 1)
cargo run -p booking-http -- api-key create --database pista.sqlite \
  --tenant 00000000-0000-4000-8000-000000000001 --label pista-product
cargo run -p booking-http -- serve --database pista.sqlite --bind 127.0.0.1:8080

# 2. product server (terminal 2)
BOOKING_URL=http://127.0.0.1:8080 \
BOOKING_API_KEY=bk_live_... \
ADMIN_TOKEN=admin-demo \
WEBHOOK_SECRET=hook-demo \
REMINDER_SECRET=rem-demo \
PRODUCT_DATA_DIR=./examples/padel-club/data \
node examples/padel-club/server.mjs
# open http://127.0.0.1:3000

# 3. optional companion for notifications (terminal 3; build it from the companion repo)
BOOKING_URL=http://127.0.0.1:8080 BOOKING_API_KEY=bk_live_... \
WEBHOOK_URL=http://127.0.0.1:3000/hooks/booking-kit WEBHOOK_SECRET=hook-demo \
WEBHOOK_EVENTS='booking.*,hold.*' \
REMINDER_URL=http://127.0.0.1:3000/hooks/reminders REMINDER_SECRET=rem-demo \
STATE_FILE=./companion-state.json LISTEN_ADDR=127.0.0.1:8090 \
./booking-kit-companion
```

PowerShell: set the same variables with `$env:NAME = 'value'` before running
`node examples\padel-club\server.mjs` (the product server requires only Node 20+; no `npm install`).

## Configuration (product server)

| Env var | Default | Purpose |
|---|---|---|
| `PORT` / `HOST` | `3000` / `127.0.0.1` | Listen address for the UI, API and hooks (`0.0.0.0` in Docker) |
| `BOOKING_URL` | `http://127.0.0.1:8080` | `bookingd` base URL |
| `BOOKING_API_KEY` | — (required) | Tenant API key; never sent to the browser or logged |
| `PRODUCT_DATA_DIR` | `./data` (next to `server.mjs`) | Directory for `product-state.json` (orders + notifications, `0600`, atomic replace) |
| `ADMIN_TOKEN` | empty | Bearer token for `/api/admin/*`; empty leaves admin endpoints open (a warning is logged) |
| `WEBHOOK_SECRET` | empty | HMAC secret(s) for `/hooks/booking-kit` (comma-separated newest-first rotation list); empty rejects hooks with `503` |
| `REMINDER_SECRET` | empty | HMAC secret(s) for `/hooks/reminders`; empty rejects hooks with `503` |
| `TENANT_ID` | `00000000-0000-4000-8000-000000000001` | Tenant UUID used by the compose `api-key create` command shown in logs/docs (informational) |

`bookingd` itself needs no special configuration here; the product seeds the three courts and
their schedules on first start (`GET /v1/resources?kind=padel_court`, create missing resources,
create schedules only when missing). Seeding is retried lazily if `bookingd` is not ready yet.

## API reference (product server)

All error responses are `application/problem+json` with `type`, `title`, `status`, `code`,
`detail` and optional `errors` (`[{ field, message }]`).

| Method | Path | Auth | Description |
|---|---|---|---|
| `GET` | `/` and static assets (`/app.js`, `/styles.css`, `/favicon.svg`) | none | Booking UI with strict CSP (`default-src 'none'`, self-hosted assets only) |
| `GET` | `/healthz` | none | Product process is up |
| `GET` | `/readyz` | none | Product can reach `bookingd` and courts are seeded (`503` otherwise) |
| `GET` | `/api/catalog` | none | Club info, courts, durations and prices, payment info, hook/admin hints |
| `GET` | `/api/availability?date=YYYY-MM-DD&duration=60\|90` | none | Slots per court with product prices (`409/422/503` mapped from bookingd) |
| `POST` | `/api/checkout` | none | Body: `court_key`, `start` (ISO-8601 from availability), `duration_minutes`, `customer {name,email}`, `payment {card_number,expiry,cvc}`. Returns `201 { order }`; errors: `402 payment_declined`, `409 slot_unavailable`, `409 hold_expired`, `422 validation_error` |
| `GET` | `/api/bookings/:reference?email=...` | reference + email | Booking card with live `bookingd` status (`404` if either does not match) |
| `POST` | `/api/bookings/:reference/cancel` | reference + email in body | Body `{ email, reason? }`; idempotent cancellation, returns the updated order |
| `GET` | `/api/admin/day?date=YYYY-MM-DD` | admin | Bookings for the local day (all statuses) joined with product orders, plus confirmed count and confirmed value |
| `GET` | `/api/admin/notifications?limit=50` | admin | Most recent companion webhooks/reminders (max 100 kept) |
| `POST` | `/hooks/booking-kit` | `X-Booking-Signature` | Companion event webhook (HMAC-SHA256 over the raw body; accepts any signature in a comma-separated rotation header); records a notification and syncs order status for `booking.*` events |
| `POST` | `/hooks/reminders` | `X-Booking-Signature` | Companion reminder webhook; records a reminder notification |

Example checkout:

```sh
curl -sS -X POST http://127.0.0.1:3000/api/checkout \
  -H 'Content-Type: application/json' \
  -d '{
    "court_key": "center",
    "start": "2027-07-19T08:00:00Z",
    "duration_minutes": 60,
    "customer": { "name": "Alex Padel", "email": "alex@example.com" },
    "payment": { "card_number": "4242 4242 4242 4242", "expiry": "12/34", "cvc": "123" }
  }'
```

## Tests

`test/product.test.mjs` is an end-to-end test (Node test runner, no dependencies) that starts a
real `bookingd` (SQLite) and the product server, then checks the UI asset/CSP responses, catalog,
availability + pricing rules (including off-peak/peak), declined payment with hold release,
successful checkout, double-booking conflict, lookup auth, idempotent cancellation + slot release,
admin auth/day view, signed companion event/reminder hooks (including rotation list acceptance)
and state persistence across a product restart.

```sh
# from the repository root, after building bookingd:
cargo build -p booking-http --locked
node --test examples/padel-club/test/product.test.mjs
# or with an explicit binary:
BOOKINGD_BIN=/path/to/bookingd node --test examples/padel-club/test/product.test.mjs
```

CI runs the test in the `ci` job on every PR.

## Production checklist / limitations

This is a **reference product**, deliberately small enough to read end to end:

- **Payments are simulated** (`mock` provider). In production, replace `chargeMockPayment` with a
  real PSP: create the hold first, redirect/confirm payment with the provider, confirm the hold
  only after a signed PSP webhook (or synchronous capture) succeeds, store only the PSP
  reference/last4, and handle refunds/chargebacks. Never store raw card data.
- **Notifications are simulated**: companion events/reminders are verified and stored in
  `product-state.json` and shown in the admin view instead of sending email/push. Swap
  `pushNotification` (or the hook handlers) for your email/SMS/push provider.
- **Single product instance**: the order/reference logic and JSON state assume one product process
  and one `bookingd` tenant; `bookingd` itself scales with PostgreSQL, and the companion should run
  as a single active instance.
- **Cancellation policy** is "free cancellation any time before the court is in use"; add your own
  time-window/fee rules in the product layer if needed. Rescheduling is available in `bookingd`
  (`POST /v1/bookings/{id}/reschedule`, `Idempotency-Key`) and can be exposed as another product
  endpoint.
- **Auth**: customers are identified by reference + email (good enough for a guest checkout demo;
  add real accounts/OTP for production); `/api/admin/*` uses a static bearer token — put the
  product behind TLS and a reverse proxy, use strong random secrets, rotate them, and consider SSO
  for staff.
- **Data**: `product-state.json` contains customer names, emails and payment references; treat
  `PRODUCT_DATA_DIR` as sensitive (`0700` dir, `0600` file). `bookingd` also stores metadata
  (name, email, price, reference) in its database/outbox events; keep backups private.
- **Security headers**: static assets are served with a strict CSP (`default-src 'none'`,
  self-hosted scripts/styles only) and `no-store`; the product API caps bodies at 32 KiB (hooks
  64 KiB), validates all inputs and never logs request bodies, API keys or card data.
- **Images**: the product Dockerfile uses `node:24-alpine` and runs as the non-root `node` user
  with a `/data` volume and a `/readyz` healthcheck.
