//! Criterion benchmarks for the in-process HTTP path of `booking-http` (`bookingd` router).
//!
//! Each benchmark drives the axum [`Router`] with `tower::ServiceExt::oneshot` against a
//! temporary SQLite database, so the timed section includes authorization, routing, extraction,
//! SQLite access, response serialization and body collection, without a socket or network hop.
//!
//! Setup (database, API key, resource and schedule creation, JSON parsing and a preflight call)
//! runs outside the timed loop. The fixture uses a fixed Tuesday clock in `Europe/Andorra`
//! with a 09:00-12:00 schedule, so availability returns three deterministic hourly slots.
//!
//! Run both benchmarks with `cargo bench -p booking-http --bench http --locked -- --quick`, or a
//! single benchmark with `cargo bench -p booking-http --bench http -- "GET /v1/resources"`.
//!
//! The numbers are smoke measurements for this fixture; they are not CI thresholds.

use std::hint::black_box;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use booking_core::{BookingService, Clock, ServiceConfig, TenantId, Timestamp};
use booking_http::{Backend, build_router};
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

/// Fixed clock: Tuesday 2026-07-14 06:00 UTC = 08:00 `Europe/Andorra` (CEST).
const FIXED_NOW: &str = "2026-07-14T06:00:00Z";
/// 09:00 local on Tuesday in `Europe/Andorra` (UTC+2 in July).
const DAY_FROM: &str = "2026-07-14T07:00:00Z";
/// 12:00 local on Tuesday in `Europe/Andorra`.
const DAY_TO: &str = "2026-07-14T10:00:00Z";

#[derive(Debug, Clone, Copy)]
struct FixedClock(Timestamp);

impl FixedClock {
    fn fixed() -> Self {
        Self(FIXED_NOW.parse().expect("valid fixed clock timestamp"))
    }
}

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        self.0
    }
}

struct Fixture {
    _dir: TempDir,
    runtime: tokio::runtime::Runtime,
    router: Router,
    /// Prebuilt request templates (path, headers and serialized JSON body); cloning one outside
    /// the timer and wrapping its `Vec<u8>` in an axum `Body` produces the per-call request.
    resources_request: Request<Vec<u8>>,
    slots_request: Request<Vec<u8>>,
}

fn json_request(method: Method, path: &str, token: &str, body: Option<Value>) -> Request<Vec<u8>> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::ACCEPT, "application/json");
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            serde_json::to_vec(&value).expect("serialize JSON body")
        }
        None => Vec::new(),
    };
    builder.body(body).expect("build request")
}

/// Clones the prebuilt request and turns its byte body into the axum `Body` the router expects.
fn with_body(request: Request<Vec<u8>>) -> Request<Body> {
    request.map(Body::from)
}

/// Runs one request through the router and consumes the full response body.
async fn execute(router: &Router, request: Request<Body>) -> (StatusCode, Vec<u8>) {
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("router response");
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect response body")
        .to_bytes()
        .to_vec();
    (status, body)
}

async fn seed() -> (TempDir, Router, String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("booking-bench.sqlite");
    let backend = Backend::connect(db_path.to_str().expect("utf8 database path"))
        .await
        .expect("connect SQLite backend");
    let clock = FixedClock::fixed();
    let tenant: TenantId = "00000000-0000-4000-8000-000000000001"
        .parse()
        .expect("tenant id");
    let api_key = backend
        .create_api_key(tenant, Some("http-bench"), clock.now())
        .await
        .expect("create API key");
    let service = BookingService::new(backend, Arc::new(clock), ServiceConfig::default());
    let router = build_router(service);

    // Create the resource and its schedule through the public HTTP surface, like a real client.
    let (status, body) = execute(
        &router,
        with_body(json_request(
            Method::POST,
            "/v1/resources",
            &api_key.key,
            Some(json!({
                "kind": "court",
                "name": "Bench Court",
                "metadata": {"source": "bench"}
            })),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create resource: {status}");
    let created: Value = serde_json::from_slice(&body).expect("resource response JSON");
    let resource_id = created["id"]
        .as_str()
        .expect("resource id in response")
        .to_owned();

    let (status, body) = execute(
        &router,
        with_body(json_request(
            Method::PUT,
            &format!("/v1/resources/{resource_id}/schedule"),
            &api_key.key,
            Some(json!({
                "timezone": "Europe/Andorra",
                "windows": [
                    {"weekday": "tuesday", "start": "09:00:00", "end": "12:00:00"}
                ]
            })),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "set schedule: {status}");
    let _ = serde_json::from_slice::<Value>(&body).expect("schedule response JSON");

    (dir, router, api_key.key, resource_id)
}

fn setup() -> Fixture {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let (dir, router, token, resource_id) = runtime.block_on(seed());

    let resources_request = json_request(Method::GET, "/v1/resources", &token, None);
    let slots_request = json_request(
        Method::POST,
        "/v1/availability/slots",
        &token,
        Some(json!({
            "resource_ids": [resource_id],
            "from": DAY_FROM,
            "to": DAY_TO,
            "duration_ms": 3_600_000,
            "step_ms": 3_600_000
        })),
    );

    // Preflight both request shapes with the same code path the benchmark times, and verify the
    // fixture (resource visible, exactly three hourly slots) before Criterion starts sampling.
    runtime.block_on(async {
        let (status, body) = execute(&router, with_body(resources_request.clone())).await;
        assert_eq!(status, StatusCode::OK, "preflight GET /v1/resources");
        let list: Value = serde_json::from_slice(&body).expect("resource list JSON");
        let items = list["items"].as_array().expect("resource list items");
        assert!(
            items.iter().any(|item| item["id"] == resource_id.as_str()),
            "bench resource missing from /v1/resources"
        );

        let (status, body) = execute(&router, with_body(slots_request.clone())).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "preflight POST /v1/availability/slots"
        );
        let availability: Value = serde_json::from_slice(&body).expect("availability JSON");
        let slots = availability["slots"]
            .as_array()
            .expect("availability slots");
        assert_eq!(slots.len(), 3, "expected three hourly slots in the fixture");
    });

    Fixture {
        _dir: dir,
        runtime,
        router,
        resources_request,
        slots_request,
    }
}

fn resources_bench(c: &mut Criterion) {
    let fixture = setup();
    let mut group = c.benchmark_group("booking_http");
    group.bench_function("GET /v1/resources", |b| {
        b.iter_batched(
            || with_body(fixture.resources_request.clone()),
            |request| {
                let (status, body) = fixture.runtime.block_on(execute(&fixture.router, request));
                assert_eq!(status, StatusCode::OK);
                black_box(body.len());
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

fn availability_slots_bench(c: &mut Criterion) {
    let fixture = setup();
    let mut group = c.benchmark_group("booking_http");
    group.bench_function("POST /v1/availability/slots", |b| {
        b.iter_batched(
            || with_body(fixture.slots_request.clone()),
            |request| {
                let (status, body) = fixture.runtime.block_on(execute(&fixture.router, request));
                assert_eq!(status, StatusCode::OK);
                black_box(body.len());
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

criterion_group!(benches, resources_bench, availability_slots_bench);
criterion_main!(benches);
