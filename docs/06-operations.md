# 06 · Operations guide

Practical notes for running `bookingd` and the stores in production.

## Backends

| Backend | URL / feature | Requirements | Notes |
|---|---|---|---|
| SQLite | file path (optional `sqlite://` prefix), feature `store-sqlite` (default) | SQLite 3.37+ | WAL mode, `foreign_keys=ON`, `busy_timeout=5s`, **one writer at a time** (`BEGIN IMMEDIATE`). Best for a single node / small deployment. |
| PostgreSQL | `postgres://…` / `postgresql://…`, feature `store-postgres` | PostgreSQL 15+ (CI: 15, 16, 17, 18), `btree_gist` extension | Row locks (`FOR UPDATE` on resources, sorted by id) + `EXCLUDE USING gist` over materialized unit rows; `tls-rustls-ring` enabled for managed providers. |

`bookingd` runs the embedded migrations on startup and creates its own `api_keys` /
`idempotency_keys` tables with `CREATE TABLE IF NOT EXISTS`. The PostgreSQL migration executes
`CREATE EXTENSION IF NOT EXISTS btree_gist`; the database role must be allowed to install it (or
pre-install it in `public`). The current implementation does not include a no-`btree_gist` mode.
Use a dedicated database or schema; never point it at a database with unrelated tables named like
the kernel's tables.

## Release artifacts and verification

Every `v*` tag publishes verifiable artifacts from GitHub Actions:

- **Binaries** (`release.yml`): `bookingd` for `x86_64-unknown-linux-gnu`,
  `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin`, `x86_64-apple-darwin` and
  `x86_64-pc-windows-msvc`, packaged as `bookingd-v<version>-<target>.tar.gz` (`.zip` on Windows)
  with `LICENSE`, `README.md` and a combined `SHA256SUMS`. The binary is built with the default
  features (`store-sqlite`, `otel`) plus `store-postgres`, so it accepts either a SQLite path or a
  `postgres://` URL in `DATABASE_URL`. Linux binaries are built on Ubuntu 22.04 (glibc 2.35+).
  Verify checksums with `sha256sum -c SHA256SUMS --ignore-missing` and provenance with
  `gh attestation verify <archive> --repo manustik/booking-kit`.
  `Release binaries` publishes Linux and Windows archives plus `SHA256SUMS` without waiting for
  macOS. The darwin archives are built by the separate `Release binaries (macOS)` workflow
  (hosted macOS runners for public repositories can queue for a long time or be cancelled); when
  it completes it uploads both darwin archives and refreshes `SHA256SUMS` in the same release.
  Both workflows accept a `tag` input so an existing release can be rebuilt/re-attached without
  moving the tag:
  `gh workflow run release.yml --ref main -f tag=vX.Y.Z` and
  `gh workflow run macos-binaries.yml --ref main -f tag=vX.Y.Z`.
- **Container image** (`container.yml`): `ghcr.io/manustik/bookingd:<version>` (also
  `<major>.<minor>` and `latest`) for `linux/amd64` and `linux/arm64`, built with Buildx
  SBOM + provenance attestations and signed keyless with cosign:

  ```sh
  cosign verify ghcr.io/manustik/bookingd:1.3.0 \
    --certificate-identity-regexp 'https://github.com/manustik/booking-kit/.github/workflows/container.yml@refs/tags/v.*' \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com
  gh attestation verify oci://ghcr.io/manustik/bookingd:1.3.0 --repo manustik/booking-kit
  ```

- **Crates** (`publish.yml`): published to crates.io via Trusted Publishing (OIDC), in dependency
  order, after checking the tag matches the workspace version.

