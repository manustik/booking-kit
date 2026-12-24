# 06 · Operations guide

Practical notes for running `bookingd` and the stores in production.

## Backends

| Backend | URL / feature | Requirements | Notes |
|---|---|---|---|
| SQLite | file path (optional `sqlite://` prefix), feature `store-sqlite` (default) | SQLite 3.37+ | WAL mode, `foreign_keys=ON`, `busy_timeout=5s`, **one writer at a time** (`BEGIN IMMEDIATE`). Best for a single node / small deployment. |
| PostgreSQL | `postgres://…` / `postgresql://…`, feature `store-postgres` | PostgreSQL 15+, `btree_gist` extension | Row locks (`FOR UPDATE` on resources, sorted by id) + `EXCLUDE USING gist` over materialized unit rows; `tls-rustls-ring` enabled for managed providers. |

`bookingd` runs the embedded migrations on startup and creates its own `api_keys` /
`idempotency_keys` tables with `CREATE TABLE IF NOT EXISTS`. The PostgreSQL migration executes
`CREATE EXTENSION IF NOT EXISTS btree_gist`; the database role must be allowed to install it (or
pre-install it in `public`). The current implementation does not include a no-`btree_gist` mode.
Use a dedicated database or schema; never point it at a database with unrelated tables named like
the kernel's tables.

## Rescheduling and resource lifecycle

- `POST /v1/bookings/{id}/reschedule` atomically releases the old allocation rows and inserts the
  new ones (`booking.rescheduled` event carries `booking` and `previous_allocations`). Only
  `confirmed` bookings can be rescheduled; a failed reschedule rolls back completely and emits no
  event. `Idempotency-Key` is supported.
- `DELETE /v1/resources/{id}` is a **soft delete** (`active = false`, idempotent). Existing holds
  and bookings stay valid and readable; new holds/bookings fail with `422 resource_inactive`.
  Resources are never hard-deleted by the API.

## Maintenance: `bookingd sweep`

Run periodically (cron, systemd timer, Kubernetes CronJob), e.g. daily:

```sh
bookingd sweep --database "$DATABASE_URL" --outbox-retention-days 30
```

The command:

1. purges expired holds inside a write transaction (marks them `expired` and releases their
   allocations — lazy expiry already ignores them, this only reclaims rows);
2. deletes expired idempotency keys (`expires_at <= now`, 24 h TTL);
3. when `--outbox-retention-days` is given, deletes outbox events older than that many days.
   Omit it to keep the whole event feed. Make sure every consumer has processed events before
   pruning.

It prints a one-line summary with the number of idempotency keys and outbox events deleted. The
command is safe to run online (short transactions, no table locks beyond row locks).

## Observability

- **Metrics** — `GET /metrics` (no authentication) exposes Prometheus text format:

  ```
  bookingd_http_requests_total 42
  bookingd_http_responses_total{class="2xx"} 40
  bookingd_http_responses_total{class="4xx"} 2
  bookingd_http_responses_total{class="5xx"} 0
  bookingd_http_responses_total{class="other"} 0
  ```

  Scrape it from inside the deployment / private network; do not expose `/metrics` publicly.
- **Logs** — one structured `info` line per request (`http_request`, fields `method`, `path`,
  `status`, `elapsed_ms`) plus `tracing` warnings/errors for store conflicts and backend failures.
  Control verbosity with `RUST_LOG` (default `info`).
- **Health** — `GET /healthz` (process up) for liveness; `GET /readyz` (runs `SELECT 1` against the
  store; `503` problem+json when unreachable) for readiness.

## Tuning

- **PostgreSQL pool**: `PostgresStore::connect` uses a pool of 10 connections by default; each
  in-flight request holds at most one connection. Writers touching the same resource serialize on
  the resource row lock (`FOR UPDATE`) in id-order; throughput per hot resource is one writer at a
  time while different resources proceed in parallel.
- **SQLite**: a single writer is inherent to SQLite; `busy_timeout=5s` absorbs bursts. Keep the
  database on local disk (not a network filesystem). Use WAL checkpointing/backups (below) to
  control `-wal` growth.
- **Timeouts**: set `statement_timeout` at the role/database level for PostgreSQL. The HTTP layer
  caps request bodies at 64 KiB and limits lists (max 32 resources per slot query, 500 availability
  items, 1000 events per page, 200 bookings per page).
- **Graceful shutdown**: `bookingd serve` handles Ctrl-C and `SIGTERM`, stops accepting new
  connections and waits for in-flight requests.

## Backup and restore

### SQLite

Use SQLite's online backup while the service is running (never copy only the main file without the
WAL):

```sh
sqlite3 /data/booking.sqlite ".backup '/backups/booking-$(date +%F).sqlite'"
# or, from a SQL shell: VACUUM INTO '/backups/booking.sqlite';
```

Restore by stopping `bookingd`, replacing the database file with the backup and removing stale
`-wal` / `-shm` sidecars, then starting the service and checking `/readyz`.

### PostgreSQL

```sh
pg_dump --format=custom --dbname "$DATABASE_URL" --file booking-$(date +%F).dump
# restore into a fresh database:
createdb booking_restored
pg_restore --dbname "postgres://…/booking_restored" --no-owner booking-YYYY-MM-DD.dump
```

Migrations are embedded in the binaries; restoring an older dump and starting a newer `bookingd`
applies pending core migrations automatically. Restore also the `btree_gist` extension
(`pg_restore` includes `CREATE EXTENSION` when the dump contains it; if not, run it once as a
superuser).

## Security checklist

- Terminate TLS in front of `bookingd` (reverse proxy) unless it only listens on a private network.
- API keys are shown once by `bookingd api-key create`; only SHA-256 hashes are stored. Revoke by
  deleting the row or setting `revoked_at` (a CLI revoke command is not included yet). Rotate keys
  by creating a new one and retiring the old one.
- `GET /healthz`, `/readyz` and `/metrics` are unauthenticated by design; restrict them at the
  network layer if needed.
- `Idempotency-Key` values and request bodies are stored hashed/verbatim for 24 h in
  `idempotency_keys`; do not put secrets in request bodies that are not already part of your data.
- Error responses never include cross-tenant identifiers; unknown ids and other tenants' ids both
  return `404 not_found`.
- Set `RUST_LOG` conservatively in production; logs contain method, path (ids in path), status and
  latency, not request bodies or tokens.

## Current limitations (v0.4.x)

- In-process metrics are per instance (not aggregated across replicas); use Prometheus to sum them.
- No built-in rate limiting or `/metrics` authentication; put a reverse proxy in front if exposed.
- Only a `revoked_at` column exists for API keys; no revoke CLI yet.
- `bookingd` is single-process; run multiple replicas against the same PostgreSQL database and let
  the row locks + exclusion constraint coordinate writers.
