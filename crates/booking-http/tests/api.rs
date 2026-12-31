use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use booking_core::{
    BookingService, Clock, Error as CoreError, QuoteProvider, QuoteRequest, QuoteSnapshot,
    ServiceConfig, TenantId, Timestamp,
};
use booking_http::{Backend, RateLimiter, build_router, build_router_with_rate_limit};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

#[derive(Clone)]
struct TestClock {
    now: Arc<Mutex<Timestamp>>,
}

impl TestClock {
    fn new(now: &str) -> Self {
        Self {
            now: Arc::new(Mutex::new(now.parse().expect("timestamp"))),
        }
    }

    fn advance(&self, millis: i64) {
        let mut guard = self.now.lock().expect("clock lock");
        *guard = Timestamp::from_millisecond(guard.as_millisecond() + millis).expect("timestamp");
    }
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().expect("clock lock")
    }
}

struct TestApp {
    _dir: TempDir,
    router: Router,
    clock: TestClock,
    tenant_b: TenantId,
    token_a: String,
    token_b: String,
    backend: Backend,
}

const NOW: &str = "2026-07-14T06:00:00Z"; // Tuesday 08:00 Europe/Andorra (CEST)

async fn test_app() -> TestApp {
    test_app_inner(None).await
}

struct FixedQuoteProvider;

#[async_trait]
impl QuoteProvider for FixedQuoteProvider {
    async fn quote(&self, request: QuoteRequest) -> Result<QuoteSnapshot, CoreError> {
        if request.metadata.get("reject").and_then(Value::as_bool) == Some(true) {
            return Err(CoreError::QuoteRejected("no price for this request".into()));
        }
        let base = i64::try_from(request.allocations.len()).unwrap_or(0) * 1500;
        let amount = base + if request.booking_id.is_some() { 100 } else { 0 };
        Ok(QuoteSnapshot::new(json!({
            "currency": "EUR",
            "amount_cents": amount,
            "reschedule": request.booking_id.is_some()
        })))
    }
}

async fn test_app_inner(provider: Option<Arc<dyn QuoteProvider>>) -> TestApp {
    test_app_full(provider, None).await
}

async fn test_app_full(
    provider: Option<Arc<dyn QuoteProvider>>,
    rate_limit: Option<(u32, u32)>,
) -> TestApp {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("booking.sqlite");
    let backend = Backend::connect(db_path.to_str().expect("utf8 path"))
        .await
        .expect("backend");
    let clock = TestClock::new(NOW);
    let tenant_a: TenantId = "00000000-0000-0000-0000-00000000000a"
        .parse()
        .expect("tenant a");
    let tenant_b: TenantId = "00000000-0000-0000-0000-00000000000b"
        .parse()
        .expect("tenant b");
    let key_a = backend
        .create_api_key(tenant_a, Some("test-a"), clock.now())
        .await
        .expect("key a");
    let key_b = backend
        .create_api_key(tenant_b, Some("test-b"), clock.now())
        .await
        .expect("key b");
    let mut service = BookingService::new(
        backend.clone(),
        Arc::new(clock.clone()),
        ServiceConfig::default(),
    );
    if let Some(provider) = provider {
        service = service.with_quote_provider(provider);
    }
    let router = match rate_limit {
        Some((rps, burst)) => build_router_with_rate_limit(
            service,
            Some(RateLimiter::new(rps, burst).expect("valid rate limit")),
        ),
        None => build_router(service),
    };
    TestApp {
        _dir: dir,
        router,
        clock,
        tenant_b,
        token_a: key_a.key,
        token_b: key_b.key,
        backend,
    }
}

fn metric_value(text: &str, prefix: &str) -> u64 {
    text.lines()
        .find_map(|line| {
            line.strip_prefix(prefix)
                .and_then(|rest| rest.trim().parse::<u64>().ok())
        })
        .unwrap_or_else(|| panic!("metric {prefix:?} not found in:\n{text}"))
}

#[derive(Debug)]
struct TestResponse {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

impl TestResponse {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("<missing code>")
    }

    fn replayed(&self) -> bool {
        self.headers
            .get("idempotency-replayed")
            .and_then(|value| value.to_str().ok())
            == Some("true")
    }
}

fn request(
    method: Method,
    path: &str,
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder
        .body(match body {
            Some(bytes) => Body::from(bytes.to_vec()),
            None => Body::empty(),
        })
        .expect("build request")
}

fn json_request(
    method: Method,
    path: &str,
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Value,
) -> Request<Body> {
    let bytes = serde_json::to_vec(&body).expect("serialize body");
    request(method, path, token, headers, Some(&bytes))
}

async fn send(app: &TestApp, request: Request<Body>) -> TestResponse {
    let response = app.router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    TestResponse {
        status,
        headers,
        body,
    }
}

fn salon_schedule() -> Value {
    json!({
        "timezone": "Europe/Andorra",
        "windows": [
            {"weekday": "monday", "start": "09:00:00", "end": "17:00:00"},
            {"weekday": "tuesday", "start": "09:00:00", "end": "17:00:00"},
            {"weekday": "wednesday", "start": "09:00:00", "end": "17:00:00"},
            {"weekday": "thursday", "start": "09:00:00", "end": "17:00:00"},
            {"weekday": "friday", "start": "09:00:00", "end": "17:00:00"}
        ]
    })
}

async fn create_salon(app: &TestApp, token: &str) -> String {
    let response = send(
        app,
        json_request(
            Method::POST,
            "/v1/resources",
            Some(token),
            &[],
            json!({"kind": "staff", "name": "Ana", "metadata": {"chair": 1}}),
        ),
    )
    .await;
    assert_eq!(response.status, StatusCode::CREATED, "{:?}", response.body);
    let id = response.body["id"]
        .as_str()
        .expect("resource id")
        .to_string();
    let response = send(
        app,
        json_request(
            Method::PUT,
            &format!("/v1/resources/{id}/schedule"),
            Some(token),
            &[],
            salon_schedule(),
        ),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{:?}", response.body);
    id
}

fn allocation(resource_id: &str, start: &str, end: &str) -> Value {
    json!({
        "resource_id": resource_id,
        "during": {"start": start, "end": end},
        "units": 1
    })
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn health_endpoints_need_no_auth() {
    let app = test_app().await;
    let response = send(&app, request(Method::GET, "/healthz", None, &[], None)).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.body, json!({"status": "ok"}));

    let response = send(&app, request(Method::GET, "/readyz", None, &[], None)).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.body, json!({"status": "ready"}));
}

#[tokio::test]
async fn serves_over_real_tcp() {
    let app = test_app().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app.router).await;
    });

    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .expect("write request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains("\"status\":\"ok\""), "{response}");
    server.abort();
}

#[tokio::test]
async fn auth_required_and_tenant_scoped_keys() {
    let app = test_app().await;
    let body = json!({"kind": "staff", "name": "Ana"});

    let response = send(
        &app,
        json_request(Method::POST, "/v1/resources", None, &[], body.clone()),
    )
    .await;
    assert_eq!(response.status, StatusCode::UNAUTHORIZED);
    assert_eq!(response.code(), "unauthorized");
    assert_eq!(response.body["status"], 401);
    assert_eq!(
        response.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/problem+json"
    );
    assert!(
        response.body["type"]
            .as_str()
            .unwrap()
            .ends_with("/unauthorized")
    );

    let response = send(
        &app,
        json_request(
            Method::POST,
            "/v1/resources",
            Some("bk_not-a-real-key"),
            &[],
            body.clone(),
        ),
    )
    .await;
    assert_eq!(response.status, StatusCode::UNAUTHORIZED);
    assert_eq!(response.code(), "unauthorized");

    let response = send(
        &app,
        json_request(Method::POST, "/v1/resources", Some(&app.token_a), &[], body),
    )
    .await;
    assert_eq!(response.status, StatusCode::CREATED);
    let resource_id = response.body["id"].as_str().unwrap().to_string();

    // Tenant B cannot see tenant A's resource.
    let response = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/resources/{resource_id}"),
            Some(&app.token_b),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(response.status, StatusCode::NOT_FOUND);
    assert_eq!(response.code(), "not_found");

    let response = send(
        &app,
        request(Method::GET, "/v1/resources", Some(&app.token_b), &[], None),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.body["items"], json!([]));
}