Release checklist: the `Release PR` workflow (`release-plz.yml`, configured by `release-plz.toml`)
opens or updates a PR with the next workspace version, `Cargo.lock` and the root `CHANGELOG.md`
generated from Conventional Commits; review it, add any manual notes (migration guide, README/docs
version mentions) and regenerate `openapi.json` on the release branch
(`UPDATE_OPENAPI=1 cargo test -p booking-http --test api openapi_document_matches_committed_contract`,
since `info.version` embeds the workspace version), merge it after CI is green, create and push the annotated tag
`vX.Y.Z` (this triggers the binary release and container image workflows), then run the
`Publish to crates.io` workflow on `main` with `tag=vX.Y.Z`. If the release PR was opened with the
default `GITHUB_TOKEN`, its pull-request checks do not start by themselves: close and reopen the PR
once (or configure the optional `RELEASE_PLZ_TOKEN` secret).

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
  bookingd_http_request_duration_seconds_bucket{le="0.005"} 30
  ...
  bookingd_http_request_duration_seconds_bucket{le="+Inf"} 42
  bookingd_http_request_duration_seconds_sum 0.412000
  bookingd_http_request_duration_seconds_count 42
  ```

  Scrape it from inside the deployment / private network; do not expose `/metrics` publicly.
- **Logs** - one structured `info` line per request (`http_request`, fields `request_id`,
  `trace_id`, `method`, `path`, `status`, `elapsed_ms`) plus `tracing` warnings/errors for store
  conflicts and backend failures. Control verbosity with `RUST_LOG` (default `info`) and format with
  `--log-format json` / `LOG_FORMAT=json` (one JSON object per line).
- **Request and trace correlation** - every response carries `x-request-id`: a client-supplied
  value (1-128 chars of `A-Za-z0-9._-`) is echoed, otherwise `bookingd` generates a UUID. The same
  id appears in the request log line. When trace export is enabled, responses also carry a W3C
  `traceparent` header and log lines include the 32-hex `trace_id`; a valid incoming W3C
  `traceparent` (version `00`, lowercase hex, non-zero trace/span ids) becomes the parent of the
  `http_request` span, so downstream services and the exported trace share the same trace id.
  Malformed values (wrong length, uppercase hex, all-zero ids, version `ff`) are ignored and a new
  trace is started; an unsampled parent (`flags` `00`) is propagated as unsampled.
- **OpenTelemetry (optional, OTLP/HTTP)** - three independent signals, all exported as OTLP/HTTP
  protobuf with resource service name `OTEL_SERVICE_NAME` or `bookingd`; full endpoint URLs are
  used verbatim and validated at startup (`http://` or `https://` with a host, no whitespace):
  - **Traces** - set `--otel-endpoint http://collector:4318/v1/traces` (`BOOKING_OTEL_ENDPOINT`),
    or the standard `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` (verbatim) / `OTEL_EXPORTER_OTLP_ENDPOINT`
    (base URL, `/v1/traces` appended). Each HTTP request produces a server span (`http_request`
    with method, path, status, request id) and each store round trip a child span (`store.query`
    with `db.system` = `sqlite`/`postgresql` and `db.operation.name`) - no SQL text or request
    bodies are captured.
  - **Metrics** - opt-in: set `--otel-metrics-endpoint http://collector:4318/v1/metrics`
    (`BOOKING_OTEL_METRICS_ENDPOINT`) or `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`. A periodic reader
    (15 s) exports `bookingd.http.requests`, `bookingd.http.responses` (attribute `class` =
    `2xx`/`4xx`/`5xx`/`other`) and the `bookingd.http.request.duration` histogram (seconds, same
    explicit buckets as `/metrics`), mirroring the Prometheus counters. `OTEL_EXPORTER_OTLP_ENDPOINT`
    alone does not enable metrics.
  - **Logs** - opt-in: set `--otel-logs-endpoint http://collector:4318/v1/logs`
    (`BOOKING_OTEL_LOGS_ENDPOINT`) or `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`. A
    `tracing` -> OpenTelemetry bridge exports events at the configured `RUST_LOG` level (request
    lines, startup, warnings/errors) while stdout text/JSON logs are unchanged.
    `OTEL_EXPORTER_OTLP_ENDPOINT` alone does not enable logs.

  Export requires the default `otel` Cargo feature of `booking-http`; pending spans, metrics and
  logs are flushed on graceful shutdown. OTLP/gRPC transport and automatic/propagated trace
  sampling are not included. **Smoke check against a collector:** start an OTLP/HTTP receiver (for
  example the `observability/` stack), run `bookingd --database demo.sqlite serve --bind
  127.0.0.1:8080` with `BOOKING_OTEL_ENDPOINT=http://127.0.0.1:4318/v1/traces`,
  `BOOKING_OTEL_METRICS_ENDPOINT=http://127.0.0.1:4318/v1/metrics`,
  `BOOKING_OTEL_LOGS_ENDPOINT=http://127.0.0.1:4318/v1/logs`, call `GET /healthz`, and check that
  the collector receives a log immediately, a trace within a few seconds and a metric batch within
  15 s. `/metrics` keeps working independently.
- **Health** - `GET /healthz` (process up) for liveness; `GET /readyz` (runs `SELECT 1` against the
  store; `503` problem+json when unreachable) for readiness.
