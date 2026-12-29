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

fn post_with_auth(path: &str, body: Vec<u8>, auth: Option<&str>) -> Request<Body> {
    let mut request = Request::post(path).header("content-type", "application/json");
    if let Some(token) = auth {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.body(Body::from(body)).unwrap()
}

fn post(path: &str, body: Vec<u8>) -> Request<Body> {
    post_with_auth(path, body, Some(common::TOKEN))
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

#[tokio::test]
async fn a_missing_or_wrong_token_is_refused_and_nothing_is_stored() {
    // name, path, auth
    let cases = [
        ("missing", "/v1/traces", None),
        ("wrong", "/v1/traces", Some("not-the-token")),
        (
            "wrong length",
            "/v1/traces",
            Some("a-much-longer-wrong-token"),
        ),
        ("unknown route", "/v1/metrics", None),
    ];
    for (name, path, auth) in cases {
        let app = super::common::app();
        let request = post_with_auth(path, b"{}".to_vec(), auth);
        let (status, body) = send(app.clone(), request).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{name}: {body}");
        assert_eq!(body["error"]["code"], "unauthorized", "{name}: {body}");
        let rows = app.store.query("MATCH (r:Run) RETURN count(r)").unwrap();
        assert_eq!(rows[0][0], "0", "{name} stored a run");
    }
}

#[tokio::test]
async fn each_configured_writer_is_accepted_and_attributed_to_its_own_name() {
    for (name, token) in [("alpha", "token-alpha"), ("beta", "token-beta")] {
        let app =
            super::common::app_with_tokens(&[("alpha", "token-alpha"), ("beta", "token-beta")]);
        let request = post_with_auth("/v1/traces", common::export("success"), Some(token));
        let (status, body) = send(app.clone(), request).await;
        assert_eq!(status, StatusCode::OK, "{name}: {body}");
        let rows = app
            .store
            .query("MATCH (r:Run) RETURN r.writer_name")
            .unwrap();
        assert_eq!(rows, [[name]], "{name} attribution");
    }
}

#[tokio::test]
async fn health_stays_public_while_writes_still_need_a_token_with_no_writers() {
    let app = super::common::app_without_tokens();
    let (status, _) = send(
        app.clone(),
        Request::get("/healthz").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "healthz is public");
    let (status, body) = send(
        app.clone(),
        post_with_auth("/v1/traces", common::export("success"), None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    let rows = app.store.query("MATCH (r:Run) RETURN count(r)").unwrap();
    assert_eq!(rows[0][0], "0");
}