#[tokio::test]
async fn full_hold_confirm_booking_flow_and_idempotency() {
    let app = test_app().await;
    let token = app.token_a.clone();
    let resource_id = create_salon(&app, &token).await;

    // Slot search: 09:00-12:00 local (07:00-10:00Z), hourly appointments.
    let response = send(
        &app,
        json_request(
            Method::POST,
            "/v1/availability/slots",
            Some(&token),
            &[],
            json!({
                "resource_ids": [resource_id],
                "from": "2026-07-14T07:00:00Z",
                "to": "2026-07-14T10:00:00Z",
                "duration_ms": 3_600_000,
                "step_ms": 3_600_000
            }),
        ),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{:?}", response.body);
    let starts: Vec<&str> = response.body["slots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|slot| slot["start"].as_str().unwrap())
        .collect();
    assert_eq!(
        starts,
        vec![
            "2026-07-14T07:00:00Z",
            "2026-07-14T08:00:00Z",
            "2026-07-14T09:00:00Z"
        ]
    );

    // Create hold with idempotency key.
    let hold_body = json!({
        "allocations": [allocation(&resource_id, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z")],
        "ttl_ms": 900_000,
        "metadata": {"customer": "c1"}
    });
    let idempotency = [("Idempotency-Key", "hold-attempt-1")];
    let first = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &idempotency,
            hold_body.clone(),
        ),
    )
    .await;
    assert_eq!(first.status, StatusCode::CREATED, "{:?}", first.body);
    assert!(!first.replayed());
    assert_eq!(first.body["status"], "active");
    assert_eq!(first.body["expires_at"], "2026-07-14T06:15:00Z");
    let hold_id = first.body["id"].as_str().unwrap().to_string();

    // Same key + same body: replay, same status and body.
    let replay = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &idempotency,
            hold_body.clone(),
        ),
    )
    .await;
    assert_eq!(replay.status, StatusCode::CREATED);
    assert!(replay.replayed());
    assert_eq!(replay.body, first.body);

    // Same key + different body: conflict.
    let mut changed = hold_body.clone();
    changed["ttl_ms"] = json!(600_000);
    let conflict = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &idempotency,
            changed,
        ),
    )
    .await;
    assert_eq!(conflict.status, StatusCode::CONFLICT);
    assert_eq!(conflict.code(), "idempotency_conflict");

    // Different key, same slot: insufficient capacity; failed attempt must release its key.
    let second_key = [("Idempotency-Key", "hold-attempt-2")];
    let blocked = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &second_key,
            hold_body.clone(),
        ),
    )
    .await;
    assert_eq!(blocked.status, StatusCode::CONFLICT);
    assert_eq!(blocked.code(), "insufficient_capacity");

    // Confirm hold with idempotency and metadata; replay works for confirm too.
    let confirm_body = json!({"metadata": {"payment": "pi_1"}});
    let confirm_key = [("Idempotency-Key", "confirm-attempt-1")];
    let confirm_url = format!("/v1/holds/{hold_id}/confirm");
    let confirmed = send(
        &app,
        json_request(
            Method::POST,
            &confirm_url,
            Some(&token),
            &confirm_key,
            confirm_body.clone(),
        ),
    )
    .await;
    assert_eq!(
        confirmed.status,
        StatusCode::CREATED,
        "{:?}",
        confirmed.body
    );
    assert_eq!(confirmed.body["status"], "confirmed");
    assert_eq!(confirmed.body["metadata"], json!({"payment": "pi_1"}));
    assert_eq!(confirmed.body["allocations"][0]["units"], 1);
    let booking_id = confirmed.body["id"].as_str().unwrap().to_string();

    let confirm_replay = send(
        &app,
        json_request(
            Method::POST,
            &confirm_url,
            Some(&token),
            &confirm_key,
            confirm_body,
        ),
    )
    .await;
    assert_eq!(confirm_replay.status, StatusCode::CREATED);
    assert!(confirm_replay.replayed());
    assert_eq!(confirm_replay.body, confirmed.body);

    // Hold is now confirmed: without idempotency key it cannot be confirmed/released again.
    let response = send(
        &app,
        json_request(Method::POST, &confirm_url, Some(&token), &[], json!({})),
    )
    .await;
    assert_eq!(response.status, StatusCode::CONFLICT);
    assert_eq!(response.code(), "hold_not_active");
    let response = send(
        &app,
        request(
            Method::DELETE,
            &format!("/v1/holds/{hold_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(response.status, StatusCode::CONFLICT);
    assert_eq!(response.code(), "hold_not_active");

    let response = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/holds/{hold_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.body["status"], "confirmed");
    assert_eq!(response.body["confirmed_booking_id"], json!(booking_id));

    // Confirmed booking keeps blocking the slot.
    let blocked_again = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[],
            hold_body.clone(),
        ),
    )
    .await;
    assert_eq!(blocked_again.status, StatusCode::CONFLICT);
    assert_eq!(blocked_again.code(), "insufficient_capacity");

    // Cancel with idempotency key (empty body allowed).
    let cancel_url = format!("/v1/bookings/{booking_id}/cancel");
    let cancel_key = [("Idempotency-Key", "cancel-attempt-1")];
    let cancelled = send(
        &app,
        request(Method::POST, &cancel_url, Some(&token), &cancel_key, None),
    )
    .await;
    assert_eq!(cancelled.status, StatusCode::OK, "{:?}", cancelled.body);
    assert_eq!(cancelled.body["status"], "cancelled");
    assert_eq!(cancelled.body["cancelled_at"], "2026-07-14T06:00:00Z");
    assert!(cancelled.body["cancel_reason"].is_null());

    let cancel_replay = send(
        &app,
        request(Method::POST, &cancel_url, Some(&token), &cancel_key, None),
    )
    .await;
    assert_eq!(cancel_replay.status, StatusCode::OK);
    assert!(cancel_replay.replayed());
    assert_eq!(cancel_replay.body, cancelled.body);

    // Cancelling again with a new key is idempotent.
    let cancelled_again = send(
        &app,
        json_request(
            Method::POST,
            &cancel_url,
            Some(&token),
            &[("Idempotency-Key", "cancel-attempt-2")],
            json!({"reason": "late"}),
        ),
    )
    .await;
    assert_eq!(cancelled_again.status, StatusCode::OK);
    assert_eq!(cancelled_again.body["status"], "cancelled");
    assert_eq!(cancelled_again.body["cancelled_at"], "2026-07-14T06:00:00Z");

    // Capacity is free again: the key from the failed attempt can now be used successfully.
    let retried = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &second_key,
            hold_body,
        ),
    )
    .await;
    assert_eq!(retried.status, StatusCode::CREATED, "{:?}", retried.body);
    assert!(!retried.replayed());
    let new_hold_id = retried.body["id"].as_str().unwrap().to_string();

    // Release the hold (idempotent).
    let released = send(
        &app,
        request(
            Method::DELETE,
            &format!("/v1/holds/{new_hold_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(released.status, StatusCode::OK);
    assert_eq!(released.body["status"], "released");
    let released_again = send(
        &app,
        request(
            Method::DELETE,
            &format!("/v1/holds/{new_hold_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(released_again.status, StatusCode::OK);
    assert_eq!(released_again.body["status"], "released");

    // Events feed: the failed attempt produced no event; every committed mutation did.
    let events = send(
        &app,
        request(Method::GET, "/v1/events", Some(&token), &[], None),
    )
    .await;
    assert_eq!(events.status, StatusCode::OK, "{:?}", events.body);
    let kinds: Vec<&str> = events.body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "hold.created",
            "hold.confirmed",
            "booking.created",
            "booking.cancelled",
            "hold.created",
            "hold.released"
        ]
    );
    let next_after = events.body["next_after"].as_i64().unwrap();
    assert_eq!(events.body["events"][2]["payload"]["source"], "hold");

    let tail = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/events?after={next_after}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(tail.status, StatusCode::OK);
    assert_eq!(tail.body["events"], json!([]));
    assert!(tail.body["next_after"].is_null());
}

#[tokio::test]
async fn booking_lifecycle_filters_and_pagination() {
    let app = test_app().await;
    let token = app.token_a.clone();
    let resource_id = create_salon(&app, &token).await;

    let slots = [
        ("07:00:00Z", "08:00:00Z"),
        ("08:00:00Z", "09:00:00Z"),
        ("09:00:00Z", "10:00:00Z"),
    ];
    let mut booking_ids = Vec::new();
    for (start, end) in slots {
        let response = send(
            &app,
            json_request(
                Method::POST,
                "/v1/bookings",
                Some(&token),
                &[],
                json!({
                    "allocations": [allocation(&resource_id, &format!("2026-07-14T{start}"), &format!("2026-07-14T{end}"))],
                    "metadata": {"source": "test"}
                }),
            ),
        )
        .await;
        assert_eq!(response.status, StatusCode::CREATED, "{:?}", response.body);
        booking_ids.push(response.body["id"].as_str().unwrap().to_string());
    }

    // Complete, no-show and cancel one booking each.
    let completed = send(
        &app,
        request(
            Method::POST,
            &format!("/v1/bookings/{}/complete", booking_ids[0]),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(completed.status, StatusCode::OK);
    assert_eq!(completed.body["status"], "completed");
    assert_eq!(completed.body["completed_at"], NOW);

    let no_show = send(
        &app,
        request(
            Method::POST,
            &format!("/v1/bookings/{}/no-show", booking_ids[1]),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(no_show.status, StatusCode::OK);
    assert_eq!(no_show.body["status"], "no_show");

    let cancelled = send(
        &app,
        json_request(
            Method::POST,
            &format!("/v1/bookings/{}/cancel", booking_ids[2]),
            Some(&token),
            &[],
            json!({"reason": "customer request"}),
        ),
    )
    .await;
    assert_eq!(cancelled.status, StatusCode::OK);
    assert_eq!(cancelled.body["cancel_reason"], "customer request");

    // Invalid transitions.
    for path in ["complete", "no-show"] {
        let response = send(
            &app,
            request(
                Method::POST,
                &format!("/v1/bookings/{}/{path}", booking_ids[2]),
                Some(&token),
                &[],
                None,
            ),
        )
        .await;
        assert_eq!(response.status, StatusCode::CONFLICT);
        assert_eq!(response.code(), "invalid_transition");
    }
    let response = send(
        &app,
        json_request(
            Method::POST,
            &format!("/v1/bookings/{}/cancel", booking_ids[0]),
            Some(&token),
            &[],
            json!({}),
        ),
    )
    .await;
    assert_eq!(response.status, StatusCode::CONFLICT);
    assert_eq!(response.code(), "invalid_transition");

    // List all.
    let all = send(
        &app,
        request(Method::GET, "/v1/bookings", Some(&token), &[], None),
    )
    .await;
    assert_eq!(all.status, StatusCode::OK);
    assert_eq!(all.body["items"].as_array().unwrap().len(), 3);
    assert!(all.body["next_cursor"].is_null());

    // Status filter (comma separated).
    let filtered = send(
        &app,
        request(
            Method::GET,
            "/v1/bookings?status=cancelled,no_show",
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(filtered.status, StatusCode::OK);
    let mut statuses: Vec<&str> = filtered.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["status"].as_str().unwrap())
        .collect();
    statuses.sort();
    assert_eq!(statuses, vec!["cancelled", "no_show"]);

    // Resource filter.
    let by_resource = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/bookings?resource_id={resource_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(by_resource.body["items"].as_array().unwrap().len(), 3);

    // Overlap filter: [08:00Z, 09:00Z) only overlaps the second booking.
    let overlapping = send(
        &app,
        request(
            Method::GET,
            "/v1/bookings?from=2026-07-14T08:00:00Z&to=2026-07-14T09:00:00Z",
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(overlapping.status, StatusCode::OK);
    assert_eq!(overlapping.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(overlapping.body["items"][0]["id"], json!(booking_ids[1]));

    // Cursor pagination, 2 per page.
    let page1 = send(
        &app,
        request(Method::GET, "/v1/bookings?limit=2", Some(&token), &[], None),
    )
    .await;
    assert_eq!(page1.status, StatusCode::OK);
    assert_eq!(page1.body["items"].as_array().unwrap().len(), 2);
    let cursor = page1.body["next_cursor"].as_str().unwrap().to_string();
    let page2 = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/bookings?limit=2&cursor={cursor}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(page2.status, StatusCode::OK);
    assert_eq!(page2.body["items"].as_array().unwrap().len(), 1);
    assert!(page2.body["next_cursor"].is_null());
    let mut seen: Vec<String> = page1.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(page2.body["items"].as_array().unwrap().iter())
        .map(|item| item["id"].as_str().unwrap().to_string())
        .collect();
    seen.sort();
    let mut expected = booking_ids.clone();
    expected.sort();
    assert_eq!(seen, expected);

    // Invalid query parameters and errors.
    for path in [
        "/v1/bookings?status=bogus",
        "/v1/bookings?from=2026-07-14T08:00:00Z",
        "/v1/bookings?limit=0",
        "/v1/bookings?limit=500",
    ] {
        let response = send(&app, request(Method::GET, path, Some(&token), &[], None)).await;
        assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY, "{path}");
        assert_eq!(response.code(), "validation_error", "{path}");
    }

    let missing = send(
        &app,
        request(
            Method::GET,
            "/v1/bookings/0198c3c4-0000-7000-8000-000000000000",
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let bad_id = send(
        &app,
        request(
            Method::GET,
            "/v1/bookings/not-a-uuid",
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(bad_id.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_id.code(), "validation_error");
}

#[tokio::test]
async fn hold_expiry_and_release_api() {
    let app = test_app().await;
    let token = app.token_a.clone();
    let resource_id = create_salon(&app, &token).await;
    let hold_body = json!({
        "allocations": [allocation(&resource_id, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z")],
        "ttl_ms": 60_000
    });

    // TTL validation.
    for ttl in [0, 3_600_001] {
        let mut bad = hold_body.clone();
        bad["ttl_ms"] = json!(ttl);
        let response = send(
            &app,
            json_request(Method::POST, "/v1/holds", Some(&token), &[], bad),
        )
        .await;
        assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(response.code(), "validation_error");
    }

    // Invalid Idempotency-Key (contains a space) is rejected before touching storage.
    let bad_key = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[("Idempotency-Key", "bad key")],
            hold_body.clone(),
        ),
    )
    .await;
    assert_eq!(bad_key.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_key.code(), "validation_error");

    let created = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[],
            hold_body.clone(),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED);
    assert_eq!(created.body["expires_at"], "2026-07-14T06:01:00Z");
    let hold_id = created.body["id"].as_str().unwrap().to_string();

    // Advance exactly to expires_at: the hold is logically expired.
    app.clock.advance(60_000);
    let fetched = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/holds/{hold_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(fetched.status, StatusCode::OK);
    assert_eq!(fetched.body["status"], "expired");
    assert_eq!(fetched.body["ended_at"], "2026-07-14T06:01:00Z");

    let confirm = send(
        &app,
        json_request(
            Method::POST,
            &format!("/v1/holds/{hold_id}/confirm"),
            Some(&token),
            &[],
            json!({}),
        ),
    )
    .await;
    assert_eq!(confirm.status, StatusCode::CONFLICT);
    assert_eq!(confirm.code(), "hold_expired");

    // Capacity is free again after expiry; releasing an expired hold is idempotent.
    let next = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[],
            hold_body.clone(),
        ),
    )
    .await;
    assert_eq!(next.status, StatusCode::CREATED);
    let next_id = next.body["id"].as_str().unwrap().to_string();

    let release_expired = send(
        &app,
        request(
            Method::DELETE,
            &format!("/v1/holds/{hold_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(release_expired.status, StatusCode::OK);
    assert_eq!(release_expired.body["status"], "expired");

    let released = send(
        &app,
        request(
            Method::DELETE,
            &format!("/v1/holds/{next_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(released.status, StatusCode::OK);
    assert_eq!(released.body["status"], "released");

    let hold_after_release = send(
        &app,
        json_request(Method::POST, "/v1/holds", Some(&token), &[], hold_body),
    )
    .await;
    assert_eq!(hold_after_release.status, StatusCode::CREATED);

    let unknown = send(
        &app,
        request(
            Method::GET,
            "/v1/holds/0198c3c4-0000-7000-8000-000000000000",
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn availability_and_validation_errors() {
    let app = test_app().await;
    let token = app.token_a.clone();
    let resource_id = create_salon(&app, &token).await;

    // Malformed JSON -> 400 problem+json.
    let malformed = send(
        &app,
        request(
            Method::POST,
            "/v1/resources",
            Some(&token),
            &[],
            Some(b"{not json"),
        ),
    )
    .await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
    assert_eq!(malformed.code(), "validation_error");

    // Semantic validation -> 422 with field list.
    let invalid = send(
        &app,
        json_request(
            Method::POST,
            "/v1/resources",
            Some(&token),
            &[],
            json!({"kind": "Bad Kind", "name": "x"}),
        ),
    )
    .await;
    assert_eq!(invalid.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(invalid.code(), "validation_error");
    assert_eq!(invalid.body["errors"][0]["field"], "kind");

    let invalid_metadata = send(
        &app,
        json_request(
            Method::POST,
            "/v1/resources",
            Some(&token),
            &[],
            json!({"kind": "staff", "name": "x", "metadata": [1, 2]}),
        ),
    )
    .await;
    assert_eq!(invalid_metadata.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(invalid_metadata.code(), "validation_error");

    // Patch resource: deactivate -> availability reports resource_inactive.
    let patched = send(
        &app,
        json_request(
            Method::PATCH,
            &format!("/v1/resources/{resource_id}"),
            Some(&token),
            &[],
            json!({"active": false, "name": "Ana Ruiz"}),
        ),
    )
    .await;
    assert_eq!(patched.status, StatusCode::OK);
    assert_eq!(patched.body["active"], false);
    assert_eq!(patched.body["name"], "Ana Ruiz");

    let inactive_check = send(
        &app,
        json_request(
            Method::POST,
            "/v1/availability/check",
            Some(&token),
            &[],
            json!({"items": [{
                "resource_id": resource_id,
                "during": {"start": "2026-07-14T07:00:00Z", "end": "2026-07-14T08:00:00Z"},
                "units": 1
            }]}),
        ),
    )
    .await;
    assert_eq!(inactive_check.status, StatusCode::OK);
    assert_eq!(inactive_check.body["results"][0]["available"], false);
    assert_eq!(
        inactive_check.body["results"][0]["reason"],
        "resource_inactive"
    );

    // Reactivate and test schedule containment via check + direct booking.
    let reactivated = send(
        &app,
        json_request(
            Method::PATCH,
            &format!("/v1/resources/{resource_id}"),
            Some(&token),
            &[],
            json!({"active": true, "policy": {"capacity": 1, "buffer_after_ms": 900_000}}),
        ),
    )
    .await;
    assert_eq!(reactivated.status, StatusCode::OK, "{:?}", reactivated.body);
    assert_eq!(reactivated.body["active"], true);
    assert_eq!(reactivated.body["policy"]["capacity"], 1);
    assert_eq!(reactivated.body["policy"]["buffer_after_ms"], 900_000);
    let check = send(
        &app,
        json_request(
            Method::POST,
            "/v1/availability/check",
            Some(&token),
            &[],
            json!({"items": [
                {
                    "resource_id": resource_id,
                    "during": {"start": "2026-07-14T07:00:00Z", "end": "2026-07-14T08:00:00Z"},
                    "units": 1
                },
                {
                    "resource_id": resource_id,
                    "during": {"start": "2026-07-14T16:00:00Z", "end": "2026-07-14T17:00:00Z"},
                    "units": 1
                }
            ]}),
        ),
    )
    .await;
    assert_eq!(check.status, StatusCode::OK);
    assert_eq!(check.body["results"][0]["available"], true);
    assert_eq!(check.body["results"][1]["reason"], "outside_schedule");

    // Outside schedule booking is rejected unless allow_outside_schedule is true.
    let outside = send(
        &app,
        json_request(
            Method::POST,
            "/v1/bookings",
            Some(&token),
            &[],
            json!({"allocations": [allocation(&resource_id, "2026-07-14T16:00:00Z", "2026-07-14T17:00:00Z")]}),
        ),
    )
    .await;
    assert_eq!(outside.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(outside.code(), "outside_schedule");

    let override_booking = send(
        &app,
        json_request(
            Method::POST,
            "/v1/bookings",
            Some(&token),
            &[],
            json!({
                "allocations": [allocation(&resource_id, "2026-07-14T16:00:00Z", "2026-07-14T17:00:00Z")],
                "allow_outside_schedule": true
            }),
        ),
    )
    .await;
    assert_eq!(
        override_booking.status,
        StatusCode::CREATED,
        "{:?}",
        override_booking.body
    );

    // Validation errors from the query layer.
    let bad_units = send(
        &app,
        json_request(
            Method::POST,
            "/v1/availability/slots",
            Some(&token),
            &[],
            json!({
                "resource_ids": [resource_id],
                "from": "2026-07-14T07:00:00Z",
                "to": "2026-07-14T10:00:00Z",
                "duration_ms": 3_600_000,
                "step_ms": 3_600_000,
                "units": 0
            }),
        ),
    )
    .await;
    assert_eq!(bad_units.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_units.body["errors"][0]["field"], "units");

    let bad_duration = send(
        &app,
        json_request(
            Method::POST,
            "/v1/availability/slots",
            Some(&token),
            &[],
            json!({
                "resource_ids": [resource_id],
                "from": "2026-07-14T07:00:00Z",
                "to": "2026-07-14T10:00:00Z",
                "duration_ms": 0,
                "step_ms": 3_600_000
            }),
        ),
    )
    .await;
    assert_eq!(bad_duration.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_duration.code(), "validation_error");

    let unknown_resource_slot = send(
        &app,
        json_request(
            Method::POST,
            "/v1/availability/slots",
            Some(&token),
            &[],
            json!({
                "resource_ids": ["0198c3c4-0000-7000-8000-000000000000"],
                "from": "2026-07-14T07:00:00Z",
                "to": "2026-07-14T10:00:00Z",
                "duration_ms": 3_600_000,
                "step_ms": 3_600_000
            }),
        ),
    )
    .await;
    assert_eq!(unknown_resource_slot.status, StatusCode::NOT_FOUND);

    // Unknown schedule -> 404; invalid schedule timezone -> 422.
    let unknown_schedule = send(
        &app,
        request(
            Method::GET,
            "/v1/resources/0198c3c4-0000-7000-8000-000000000000/schedule",
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(unknown_schedule.status, StatusCode::NOT_FOUND);

    let bad_schedule = send(
        &app,
        json_request(
            Method::PUT,
            &format!("/v1/resources/{resource_id}/schedule"),
            Some(&token),
            &[],
            json!({"timezone": "Mars/Olympus", "windows": []}),
        ),
    )
    .await;
    assert_eq!(bad_schedule.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_schedule.body["errors"][0]["field"], "timezone");

    // Invalid JSON types (e.g. units = 0) are rejected as invalid request body.
    let zero_units = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[],
            json!({"allocations": [{
                "resource_id": resource_id,
                "during": {"start": "2026-07-14T07:00:00Z", "end": "2026-07-14T08:00:00Z"},
                "units": 0
            }]}),
        ),
    )
    .await;
    assert_eq!(zero_units.status, StatusCode::BAD_REQUEST);
    assert_eq!(zero_units.code(), "validation_error");
}

#[tokio::test]
async fn multi_tenant_isolation_api() {
    let app = test_app().await;
    let token_a = app.token_a.clone();
    let token_b = app.token_b.clone();
    let resource_id = create_salon(&app, &token_a).await;

    let booking = send(
        &app,
        json_request(
            Method::POST,
            "/v1/bookings",
            Some(&token_a),
            &[],
            json!({"allocations": [allocation(&resource_id, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z")]}),
        ),
    )
    .await;
    assert_eq!(booking.status, StatusCode::CREATED);
    let booking_id = booking.body["id"].as_str().unwrap().to_string();

    let hold = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token_a),
            &[],
            json!({"allocations": [allocation(&resource_id, "2026-07-14T08:00:00Z", "2026-07-14T09:00:00Z")]}),
        ),
    )
    .await;
    assert_eq!(hold.status, StatusCode::CREATED);
    let hold_id = hold.body["id"].as_str().unwrap().to_string();

    // Tenant B sees nothing and cannot mutate tenant A's data.
    let cases = [
        (Method::GET, format!("/v1/resources/{resource_id}"), None),
        (Method::GET, format!("/v1/bookings/{booking_id}"), None),
        (Method::GET, format!("/v1/holds/{hold_id}"), None),
        (Method::DELETE, format!("/v1/holds/{hold_id}"), None),
        (
            Method::POST,
            format!("/v1/bookings/{booking_id}/cancel"),
            Some(json!({})),
        ),
    ];
    for (method, path, body) in cases {
        let response = match body {
            Some(body) => send(&app, json_request(method, &path, Some(&token_b), &[], body)).await,
            None => send(&app, request(method, &path, Some(&token_b), &[], None)).await,
        };
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(response.code(), "not_found", "{path}");
    }

    let create_with_foreign_resource = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token_b),
            &[],
            json!({"allocations": [allocation(&resource_id, "2026-07-14T09:00:00Z", "2026-07-14T10:00:00Z")]}),
        ),
    )
    .await;
    assert_eq!(create_with_foreign_resource.status, StatusCode::NOT_FOUND);

    let lists = ["/v1/resources", "/v1/bookings", "/v1/events"];
    for path in lists {
        let response = send(&app, request(Method::GET, path, Some(&token_b), &[], None)).await;
        assert_eq!(response.status, StatusCode::OK, "{path}");
        match path {
            "/v1/events" => assert_eq!(response.body["events"], json!([])),
            _ => assert_eq!(response.body["items"], json!([])),
        }
    }

    // Tenant B's own data is independent.
    let response = send(
        &app,
        json_request(
            Method::POST,
            "/v1/resources",
            Some(&token_b),
            &[],
            json!({"kind": "room", "name": "B room"}),
        ),
    )
    .await;
    assert_eq!(response.status, StatusCode::CREATED);

    // Tenant id of key B is the B tenant.
    assert_eq!(
        app.tenant_b.to_string(),
        "00000000-0000-0000-0000-00000000000b"
    );
}

#[tokio::test]
async fn reschedule_soft_delete_and_metrics() {
    let app = test_app().await;
    let token = app.token_a.clone();
    let resource_id = create_salon(&app, &token).await;

    let created = send(
        &app,
        json_request(
            Method::POST,
            "/v1/bookings",
            Some(&token),
            &[],
            json!({
                "allocations": [allocation(&resource_id, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z")],
                "metadata": {"customer": "c1"}
            }),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.body);
    let booking_id = created.body["id"].as_str().unwrap().to_string();

    // Reschedule with idempotency key: 07:00-08:00Z -> 08:00-09:00Z.
    let reschedule_usl = format!("/v1/bookings/{booking_id}/reschedule");
    let reschedule_body = json!({
        "allocations": [allocation(&resource_id, "2026-07-14T08:00:00Z", "2026-07-14T09:00:00Z")]
    });
    let reschedule_key = [("Idempotency-Key", "resched-1")];
    let rescheduled = send(
        &app,
        json_request(
            Method::POST,
            &reschedule_usl,
            Some(&token),
            &reschedule_key,
            reschedule_body.clone(),
        ),
    )
    .await;
    assert_eq!(rescheduled.status, StatusCode::OK, "{:?}", rescheduled.body);
    assert_eq!(rescheduled.body["id"], json!(booking_id));
    assert_eq!(rescheduled.body["status"], "confirmed");
    assert_eq!(
        rescheduled.body["allocations"][0]["starts_at"],
        "2026-07-14T08:00:00Z"
    );
    assert_eq!(
        rescheduled.body["allocations"][0]["ends_at"],
        "2026-07-14T09:00:00Z"
    );
    assert_eq!(rescheduled.body["metadata"], json!({"customer": "c1"}));
    assert_eq!(rescheduled.body["updated_at"], NOW);
    assert_eq!(rescheduled.body["created_at"], NOW);

    let replay = send(
        &app,
        json_request(
            Method::POST,
            &reschedule_usl,
            Some(&token),
            &reschedule_key,
            reschedule_body,
        ),
    )
    .await;
    assert_eq!(replay.status, StatusCode::OK);
    assert!(replay.replayed());
    assert_eq!(replay.body, rescheduled.body);

    // Old slot free, new slot blocked.
    let availability = send(
        &app,
        json_request(
            Method::POST,
            "/v1/availability/check",
            Some(&token),
            &[],
            json!({"items": [
                {"resource_id": resource_id, "during": {"start": "2026-07-14T07:00:00Z", "end": "2026-07-14T08:00:00Z"}, "units": 1},
                {"resource_id": resource_id, "during": {"start": "2026-07-14T08:00:00Z", "end": "2026-07-14T09:00:00Z"}, "units": 1}
            ]}),
        ),
    )
    .await;
    assert_eq!(availability.status, StatusCode::OK);
    assert_eq!(availability.body["results"][0]["available"], true);
    assert_eq!(availability.body["results"][1]["available"], false);
    assert_eq!(
        availability.body["results"][1]["reason"],
        "insufficient_capacity"
    );

    let events = send(
        &app,
        request(Method::GET, "/v1/events", Some(&token), &[], None),
    )
    .await;
    let kinds: Vec<&str> = events.body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["booking.created", "booking.rescheduled"]);
    assert_eq!(
        events.body["events"][1]["payload"]["previous_allocations"][0]["starts_at"],
        "2026-07-14T07:00:00Z"
    );

    // Occupy 09:00-10:00Z; failed reschedule must keep the booking untouched and add no event.
    let other = send(
        &app,
        json_request(
            Method::POST,
            "/v1/bookings",
            Some(&token),
            &[],
            json!({"allocations": [allocation(&resource_id, "2026-07-14T09:00:00Z", "2026-07-14T10:00:00Z")]}),
        ),
    )
    .await;
    assert_eq!(other.status, StatusCode::CREATED);
    let failed = send(
        &app,
        json_request(
            Method::POST,
            &reschedule_usl,
            Some(&token),
            &[("Idempotency-Key", "resched-2")],
            json!({"allocations": [allocation(&resource_id, "2026-07-14T09:00:00Z", "2026-07-14T10:00:00Z")]}),
        ),
    )
    .await;
    assert_eq!(failed.status, StatusCode::CONFLICT);
    assert_eq!(failed.code(), "insufficient_capacity");

    let fetched = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/bookings/{booking_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(fetched.body, rescheduled.body);
    let events_after_failure = send(
        &app,
        request(Method::GET, "/v1/events", Some(&token), &[], None),
    )
    .await;
    assert_eq!(
        events_after_failure.body["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "booking.rescheduled")
            .count(),
        1
    );

    // Completed bookings cannot be rescheduled.
    let _ = send(
        &app,
        request(
            Method::POST,
            &format!("/v1/bookings/{booking_id}/complete"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    let after_complete = send(
        &app,
        json_request(
            Method::POST,
            &reschedule_usl,
            Some(&token),
            &[],
            json!({"allocations": [allocation(&resource_id, "2026-07-14T11:00:00Z", "2026-07-14T12:00:00Z")]}),
        ),
    )
    .await;
    assert_eq!(after_complete.status, StatusCode::CONFLICT);
    assert_eq!(after_complete.code(), "invalid_transition");

    // Soft delete: resource becomes inactive; existing bookings stay readable; new ones rejected.
    let deleted = send(
        &app,
        request(
            Method::DELETE,
            &format!("/v1/resources/{resource_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::OK, "{:?}", deleted.body);
    assert_eq!(deleted.body["active"], false);
    let deleted_again = send(
        &app,
        request(
            Method::DELETE,
            &format!("/v1/resources/{resource_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(deleted_again.status, StatusCode::OK);
    assert_eq!(deleted_again.body["active"], false);
    let booking_still_there = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/bookings/{booking_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(booking_still_there.status, StatusCode::OK);

    let rejected = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[],
            json!({"allocations": [allocation(&resource_id, "2026-07-14T11:00:00Z", "2026-07-14T12:00:00Z")]}),
        ),
    )
    .await;
    assert_eq!(rejected.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(rejected.code(), "resource_inactive");

    let delete_missing = send(
        &app,
        request(
            Method::DELETE,
            "/v1/resources/0198c3c4-0000-7000-8000-000000000000",
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(delete_missing.status, StatusCode::NOT_FOUND);

    // Metrics: public, text exposition format, counters advance across requests.
    let unauthorized = send(
        &app,
        request(Method::POST, "/v1/resources", None, &[], None),
    )
    .await;
    assert_eq!(unauthorized.status, StatusCode::UNAUTHORIZED);

    let first = send(&app, request(Method::GET, "/metrics", None, &[], None)).await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(
        first.headers.get(header::CONTENT_TYPE).unwrap(),
        "text/plain; version=0.0.4; charset=utf-8"
    );
    let text = first.body.as_str().expect("metrics text");
    let first_total = metric_value(text, "bookingd_http_requests_total ");
    assert!(first_total >= 1, "{text}");
    // 409 (failed reschedule) + 409 (completed reschedule) + 422 (inactive hold) + 404 (missing
    // delete) + 401 (missing auth).
    assert_eq!(
        metric_value(text, "bookingd_http_responses_total{class=\"4xx\"} "),
        5
    );
    assert_eq!(
        metric_value(text, "bookingd_http_responses_total{class=\"5xx\"} "),
        0
    );
    assert!(metric_value(text, "bookingd_http_responses_total{class=\"2xx\"} ") >= 1);

    let health = send(&app, request(Method::GET, "/healthz", None, &[], None)).await;
    assert_eq!(health.status, StatusCode::OK);
    let second = send(&app, request(Method::GET, "/metrics", None, &[], None)).await;
    let text2 = second.body.as_str().expect("metrics text");
    // The first /metrics response itself is counted after being rendered, plus /healthz.
    assert_eq!(
        metric_value(text2, "bookingd_http_requests_total "),
        first_total + 2
    );
}

#[tokio::test]
async fn request_ids_trace_context_and_latency_histogram() {
    let app = test_app().await;

    // A client-supplied request id is echoed back on the response.
    let with_id = send(
        &app,
        request(
            Method::GET,
            "/healthz",
            None,
            &[("x-request-id", "client-req.123")],
            None,
        ),
    )
    .await;
    assert_eq!(with_id.status, StatusCode::OK);
    assert_eq!(
        with_id
            .headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok()),
        Some("client-req.123")
    );
    // No OpenTelemetry layer is installed in unit tests, so no trace context is emitted.
    assert!(with_id.headers.get("traceparent").is_none());

    // Missing or malformed request ids are replaced with a generated UUID.
    let generated = send(&app, request(Method::GET, "/healthz", None, &[], None)).await;
    let generated_id = generated
        .headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .expect("generated request id");
    assert!(
        uuid::Uuid::parse_str(generated_id).is_ok(),
        "{generated_id}"
    );

    let malformed = send(
        &app,
        request(
            Method::GET,
            "/healthz",
            None,
            &[("x-request-id", "has space")],
            None,
        ),
    )
    .await;
    let malformed_id = malformed
        .headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .expect("replacement request id");
    assert_ne!(malformed_id, "has space");
    assert!(uuid::Uuid::parse_str(malformed_id).is_ok());

    // Latency histogram is exported and counts every completed request.
    let metrics = send(&app, request(Method::GET, "/metrics", None, &[], None)).await;
    assert_eq!(metrics.status, StatusCode::OK);
    let text = metrics.body.as_str().expect("metrics text");
    let observations = metric_value(text, "bookingd_http_request_duration_seconds_count ");
    // Three prior requests are recorded before this /metrics response itself completes.
    assert!(observations >= 3, "{text}");
    assert!(text.contains("bookingd_http_request_duration_seconds_bucket{le=\"+Inf\"} "));
    assert!(text.contains("bookingd_http_request_duration_seconds_bucket{le=\"0.005\"} "));
    assert!(text.contains("bookingd_http_request_duration_seconds_sum "));
}

#[tokio::test]
async fn quote_provider_snapshots_over_http() {
    let app = test_app_inner(Some(Arc::new(FixedQuoteProvider))).await;
    let token = app.token_a.clone();
    let resource_id = create_salon(&app, &token).await;

    // Hold: quote computed and stored.
    let hold = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[],
            json!({
                "allocations": [allocation(&resource_id, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z")],
                "metadata": {"customer": "c1"}
            }),
        ),
    )
    .await;
    assert_eq!(hold.status, StatusCode::CREATED, "{:?}", hold.body);
    assert_eq!(
        hold.body["quote"],
        json!({"currency": "EUR", "amount_cents": 1500, "reschedule": false})
    );
    let hold_id = hold.body["id"].as_str().unwrap().to_string();

    // Confirm carries the hold snapshot to the booking.
    let confirmed = send(
        &app,
        json_request(
            Method::POST,
            &format!("/v1/holds/{hold_id}/confirm"),
            Some(&token),
            &[],
            json!({}),
        ),
    )
    .await;
    assert_eq!(
        confirmed.status,
        StatusCode::CREATED,
        "{:?}",
        confirmed.body
    );
    assert_eq!(confirmed.body["quote"], hold.body["quote"]);
    let booking_id = confirmed.body["id"].as_str().unwrap().to_string();

    // Reschedule recomputes the snapshot (amount changes and reschedule=true).
    let rescheduled = send(
        &app,
        json_request(
            Method::POST,
            &format!("/v1/bookings/{booking_id}/reschedule"),
            Some(&token),
            &[],
            json!({"allocations": [allocation(&resource_id, "2026-07-14T08:00:00Z", "2026-07-14T09:00:00Z")]}),
        ),
    )
    .await;
    assert_eq!(rescheduled.status, StatusCode::OK, "{:?}", rescheduled.body);
    assert_eq!(
        rescheduled.body["quote"],
        json!({"currency": "EUR", "amount_cents": 1600, "reschedule": true})
    );

    let fetched = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/bookings/{booking_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(fetched.body["quote"], rescheduled.body["quote"]);

    // The reschedule event payload carries the new quote snapshot.
    let events = send(
        &app,
        request(Method::GET, "/v1/events", Some(&token), &[], None),
    )
    .await;
    let rescheduled_event = events.body["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "booking.rescheduled")
        .expect("rescheduled event");
    assert_eq!(
        rescheduled_event["payload"]["booking"]["quote"],
        rescheduled.body["quote"]
    );

    // Provider rejection maps to 422 quote_rejected and persists nothing.
    let rejected = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[],
            json!({
                "allocations": [allocation(&resource_id, "2026-07-14T11:00:00Z", "2026-07-14T12:00:00Z")],
                "metadata": {"reject": true}
            }),
        ),
    )
    .await;
    assert_eq!(
        rejected.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{:?}",
        rejected.body
    );
    assert_eq!(rejected.code(), "quote_rejected");
    assert!(
        rejected.body["detail"]
            .as_str()
            .unwrap()
            .contains("no price")
    );

    let availability = send(
        &app,
        json_request(
            Method::POST,
            "/v1/availability/check",
            Some(&token),
            &[],
            json!({"items": [{
                "resource_id": resource_id,
                "during": {"start": "2026-07-14T11:00:00Z", "end": "2026-07-14T12:00:00Z"},
                "units": 1
            }]}),
        ),
    )
    .await;
    assert_eq!(availability.body["results"][0]["available"], true);
}

#[tokio::test]
async fn sweep_prunes_expired_idempotency_keys_and_old_outbox_events() {
    let app = test_app().await;
    let token = app.token_a.clone();
    let resource_id = create_salon(&app, &token).await;

    let created = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[("Idempotency-Key", "sweep-hold")],
            json!({
                "allocations": [allocation(&resource_id, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z")],
                "ttl_ms": 60_000
            }),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let hold_id = created.body["id"].as_str().unwrap().to_string();

    // 25 h later: hold and idempotency key are expired; outbox retention not requested.
    app.clock.advance(25 * 60 * 60 * 1000);
    let report = app
        .backend
        .sweep(app.clock.now(), None)
        .await
        .expect("sweep");
    assert!(report.idempotency_keys_deleted >= 1, "{report:?}");
    assert_eq!(report.outbox_events_deleted, 0);

    let hold = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/holds/{hold_id}"),
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(hold.status, StatusCode::OK);
    assert_eq!(hold.body["status"], "expired");

    let events_before = send(
        &app,
        request(Method::GET, "/v1/events", Some(&token), &[], None),
    )
    .await;
    assert!(!events_before.body["events"].as_array().unwrap().is_empty());

    // 40 more days: events are older than the 30-day retention and get pruned.
    app.clock.advance(40 * 24 * 60 * 60 * 1000);
    let report = app
        .backend
        .sweep(app.clock.now(), Some(30))
        .await
        .expect("sweep with retention");
    assert!(report.outbox_events_deleted >= 1, "{report:?}");

    let events_after = send(
        &app,
        request(Method::GET, "/v1/events", Some(&token), &[], None),
    )
    .await;
    assert_eq!(events_after.status, StatusCode::OK);
    assert_eq!(events_after.body["events"], json!([]));
    assert!(events_after.body["next_after"].is_null());
}

#[tokio::test]
async fn input_hardening_limits() {
    let app = test_app().await;
    let token = app.token_a.clone();
    let resource_id = create_salon(&app, &token).await;

    // Bodies over 64 KiB get a problem+json 413 instead of a bare axum rejection.
    let oversized = format!("{{\"kind\":\"staff\",\"name\":\"{}\"}}", "a".repeat(70_000));
    let response = send(
        &app,
        request(
            Method::POST,
            "/v1/resources",
            Some(&token),
            &[],
            Some(oversized.as_bytes()),
        ),
    )
    .await;
    assert_eq!(response.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(response.code(), "payload_too_large");
    assert_eq!(
        response.body["type"],
        "https://booking-kit.dev/problems/payload-too-large"
    );
    assert_eq!(
        response.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/problem+json"
    );

    // Metadata is capped at 16 KiB serialized even though the body fits in 64 KiB.
    let metadata = send(
        &app,
        json_request(
            Method::POST,
            "/v1/resources",
            Some(&token),
            &[],
            json!({"kind": "staff", "name": "Big", "metadata": {"blob": "x".repeat(20_000)}}),
        ),
    )
    .await;
    assert_eq!(metadata.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(metadata.code(), "validation_error");
    assert_eq!(metadata.body["errors"][0]["field"], "metadata");

    // Mass allocation is rejected before touching the store.
    let too_many = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[],
            json!({"allocations": vec![
                allocation(&resource_id, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z");
                33
            ]}),
        ),
    )
    .await;
    assert_eq!(too_many.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(too_many.code(), "validation_error");
    assert_eq!(too_many.body["errors"][0]["field"], "allocations");

    // Query range cap (31 days by default): 32-day slot search and check item fail.
    let too_wide_slots = send(
        &app,
        json_request(
            Method::POST,
            "/v1/availability/slots",
            Some(&token),
            &[],
            json!({
                "resource_ids": [resource_id],
                "from": "2026-07-14T00:00:00Z",
                "to": "2026-08-15T00:00:00Z",
                "duration_ms": 3_600_000,
                "step_ms": 3_600_000
            }),
        ),
    )
    .await;
    assert_eq!(too_wide_slots.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(too_wide_slots.code(), "validation_error");
    assert_eq!(too_wide_slots.body["errors"][0]["field"], "to");

    let long_check = send(
        &app,
        json_request(
            Method::POST,
            "/v1/availability/check",
            Some(&token),
            &[],
            json!({"items": [{
                "resource_id": resource_id,
                "during": {
                    "start": "2026-07-14T07:00:00Z",
                    "end": "2026-08-15T07:00:00Z"
                },
                "units": 1
            }]}),
        ),
    )
    .await;
    assert_eq!(long_check.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(long_check.code(), "validation_error");
    assert_eq!(long_check.body["errors"][0]["field"], "items[0].during");

    // Allocation duration cap (366 days by default).
    let long_hold = send(
        &app,
        json_request(
            Method::POST,
            "/v1/holds",
            Some(&token),
            &[],
            json!({"allocations": [allocation(
                &resource_id,
                "2026-07-14T07:00:00Z",
                "2027-07-16T07:00:00Z"
            )]}),
        ),
    )
    .await;
    assert_eq!(long_hold.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(long_hold.code(), "validation_error");
    assert_eq!(
        long_hold.body["errors"][0]["field"],
        "allocations[0].during"
    );

    // None of the rejected writes created a hold.
    let list = send(
        &app,
        request(
            Method::GET,
            "/v1/bookings?limit=10",
            Some(&token),
            &[],
            None,
        ),
    )
    .await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.body["items"], json!([]));
}

#[tokio::test]
async fn rate_limiting_is_per_tenant_and_returns_retry_after() {
    let app = test_app_full(None, Some((1, 2))).await;

    let header = |response: &TestResponse, name: &str| -> String {
        response
            .headers
            .get(name)
            .unwrap_or_else(|| panic!("missing {name} header"))
            .to_str()
            .expect("ascii header")
            .to_owned()
    };
    for expected_remaining in ["1", "0"] {
        let response = send(
            &app,
            request(Method::GET, "/v1/resources", Some(&app.token_a), &[], None),
        )
        .await;
        assert_eq!(response.status, StatusCode::OK);
        assert_eq!(header(&response, "ratelimit-limit"), "2");
        assert_eq!(header(&response, "ratelimit-remaining"), expected_remaining);
        assert!(
            header(&response, "ratelimit-reset").parse::<u64>().is_ok(),
            "ratelimit-reset must be delta-seconds"
        );
    }
    let limited = send(
        &app,
        request(Method::GET, "/v1/resources", Some(&app.token_a), &[], None),
    )
    .await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.code(), "rate_limited");
    assert_eq!(header(&limited, "ratelimit-limit"), "2");
    assert_eq!(header(&limited, "ratelimit-remaining"), "0");
    assert!(
        header(&limited, "ratelimit-reset").parse::<u64>().unwrap() >= 1,
        "reset should point at the next refill window"
    );
    assert_eq!(
        limited.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/problem+json"
    );
    assert!(
        limited.body["detail"]
            .as_str()
            .unwrap()
            .contains("retry after"),
        "{:?}",
        limited.body
    );
    let retry_after = limited
        .headers
        .get(header::RETRY_AFTER)
        .expect("Retry-After header")
        .to_str()
        .unwrap();
    assert!(retry_after.parse::<u64>().unwrap() >= 1, "{retry_after}");

    // Another tenant has an independent bucket and its own headers.
    let other_tenant = send(
        &app,
        request(Method::GET, "/v1/resources", Some(&app.token_b), &[], None),
    )
    .await;
    assert_eq!(other_tenant.status, StatusCode::OK);
    assert_eq!(header(&other_tenant, "ratelimit-limit"), "2");
    assert_eq!(header(&other_tenant, "ratelimit-remaining"), "1");

    // Health endpoints are not rate limited and carry no rate-limit headers.
    let health = send(&app, request(Method::GET, "/healthz", None, &[], None)).await;
    assert_eq!(health.status, StatusCode::OK);
    assert!(health.headers.get("ratelimit-limit").is_none());

    // Invalid credentials still get the normal 401 response, not a rate-limit rejection.
    let unauthorized = send(
        &app,
        request(Method::GET, "/v1/resources", Some("bk_wrong"), &[], None),
    )
    .await;
    assert_eq!(unauthorized.status, StatusCode::UNAUTHORIZED);
    assert!(unauthorized.headers.get("ratelimit-limit").is_none());
}

#[test]
fn openapi_document_matches_committed_contract() {
    let generated = serde_json::to_value(booking_http::openapi()).expect("openapi json");
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../openapi.json");
    if std::env::var("UPDATE_OPENAPI").as_deref() == Ok("1") {
        let pretty = serde_json::to_string_pretty(&generated).expect("pretty openapi");
        std::fs::write(&path, format!("{pretty}\n")).expect("write openapi.json");
        return;
    }
    let committed: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect(
            "openapi.json is missing; run with UPDATE_OPENAPI=1 cargo test -p booking-http",
        ))
        .expect("committed openapi.json is valid JSON");
    assert_eq!(
        committed, generated,
        "openapi.json is out of date; run UPDATE_OPENAPI=1 cargo test -p booking-http"
    );
    let paths = committed["paths"].as_object().expect("paths object");
    for expected in [
        "/healthz",
        "/readyz",
        "/v1/resources",
        "/v1/resources/{id}/schedule",
        "/v1/availability/slots",
        "/v1/holds",
        "/v1/holds/{id}/confirm",
        "/v1/bookings",
        "/v1/bookings/{id}/cancel",
        "/v1/events",
    ] {
        assert!(paths.contains_key(expected), "missing path {expected}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_idempotent_hold_requests_are_serialized() {
    let app = test_app().await;
    let token = app.token_a.clone();
    let resource_id = create_salon(&app, &token).await;
    let body = json!({
        "allocations": [allocation(&resource_id, "2026-07-14T07:00:00Z", "2026-07-14T08:00:00Z")],
        "ttl_ms": 900_000,
        "metadata": {"customer": "race"}
    });
    let key = [("Idempotency-Key", "concurrent-hold-1")];
    let (left, right) = tokio::join!(
        send(
            &app,
            json_request(Method::POST, "/v1/holds", Some(&token), &key, body.clone()),
        ),
        send(
            &app,
            json_request(Method::POST, "/v1/holds", Some(&token), &key, body.clone()),
        ),
    );

    let responses = [&left, &right];
    let mut accepted: Vec<&TestResponse> = Vec::new();
    for response in responses {
        if response.status == StatusCode::CREATED {
            accepted.push(response);
        } else {
            assert_eq!(response.status, StatusCode::CONFLICT, "{:?}", response.body);
            assert_eq!(response.code(), "idempotency_in_progress");
        }
    }
    assert!(
        !accepted.is_empty(),
        "at least one request must create the hold"
    );
    if accepted.len() == 2 {
        assert!(
            accepted[0].replayed() ^ accepted[1].replayed(),
            "if both succeed, one must be a replay"
        );
        assert_eq!(accepted[0].body, accepted[1].body);
    } else {
        assert!(!accepted[0].replayed());
    }
    let hold_id = accepted[0].body["id"].as_str().expect("hold id").to_owned();

    // Once the first request is complete, the same key replays the stored response.
    let replay = send(
        &app,
        json_request(Method::POST, "/v1/holds", Some(&token), &key, body.clone()),
    )
    .await;
    assert_eq!(replay.status, StatusCode::CREATED, "{:?}", replay.body);
    assert!(replay.replayed());
    assert_eq!(replay.body["id"], hold_id);

    // Exactly one hold (one unit of capacity) exists for the slot.
    let other_key = [("Idempotency-Key", "concurrent-hold-2")];
    let blocked = send(
        &app,
        json_request(Method::POST, "/v1/holds", Some(&token), &other_key, body),
    )
    .await;
    assert_eq!(blocked.status, StatusCode::CONFLICT, "{:?}", blocked.body);
    assert_eq!(blocked.code(), "insufficient_capacity");
}
