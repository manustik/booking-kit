# booking-kit demo

A tiny reference product on top of the kernel: a static salon booking UI calling the real
`bookingd` HTTP API. It exists to show what a product built on `booking-kit` looks like — the
kernel owns schedules, capacity, holds, bookings and events; this folder is just product code.

- **No npm dependencies, no build step.** The UI is plain HTML + CSS + JavaScript (`demo/public/`).
- **One command.** `demo/run.mjs` creates a temporary SQLite database, creates a demo API key, seeds
  two stylists (`Ana` and `Luis`) with Mon–Fri 09:00–17:00 schedules in `Europe/Andorra`, starts
  `bookingd`, and serves the UI plus a same-origin `/v1` proxy on `http://127.0.0.1:5173`.
- **Ephemeral data.** Everything lives in a temporary directory that is deleted when the demo
  stops; the API key only lives in memory and in the local `/demo-config.js` response.

## Run it

Requirements: a Rust toolchain (MSRV 1.94) and Node.js 18+ (Node 20+ recommended).

```sh
# from the repository root
cargo build -p booking-http --locked
node demo/run.mjs
# open http://127.0.0.1:5173
```

Press `Ctrl+C` in the terminal to stop `bookingd` and remove the temporary database.

Optional environment variables:

| Variable | Default | Purpose |
|---|---|---|
| `DEMO_PORT` | `5173` | Port for the UI + proxy server |
| `DEMO_BACKEND_PORT` | `18080` | Port for the spawned `bookingd` process |
| `BOOKINGD_BIN` | `target/debug/bookingd(.exe)` or `target/release/...` | Use a specific `bookingd` binary |

## What you can do in the UI

1. Pick a stylist, a weekday date and a duration (30–120 min). Slots are searched with
   `POST /v1/availability/slots` (15-minute grid, 10-minute cleanup buffer).
2. Click a start time. The UI calls `POST /v1/holds` with a **10-minute TTL** and an
   `Idempotency-Key`; the slot disappears from the list while the hold is active.
3. **Confirm booking** calls `POST /v1/holds/{id}/confirm` (idempotent) and turns the hold into a
   booking; **Release hold** calls `DELETE /v1/holds/{id}` and frees the capacity.
4. Active bookings are listed from `GET /v1/bookings` and can be cancelled
   (`POST /v1/bookings/{id}/cancel`).
5. The right-hand feed polls `GET /v1/events` so you can watch `hold.created`, `hold.confirmed`,
   `booking.created`, `booking.cancelled`… as they happen.

The demo server uses a same-origin proxy for `/v1/*`, so the browser needs no CORS configuration
and no API key handling beyond the local demo config. There is no `QuoteProvider` wired into the
spawned `bookingd`; pricing is a product concern (see [`docs/07-verticals.md`](../docs/07-verticals.md)
and `HotelQuoteProvider`/`SalonQuoteProvider` in `crates/booking-examples`).

## Headless smoke test

`node demo/run.mjs --smoke` starts the same stack, exercises the proxy and the full
slot → hold → confirm → cancel → events flow with `fetch`, verifies that an unauthenticated request
returns `401`, then shuts down and cleans up. CI runs it on every PR; it exits non-zero on failure.

## Files

| Path | Purpose |
|---|---|
| `run.mjs` | Zero-dependency launcher: temp DB, API key, seed, `bookingd` child process, static server + `/v1` proxy, `--smoke`. |
| `public/index.html` | Page structure (booking form, slots, checkout, bookings, events). |
| `public/app.js` | UI logic: slot search, hold countdown, confirm/release, cancel, outbox polling, timezone conversion. |
| `public/styles.css` | Styling (responsive, no framework). |
| `public/favicon.svg` | Small icon. |

## Notes

- This runner is strictly for local demos and tests: it serves an API key to the local browser and
  binds to `127.0.0.1` only. Do not deploy it to production or expose it publicly.
- If the ports are busy, override them: `DEMO_PORT=5180 DEMO_BACKEND_PORT=18081 node demo/run.mjs`.
- The UI uses the browser's `Intl` API to convert local picker times in `Europe/Andorra` to RFC 3339
  UTC instants (including DST), matching how `bookingd` stores them.
