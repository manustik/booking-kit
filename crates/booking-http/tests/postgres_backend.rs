#![cfg(feature = "store-postgres")]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use booking_core::{BookingService, ServiceConfig, SystemClock, TenantId, Timestamp};
use booking_http::{Backend, build_router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(
    router: &axum::Router,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let response = router.clone().oneshot(request).await.expect("response");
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
    (status, headers, body)
}

fn json_request(
    method: Method,
    uri: &str,
    token: &str,
    headers: &[(&str, &str)],
    body: Value,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder
        .body(Body::from(serde_json::to_vec(&body).expect("body")))
        .expect("request")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_backend_serves_http_flow_with_idempotency() {
    let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("TEST_DATABASE_URL is not set; skipping PostgreSQL HTTP backend test");
        return;
    };
    let backend = Backend::connect(&url).await.expect("connect backend");
    // Unique tenant per run keeps shared tables conflict-free.
    let tenant = TenantId::new();
    let key = backend
        .create_api_key(tenant, Some("http-postgres"), Timestamp::now())
        .await
        .expect("create api key");
    assert_eq!(
        backend.lookup_api_key(&key.key).await.expect("lookup"),
        Some(tenant)
    );

    let service = BookingService::new(
        backend.clone(),
        Arc::new(SystemClock),
        ServiceConfig::default(),
    );
    let router = build_router(service);
    let token = key.key;

    // Create resource + schedule.
    let (status, _, resource) = send(
        &router,
        json_request(
            Method::POST,
            "/v1/resources",
            &token,
            &[],
            json!({"kind": "staff", "name": "PG"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resource:?}");
    let resource_id = resource["id"].as_str().expect("resource id").to_string();

    let (status, _, schedule) = send(
        &router,
        json_request(
            Method::PUT,
            &format!("/v1/resources/{resource_id}/schedule"),
            &token,
            &[],
            json!({
                "timezone": "Europe/Andorra",
                "windows": [{"weekday": "monday", "start": "09:00:00", "end": "17:00:00"}]
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{schedule:?}");

    // Hold with Idempotency-Key on PostgreSQL.
    let hold_body = json!({
        "allocations": [{
            "resource_id": resource_id,
            "during": {"start": "2030-01-07T09:00:00Z", "end": "2030-01-07T10:00:00Z"}
        }],
        "allow_outside_schedule": true
    });
    let idempotency = [("Idempotency-Key", "pg-flow-hold")];
    let (status, headers, hold) = send(
        &router,
        json_request(
            Method::POST,
            "/v1/holds",
            &token,
            &idempotency,
            hold_body.clone(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{hold:?}");
    assert!(headers.get("idempotency-replayed").is_none());
    let hold_id = hold["id"].as_str().expect("hold id").to_string();

    let (status, headers, replay) = send(
        &router,
        json_request(
            Method::POST,
            "/v1/holds",
            &token,
            &idempotency,
            hold_body.clone(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        headers
            .get("idempotency-replayed")
            .and_then(|value| value.to_str().ok()),
        Some("true")
    );
    assert_eq!(replay, hold);

    let mut conflicting = hold_body.clone();
    conflicting["allow_outside_schedule"] = json!(false);
    let (status, _, conflict) = send(
        &router,
        json_request(Method::POST, "/v1/holds", &token, &idempotency, conflicting),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict:?}");
    assert_eq!(conflict["code"], "idempotency_conflict");

    // Confirm the hold with idempotency, then verify the booking is readable.
    let (status, _, booking) = send(
        &router,
        json_request(
            Method::POST,
            &format!("/v1/holds/{hold_id}/confirm"),
            &token,
            &[("Idempotency-Key", "pg-flow-confirm")],
            json!({"metadata": {"source": "postgres-test"}}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{booking:?}");
    assert_eq!(booking["status"], "confirmed");
    let booking_id = booking["id"].as_str().expect("booking id").to_string();

    let (status, _, fetched) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(format!("/v1/bookings/{booking_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fetched:?}");
    assert_eq!(fetched["metadata"]["source"], "postgres-test");

    // Events feed contains our committed events.
    let (status, _, events) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri("/v1/events")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{events:?}");
    assert_eq!(events["events"].as_array().expect("events").len(), 3);
}
