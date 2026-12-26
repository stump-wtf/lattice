//! The routes, called on the router without a socket.
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use super::common;

async fn send(app: lattice_shell::http::App, request: Request<Body>) -> (StatusCode, Value) {
    let response = lattice_shell::http::router(app)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn post(path: &str, body: Vec<u8>) -> Request<Body> {
    Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn a_trace_is_accepted_and_projected() {
    let app = super::common::app();
    let (status, body) = send(app.clone(), post("/v1/traces", common::export("success"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["traces"], 1, "{body}");
    assert_eq!(body["written"], 4, "an agent, a run and two spans: {body}");
    let rows = app.store.query("MATCH (r:Run) RETURN count(r)").unwrap();
    assert_eq!(rows[0][0], "1");
}

#[tokio::test]
async fn a_second_export_of_the_same_trace_changes_nothing() {
    let app = super::common::app();
    let body = common::export("success");
    send(app.clone(), post("/v1/traces", body.clone())).await;
    let (status, again) = send(app.clone(), post("/v1/traces", body)).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["written"], 0, "{again}");
    assert_eq!(again["duplicates"], 2, "{again}");
}

// name, body, status, code
static REFUSED: &[(&str, &[u8], StatusCode, &str)] = &[
    ("not JSON", b"{nope", StatusCode::BAD_REQUEST, "malformed_export"),
    ("not OTLP", br#"{"resourceSpans":"no"}"#, StatusCode::BAD_REQUEST, "malformed_export"),
    (
        "a bad trace id",
        br#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"zz","spanId":"0102030405060708"}]}]}]}"#,
        StatusCode::BAD_REQUEST,
        "malformed_export",
    ),
];

#[tokio::test]
async fn a_refused_body_answers_the_envelope() {
    for (name, body, want_status, want_code) in REFUSED {
        let (status, body) = send(super::common::app(), post("/v1/traces", body.to_vec())).await;
        assert_eq!(status, *want_status, "{name}: {body}");
        assert_eq!(body["error"]["code"], *want_code, "{name}: {body}");
    }
}

#[tokio::test]
async fn an_oversized_body_is_refused() {
    let big = vec![b'x'; lattice_shell::http::MAX_BODY + 1];
    let (status, body) = send(super::common::app(), post("/v1/traces", big)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(body["error"]["code"], "body_too_large", "{body}");
}

#[tokio::test]
async fn another_path_is_not_found_in_the_same_shape() {
    let (status, body) = send(super::common::app(), post("/v1/metrics", b"{}".to_vec())).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
}

#[tokio::test]
async fn an_empty_batch_is_a_legal_export() {
    let (status, body) = send(super::common::app(), post("/v1/traces", b"{}".to_vec())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["traces"], 0, "{body}");
}

#[tokio::test]
async fn the_health_route_answers_ok() {
    let (status, _) = send(
        super::common::app(),
        Request::get("/healthz").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}