- **Local observability stack**: [`observability/`](../observability/README.md) contains a ready-made
  Compose overlay with Prometheus (scraping `/metrics` plus the collector's exported OTLP metrics,
  with alert rules for downtime, 5xx rate, p95 latency and elevated 4xx), Grafana (provisioned
  `bookingd overview` dashboard), Tempo + OpenTelemetry Collector (OTLP traces, metrics and logs),
  and Loki + Grafana Alloy (Docker JSON logs). The collector forwards OTLP metrics to Prometheus
  and OTLP logs to Loki; the overlay enables all three OTLP signals on `bookingd`. Start it with
  `docker compose -f docker-compose.yml -f observability/docker-compose.observability.yml up -d --build`
  and open <http://127.0.0.1:3000>. CI validates the Compose overlay and the Prometheus config and
  rules on every PR.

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
- **Runtime controls (`bookingd serve`)**: limits and logging can be tuned without rebuilding or
  embedding the library. Every flag has an environment variable:

  | Flag | Env | Default |
  |---|---|---|
  | `--max-hold-ttl-ms` | `BOOKING_MAX_HOLD_TTL_MS` | 3600000 (60 min) |
  | `--default-hold-ttl-ms` | `BOOKING_DEFAULT_HOLD_TTL_MS` | 900000 (15 min) |
  | `--max-allocations` | `BOOKING_MAX_ALLOCATIONS` | 32 |
  | `--max-slot-limit` | `BOOKING_MAX_SLOT_LIMIT` | 1000 |
  | `--max-availability-batch` | `BOOKING_MAX_AVAILABILITY_BATCH` | 500 |
  | `--max-page-size` | `BOOKING_MAX_PAGE_SIZE` | 200 (1..=200; lowers default page size too) |
  | `--max-query-range-ms` | `BOOKING_MAX_QUERY_RANGE_MS` | 2678400000 (31 days) |
  | `--max-allocation-duration-ms` | `BOOKING_MAX_ALLOCATION_DURATION_MS` | 31622400000 (366 days) |
  | `--rate-limit-rps` | `BOOKING_RATE_LIMIT_RPS` | unset (disabled) |
  | `--rate-limit-burst` | `BOOKING_RATE_LIMIT_BURST` | same as RPS |
  | `--log-format` (global) | `LOG_FORMAT` | `text` (`json` for structured logs) |
  | `--otel-endpoint` (global) | `BOOKING_OTEL_ENDPOINT` (also `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` / `OTEL_EXPORTER_OTLP_ENDPOINT`) | unset (OTLP trace export disabled) |
  | `--otel-metrics-endpoint` (global) | `BOOKING_OTEL_METRICS_ENDPOINT` (also `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`) | unset (OTLP metrics export disabled) |
  | `--otel-logs-endpoint` (global) | `BOOKING_OTEL_LOGS_ENDPOINT` (also `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`) | unset (OTLP logs export disabled) |

  `bookingd` refuses to start on zero/invalid limits or when the default hold TTL exceeds the
  maximum hold TTL. Embedders can use the same knobs through `ServiceConfig`,
  `build_router_with_rate_limit` and `RateLimiter`.
- **Rate limiting**: when `--rate-limit-rps` is set, every authenticated `/v1` request consumes one
  token from a per-tenant token bucket that refills at RPS up to `--rate-limit-burst` (default RPS).
  Every authenticated `/v1` response carries `RateLimit-Limit` (burst), `RateLimit-Remaining`
  (tokens left after this request) and `RateLimit-Reset` (delta-seconds until the bucket is full).
  Exhausted buckets return `429` `application/problem+json` with `code: "rate_limited"`,
  `Retry-After` and the same `RateLimit-*` headers. `/healthz`, `/readyz` and `/metrics` are not
  limited and carry no `RateLimit-*` headers; unauthenticated requests still get the normal `401`
  without consuming a token. The limiter is in-process and per replica: use a reverse proxy for
  global/IP limits and for multiple replicas.

## Automation companion

