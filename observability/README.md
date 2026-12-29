# Local observability stack

A turnkey Prometheus + Grafana + Tempo + Loki stack wired to `bookingd`'s built-in telemetry:
Prometheus metrics (`/metrics`), structured JSON logs and OpenTelemetry OTLP/HTTP traces.

```text
              ┌──────────────┐  scrape /metrics   ┌────────────┐   ┌───────────┐
              │   bookingd   │ ◄───────────────── │ Prometheus │──►│  Grafana  │
              │  (JSON logs, │                    └────────────┘   │ dashboard,│
              │  OTLP traces)│  OTLP/HTTP :4318   ┌──────────────┐ │ Explore,  │
              └──────┬───────┘ ─────────────────► │ otel-collector│─► Tempo    │
                     │ stdout (docker logs)       └──────────────┘ └─────┬─────┘
                     ▼                                                    │
              ┌──────────────┐  docker logs       ┌──────┐   ┌───────┐    │
              │   Docker     │ ─────────────────► │ Alloy│──►│ Loki  │────┘
              └──────────────┘                    └──────┘   └───────┘
```

## Quick start

From the repository root (the overlay uses paths relative to the root compose project):

```sh
docker compose -f docker-compose.yml -f observability/docker-compose.observability.yml up -d --build
```

Create an API key and generate some traffic:

```sh
docker compose -f docker-compose.yml -f observability/docker-compose.observability.yml run --rm bookingd \
  api-key create --tenant 00000000-0000-4000-8000-000000000001 --label observability
# copy the printed token, then e.g.:
node scripts/load-test.mjs --url http://127.0.0.1:8080 --api-key bk_live_...
```

(Or use the `demo/` app against `http://127.0.0.1:8080`.) Open:

| Service | URL | Notes |
|---|---|---|
| Grafana | <http://127.0.0.1:3000> | `admin` / `admin`; dashboard **bookingd overview** in folder `booking-kit` |
| Prometheus | <http://127.0.0.1:9090> | `/targets`, `/alerts`, `/rules` |
| Tempo | <http://127.0.0.1:3200> | trace backend; use Grafana **Explore → Tempo** (search, service graph) |
| Loki | <http://127.0.0.1:3100> | log backend; use Grafana **Explore → Loki** or the dashboard logs panel |
| Alloy | <http://127.0.0.1:12345> | Docker log collector pipeline UI |
| `bookingd` | <http://127.0.0.1:8080> | API, `/healthz`, `/readyz`, `/metrics` |

Stop with `docker compose -f docker-compose.yml -f observability/docker-compose.observability.yml down`
(add `-v` to delete the volumes).

## What is wired

- **Metrics** (`prometheus.yml`): Prometheus scrapes `bookingd:8080/metrics` every 5s. The
  dashboard shows request rate, 4xx/5xx rates, p50/p95/p99 latency from
  `bookingd_http_request_duration_seconds`, and a logs panel; `alerts.yml` loads rules for
  `BookingdDown`, `BookingdHighErrorRate` (>5% 5xx for 2m), `BookingdHighLatencyP95` (>1s for 5m)
  and `BookingdElevated4xx`.
- **Traces** (`otel-collector.yml`, `tempo.yml`): `bookingd` exports OTLP/HTTP protobuf to
  `otel-collector:4318` (batched, with memory limiter), which forwards to Tempo over OTLP gRPC.
  Each HTTP request is an `http_request` server span with `store.query` child spans (`db.system`,
  `db.operation.name`); search traces by `service.name = bookingd` or a `request_id`/`trace_id`
  from the logs.
- **Logs** (`alloy.alloy`, `loki.yml`): Grafana Alloy tails Docker container logs through
  `/var/run/docker.sock` and pushes them to Loki with `job="docker"` and `container`/`stream`
  labels. `bookingd` runs with `LOG_FORMAT=json` in this overlay, so the JSON lines (including
  `request_id` and `trace_id`) are queryable with LogQL, e.g.
  `{job="docker", container=~".*bookingd.*"} | json`.
- **Grafana provisioning**: datasources (Prometheus default, Tempo with trace→metrics links and
  service graph, Loki) and the `bookingd overview` dashboard are provisioned from files; no manual
  clicking required.

## Files

| File | Purpose |
|---|---|
| `docker-compose.observability.yml` | Compose overlay adding Prometheus, OTel Collector, Tempo, Loki, Alloy, Grafana and JSON logs/OTLP env for `bookingd` |
| `prometheus.yml`, `alerts.yml` | Scrape config and alert rules |
| `otel-collector.yml` | OTLP/HTTP receiver + batch + memory limiter → Tempo gRPC exporter |
| `tempo.yml` | Single-binary Tempo (local storage, 24h block retention) |
| `loki.yml` | Single-binary Loki (filesystem storage, TSDB schema v13) |
| `alloy.alloy` | Docker log discovery → Loki push pipeline |
| `grafana/provisioning/` | Datasources and dashboard provider |
| `grafana/dashboards/bookingd.json` | Provisioned **bookingd overview** dashboard |

## Production notes

- This is a **local/demo stack**: observability images use floating `latest` tags, Grafana uses
  the default `admin`/`admin` credentials, ports bind to `127.0.0.1`, and there is no TLS/auth in
  front of Prometheus/Loki/Tempo/Alloy. Pin image digests, change credentials, enable auth/TLS and
  use object storage/retention policies for production.
- Alloy mounts `/var/run/docker.sock`, which is effectively root on the Docker host; scope it to
  dedicated log-collector hosts or use your platform's log shipper instead.
- The overlay assumes Docker on Linux or Docker Desktop with the Linux engine (Alloy reads the
  Docker socket inside the engine). If you already ship logs with another agent, drop `alloy` and
  still use the Loki datasource.
- `bookingd` exports **traces** over OTLP/HTTP only; metrics stay on Prometheus `/metrics` and logs
  on stdout (JSON). The collector debug exporter is configured but not attached to a pipeline to
  keep logs quiet.
- If you do not want to build `bookingd` locally, point the root `docker-compose.yml` `bookingd`
  service at `ghcr.io/manustik/bookingd:1.3.0` instead of `build:` (see `docs/06-operations.md`).

## Validating configs locally

```sh
# From the repository root (needs Docker):
docker compose -f docker-compose.yml -f observability/docker-compose.observability.yml config --quiet
docker run --rm --entrypoint promtool \
  -v "$PWD/observability/prometheus.yml:/etc/prometheus/prometheus.yml:ro" \
  -v "$PWD/observability/alerts.yml:/etc/prometheus/alerts.yml:ro" \
  prom/prometheus:latest check config /etc/prometheus/prometheus.yml
node -e "JSON.parse(require('fs').readFileSync('observability/grafana/dashboards/bookingd.json','utf8')); console.log('dashboard JSON ok')"
```

The `docker` CI job runs the compose and Prometheus config checks on every PR.