[`booking-kit-companion`](https://github.com/manustik/booking-kit-companion) is an optional separate
Go service that consumes `GET /v1/events` from `bookingd`:

- schedules pre-booking reminders (`REMINDERS=24h,1h`) and cancels/replaces them on reschedule or
  cancellation;
- delivers HMAC-SHA256 signed webhooks for every outbox event with exponential-backoff retries, a
  persistent dead-letter queue and a retry API;
- renders an iCal feed of confirmed bookings (`/ical/<ICAL_TOKEN>.ics` or `/ical.ics`);
- exposes `/healthz`, `/metrics` (Prometheus), `/api/status`, `/api/bookings`, `/api/reminders`,
  `/api/deliveries`, `/api/dlq` and `POST /api/dlq/{id}/retry`.

It is stateless with respect to `bookingd` (its own JSON state file, `0600`) and ships with a
non-root Docker image, an example signed webhook receiver and a `docker-compose.yml` stack with
PostgreSQL, `bookingd` and the companion. Keep its `BOOKING_API_KEY`, `WEBHOOK_SECRET`,
`REMINDER_SECRET`, `ADMIN_TOKEN` and `ICAL_TOKEN` in environment variables and treat its state file
as sensitive (it contains raw event payloads). See the repository README for the full configuration
and security notes.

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

**Restore drill (CI-tested):** `node scripts/restore-drill.mjs --bookingd target/debug/bookingd`
starts a temporary `bookingd`, creates an API key/resource/schedule/booking, stops the server,
copies `booking.sqlite` plus any `-wal`/`-shm` sidecars to a backup directory, deletes the live
files, verifies a fresh database no longer knows the key/booking, restores the copied files and
verifies the booking and metadata are readable again with the original API key. The `ci` job runs
this drill on every PR. For a stopped-server file backup, copying the database file together with
any `-wal`/`-shm` sidecars (or using `sqlite3 .backup` / `VACUUM INTO` while running) is the
supported procedure; never copy only the main file while a WAL contains committed data.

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

Restore drill: restore the dump into a fresh database, start `bookingd` against it on a spare
port (`bookingd --database "$RESTORED_URL" serve --bind 127.0.0.1:8081`), check `/readyz`, then
read a known booking (`GET /v1/bookings/<id>`) and a license/API key created before the backup.
Run this on a schedule against a copy of production backups (and record how long it takes) so a
backup is only considered valid after a successful restore.

## Input limits and DoS bounds

Every request is bounded so that a single call cannot trigger unbounded CPU, memory or database
work. Most limits live in `ServiceConfig` (so embedders can tighten them); the HTTP body cap and
idempotency-key validation live in `bookingd`.

| Area | Limit | Where | Error |
|---|---|---|---|
| HTTP request body | 64 KiB | `bookingd` (`DefaultBodyLimit`) | `413 payload_too_large` (problem+json) |
| Metadata (resource, hold, booking) | 16 KiB serialized JSON object | `booking-core` | `422 validation_error` (`metadata`) |
| Resource name / kind | 120 chars / 1..=32 bytes | `booking-core` | `422 validation_error` |
| Capacity / buffers | 100,000 units / 7 days | `booking-core` | `422 validation_error` |
| Schedule | 64 weekly windows, 400 exceptions, 16 windows per exception | `booking-core` | `422 validation_error` |
| Schedule resolution span | 3660 days (~10 years) per resolution | `booking-core` (`MAX_SCHEDULE_RESOLUTION_DAYS`) | `422 validation_error` |
| `find_slots` span / each `check_availability` item | 31 days (`max_query_range`) | `booking-core` (`ServiceConfig`) | `422 validation_error` |
| Hold / booking / reschedule allocation duration | 366 days (`max_allocation_duration`) | `booking-core` (`ServiceConfig`) | `422 validation_error` |
| Allocations per hold / booking / reschedule | 32 (`max_allocations`) | `booking-core` (`ServiceConfig`) | `422 validation_error` |
| Slot query | 32 resources, limit 1..=1000 (default 200) | `booking-core` (`max_slot_limit`) | `422 validation_error` |
| Availability batch | 500 items (`max_availability_batch`) | `booking-core` (`ServiceConfig`) | `422 validation_error` |
| Booking page / events page | default 50, max 200 / max 1000 | `booking-core` | `422 validation_error` |
| Hold TTL | default 15 min, max 60 min | `booking-core` (`ServiceConfig`) | `422 validation_error` |
| Cancel reason | 500 chars | `booking-core` | `422 validation_error` |
| `Idempotency-Key` | 1..=255 printable ASCII, no spaces | `bookingd` | `422 validation_error` |

The 31-day query range and 366-day allocation cap are defaults: raise them in `ServiceConfig` when
embedding the library if a vertical needs longer stays (e.g. annual rentals), keeping in mind that
schedule resolution walks the calendar day by day and `MAX_SCHEDULE_RESOLUTION_DAYS` is the hard
ceiling.

## Security checklist

- **TLS and network**: terminate TLS in front of `bookingd` (reverse proxy) unless it only listens
  on a private network; do not expose the SQLite file or PostgreSQL port publicly.
- **Rate limiting and timeouts**: `bookingd` has an optional in-process per-tenant token bucket
  (`--rate-limit-rps` / `--rate-limit-burst`, off by default, `429 rate_limited` + `Retry-After` +
  `RateLimit-*` headers).
  Because it is per replica and tenant-scoped, also configure per-IP/global limits, connection
  limits and request/read timeouts at the reverse proxy (or a service mesh).
- **API keys**: 256-bit random keys prefixed with `bk_`, shown once by `bookingd api-key create`;
  only their SHA-256 hash and metadata are stored. `bookingd api-key list --tenant <tenant-uuid>`
  prints id, status (`active`/`revoked`), timestamps and label but never a token or hash.
  `bookingd api-key rotate --tenant <tenant-uuid> --id <key-uuid> [--label <label>]` atomically
  revokes the old key and prints the new id + token once (both changes commit together or neither
  does). `bookingd api-key revoke --tenant <tenant-uuid> --id <key-uuid>` revokes immediately.
  Never log or commit keys; treat the local SQLite database as sensitive because it contains key
  hashes and customer metadata.
- **Tenant isolation**: the tenant always comes from the authenticated API key, never from the URL
  or body; cross-tenant ids return `404 not_found` without revealing existence. Legacy/unknown
  routes do not leak stack traces; errors use RFC 9457 `application/problem+json` and internal
  store errors return a generic `internal_error` while details go to logs.
- **SQL**: all queries use bound parameters via `sqlx` (no string-built SQL from input).
  Overbooking is additionally prevented in the database (PostgreSQL exclusion constraint + row
  locks, SQLite `BEGIN IMMEDIATE` + unique indexes).
- **Idempotency**: `Idempotency-Key` values and successful response bodies are stored for 24 h in
  `idempotency_keys` (the response is needed for replays); do not put secrets in request bodies
  that are not already part of your data. Failed operations release the key.
- **Logs and probes**: `GET /healthz`, `/readyz` and `/metrics` are unauthenticated by design;
  restrict them at the network layer if needed. Set `RUST_LOG` conservatively in production; logs
  contain request id, trace id (when tracing is enabled), method, path (ids in path), status and
  latency, not request bodies or tokens. Client-supplied `x-request-id` values are only echoed when
  they are 1-128 ASCII `A-Za-z0-9._-` characters (otherwise replaced), so they cannot inject log
  lines or headers. Traces capture span metadata only (no SQL text or bodies), OTLP metrics are
  aggregate counters/histograms and OTLP logs carry the same fields as stdout logs; send OTLP
  telemetry to a collector you trust (OTLP/HTTP, TLS per endpoint URL). Do not log metadata or
  `QuoteSnapshot` contents.
- **Pricing and metadata are product data**: `QuoteProvider` runs in your process; its snapshot is
  stored/emitted verbatim, so validate it in your adapter if size or content matters.

## Current limitations

- In-process metrics and the optional rate limiter are per instance (not aggregated across
  replicas); use Prometheus to sum metrics and a reverse proxy for distributed/global rate limits.
- `/metrics` is unauthenticated by design; restrict it at the network layer if exposed.
- `bookingd` is single-process; run multiple replicas against the same PostgreSQL database and let
  the row locks + exclusion constraint coordinate writers.
- The built-in rate limiter is a per-tenant token bucket (requests/second); there is no
  concurrent-request limiter or quota/billing layer.
- OpenTelemetry exports OTLP/HTTP protobuf only (no gRPC transport). Spans cover HTTP requests and
  store round trips; the exporter uses the SDK's default batching/sampling and does not instrument
  individual SQL statements. `bookingd` exports one span per request and per store operation, so
  very chatty workloads produce many spans. OTLP metrics mirror the aggregate `/metrics` counters
  and latency histogram (no per-route/per-tenant labels or domain counters) and are pushed every
  15 s; OTLP logs bridge the same `tracing` events written to stdout (no request bodies, no OTLP
  log-level/metrics SDK tuning flags beyond `RUST_LOG` and `OTEL_SERVICE_NAME`). Metrics and logs
  stay disabled unless their signal-specific endpoint flag/environment variable is set.
