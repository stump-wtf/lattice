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

fn get_with_auth(path: &str, auth: Option<&str>) -> Request<Body> {
    let mut request = Request::get(path);
    if let Some(token) = auth {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.body(Body::empty()).unwrap()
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

#[tokio::test]
async fn the_reader_token_reads_a_run_back() {
    let app = super::common::app_with_reader();
    // Write one run with the writer token, then read it back with the reader.
    let (status, body) = send(app.clone(), post("/v1/traces", common::export("success"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let trace = "0102030405060708090a0b0c0d0e0f10";
    let (status, body) = send(
        app.clone(),
        get_with_auth(&format!("/v1/runs/{trace}"), Some(common::READER_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["trace_id"], trace, "{body}");
    assert_eq!(body["run_id"], "run-1", "{body}");
    assert_eq!(body["task_outcome"], "success", "{body}");
    assert_eq!(body["harness"], "crush", "{body}");
    assert_eq!(body["error_type"], "TimeoutError", "{body}");
}

#[tokio::test]
async fn read_routes_take_the_reader_and_refuse_a_writer_token() {
    let app = super::common::app_with_reader();
    // Write one run so the read has something to return.
    send(app.clone(), post("/v1/traces", common::export("success"))).await;
    let trace = "0102030405060708090a0b0c0d0e0f10";
    // The reader token works.
    let (status, body) = send(
        app.clone(),
        get_with_auth(&format!("/v1/runs/{trace}"), Some(common::READER_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The writer token is refused on the read route.
    let (status, body) = send(
        app.clone(),
        get_with_auth(&format!("/v1/runs/{trace}"), Some(common::TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized", "{body}");
    // No token is refused.
    let (status, body) = send(
        app.clone(),
        get_with_auth(&format!("/v1/runs/{trace}"), None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized", "{body}");
}

/// A two-span export for one trace id, so several runs can be written
/// through `POST /v1/traces` under different traces.
fn export_for(trace: &str) -> Vec<u8> {
    format!(
        r#"{{"resourceSpans":[{{"resource":{{"attributes":[{{"key":"service.name","value":{{"stringValue":"crush"}}}}]}},"scopeSpans":[{{"spans":[
            {{"traceId":"{trace}","spanId":"0102030405060708","name":"agent.run","startTimeUnixNano":"100","endTimeUnixNano":"900","attributes":[{{"key":"lattice.eval.agent","value":{{"stringValue":"crush"}}}},{{"key":"lattice.eval.run_id","value":{{"stringValue":"run-{trace}"}}}},{{"key":"lattice.eval.task_outcome","value":{{"stringValue":"success"}}}}]}},
            {{"traceId":"{trace}","spanId":"1112131415161718","parentSpanId":"0102030405060708","name":"tool.call","startTimeUnixNano":"110","endTimeUnixNano":"150"}}
        ]}}]}}]}}"#
    )
    .into_bytes()
}

/// Writes one run per trace id through the real `POST /v1/traces` route,
/// in order, and asserts each was accepted.
async fn write_runs(app: &lattice_shell::http::App, traces: &[&str]) {
    for (index, trace) in traces.iter().enumerate() {
        let (status, body) = send(app.clone(), post("/v1/traces", export_for(trace))).await;
        assert_eq!(status, StatusCode::OK, "{index} {trace}: {body}");
    }
}

#[tokio::test]
async fn the_list_route_returns_every_run_written() {
    let app = super::common::app_with_reader();
    let traces = [
        "0102030405060708090a0b0c0d0e0f10",
        "0202030405060708090a0b0c0d0e0f10",
        "0302030405060708090a0b0c0d0e0f10",
    ];
    write_runs(&app, &traces).await;
    let (status, body) = send(
        app.clone(),
        get_with_auth("/v1/runs", Some(common::READER_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 3, "{body}");
    let runs = body["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3, "{body}");
    for (run, trace) in runs.iter().zip(traces.iter().rev()) {
        assert_eq!(run["trace_id"], *trace, "{body}");
    }
    // Each element is the single-run read's shape. The first element is
    // the newest write, the last trace in the list.
    let newest = traces[2];
    assert_eq!(runs[0]["trace_id"], newest, "{body}");
    assert_eq!(runs[0]["task_outcome"], "success", "{body}");
    assert_eq!(runs[0]["run_id"], format!("run-{newest}"), "{body}");
    let (status, single) = send(
        app.clone(),
        get_with_auth(&format!("/v1/runs/{newest}"), Some(common::READER_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{single}");
    assert_eq!(runs[0], single, "the list element and the read agree");
}

#[tokio::test]
async fn the_list_route_answers_newest_first() {
    let app = super::common::app_with_reader();
    let first = "0102030405060708090a0b0c0d0e0f10";
    let last = "ff02030405060708090a0b0c0d0e0f10";
    write_runs(&app, &[first, last]).await;
    let (status, body) = send(
        app.clone(),
        get_with_auth("/v1/runs", Some(common::READER_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = body["runs"].as_array().unwrap();
    assert_eq!(
        runs[0]["trace_id"], last,
        "the last write comes first: {body}"
    );
    assert_eq!(runs[1]["trace_id"], first, "{body}");
}

#[tokio::test]
async fn the_list_route_clamps_its_limit() {
    let app = super::common::app_with_reader();
    let traces = [
        "0102030405060708090a0b0c0d0e0f10",
        "0202030405060708090a0b0c0d0e0f10",
        "0302030405060708090a0b0c0d0e0f10",
    ];
    write_runs(&app, &traces).await;
    // Zero and one clamp up to one; a value past the cap clamps down but
    // returns only what the graph holds.
    for (name, limit, want) in [
        ("absent", None, 3),
        ("zero", Some("0"), 1),
        ("one", Some("1"), 1),
        ("past the cap", Some("999999"), 3),
    ] {
        let suffix = limit
            .map(|value| format!("?limit={value}"))
            .unwrap_or_default();
        let (status, body) = send(
            app.clone(),
            get_with_auth(&format!("/v1/runs{suffix}"), Some(common::READER_TOKEN)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{name}: {body}");
        assert_eq!(body["count"], want, "{name}: {body}");
    }
    assert_eq!(lattice_shell::http::DEFAULT_RUNS_LIMIT, 50);
    assert_eq!(lattice_shell::http::MAX_RUNS_LIMIT, 500);
}

#[tokio::test]
async fn an_unparseable_list_limit_is_a_bad_request() {
    let app = super::common::app_with_reader();
    let (status, body) = send(
        app.clone(),
        get_with_auth("/v1/runs?limit=soon", Some(common::READER_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "bad_request", "{body}");
}

#[tokio::test]
async fn the_list_route_takes_the_reader_token_and_refuses_a_writer() {
    let app = super::common::app_with_reader();
    write_runs(&app, &["0102030405060708090a0b0c0d0e0f10"]).await;
    // The writer token is refused on the read route.
    let (status, body) = send(app.clone(), get_with_auth("/v1/runs", Some(common::TOKEN))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized", "{body}");
    // So is no token at all.
    let (status, body) = send(app.clone(), get_with_auth("/v1/runs", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized", "{body}");
    // The reader token reads.
    let (status, body) = send(
        app.clone(),
        get_with_auth("/v1/runs", Some(common::READER_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1, "{body}");
}

#[tokio::test]
async fn the_similar_route_reads_nearest_runs() {
    let app = super::common::app_with_reader();
    // Write the query's run and a near neighbour, each with a vector, so the
    // hybrid search has something to fuse.
    let export = |trace: &str, error: &str| {
        format!(
            r#"{{"resourceSpans":[{{"resource":{{"attributes":[{{"key":"service.name","value":{{"stringValue":"crush"}}}}]}},"scopeSpans":[{{"spans":[
                {{"traceId":"{trace}","spanId":"0102030405060708","name":"agent.run","startTimeUnixNano":"100","endTimeUnixNano":"900"}},
                {{"traceId":"{trace}","spanId":"1112131415161718","parentSpanId":"0102030405060708","name":"tool.call","startTimeUnixNano":"110","endTimeUnixNano":"150","attributes":[{{"key":"error.type","value":{{"stringValue":"{error}"}}}}]}}
            ]}}]}}]}}"#
        )
    };
    const QUERY: &str = "0102030405060708090a0b0c0d0e0f10";
    const NEAR: &str = "ff02030405060708090a0b0c0d0e0f10";
    for (trace, error) in [(QUERY, "timeout"), (NEAR, "timeout")] {
        let decoded = lattice_shell::otel::decode(export(trace, error).as_bytes()).unwrap();
        for grouped in lattice_shell::otel::group(&decoded, &Default::default()) {
            app.store.write_trace(&grouped, None).unwrap();
        }
    }
    app.store
        .query(
            "MATCH (r:Run {trace_id: '0102030405060708090a0b0c0d0e0f10'}) \
             CALL db.create.setNodeVectorProperty(r, 'embedding', [1.0, 0.0, 0.0]) RETURN count(r)",
        )
        .unwrap();
    app.store
        .query(
            "MATCH (r:Run {trace_id: 'ff02030405060708090a0b0c0d0e0f10'}) \
             CALL db.create.setNodeVectorProperty(r, 'embedding', [0.9, 0.1, 0.0]) RETURN count(r)",
        )
        .unwrap();
    let (status, body) = send(
        app.clone(),
        get_with_auth(
            &format!("/v1/runs/{QUERY}/similar"),
            Some(common::READER_TOKEN),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = body["runs"].as_array().unwrap();
    assert!(!runs.is_empty(), "{body}");
    assert_eq!(runs[0]["trace_id"], QUERY, "{body}");
    // An unknown trace is a refusal, not an empty list.
    let (status, body) = send(
        app.clone(),
        get_with_auth(
            "/v1/runs/ffffffffffffffffffffffffffffffff/similar",
            Some(common::READER_TOKEN),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
}

#[tokio::test]
async fn the_spans_route_reads_a_trace_in_start_order() {
    let app = super::common::app_with_reader();
    // A three-span trace: the child starts before the middle span ends and
    // carries an error type, so both ordering and the error flag are
    // exercised by one export.
    let export = r#"{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"crush"}}]},"scopeSpans":[{"spans":[
        {"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","name":"agent.run","startTimeUnixNano":"100","endTimeUnixNano":"900","attributes":[{"key":"lattice.eval.task_outcome","value":{"stringValue":"success"}}]},
        {"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"1112131415161718","parentSpanId":"0102030405060708","name":"tool.call","startTimeUnixNano":"110","endTimeUnixNano":"150","attributes":[{"key":"error.type","value":{"stringValue":"TimeoutError"}}]},
        {"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"2122232425262728","parentSpanId":"1112131415161718","name":"tool.inner","startTimeUnixNano":"120","endTimeUnixNano":"140"}
    ]}]}]}"#;
    let (status, body) = send(app.clone(), post("/v1/traces", export.as_bytes().to_vec())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let trace = "0102030405060708090a0b0c0d0e0f10";
    let (status, body) = send(
        app.clone(),
        get_with_auth(
            &format!("/v1/runs/{trace}/spans"),
            Some(common::READER_TOKEN),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["trace_id"], trace, "{body}");
    let spans = body["spans"].as_array().unwrap();
    assert_eq!(spans.len(), 3, "{body}");
    // Start order, earliest first, regardless of the order they arrived in.
    let starts: Vec<&str> = spans
        .iter()
        .map(|span| span["start_ns"].as_str().unwrap())
        .collect();
    assert_eq!(starts, ["100", "110", "120"], "{body}");
    // Parent linkage follows the same order.
    assert_eq!(spans[0]["span_id"], "0102030405060708", "{body}");
    assert_eq!(spans[0]["parent_span_id"], "", "{body}");
    assert_eq!(spans[1]["span_id"], "1112131415161718", "{body}");
    assert_eq!(spans[1]["parent_span_id"], "0102030405060708", "{body}");
    assert_eq!(spans[2]["span_id"], "2122232425262728", "{body}");
    assert_eq!(spans[2]["parent_span_id"], "1112131415161718", "{body}");
    // The error flag is a JSON bool, true only on the span with an error type.
    assert_eq!(spans[0]["telemetry_error"], false, "{body}");
    assert_eq!(spans[1]["telemetry_error"], true, "{body}");
    assert_eq!(spans[2]["telemetry_error"], false, "{body}");
    // The timestamps are decimal strings, exactly as stored.
    assert_eq!(spans[1]["end_ns"], "150", "{body}");
}

#[tokio::test]
async fn an_unknown_trace_has_no_spans_route_answer() {
    let app = super::common::app_with_reader();
    let (status, body) = send(
        app,
        get_with_auth(
            "/v1/runs/ffffffffffffffffffffffffffffffff/spans",
            Some(common::READER_TOKEN),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
}

#[tokio::test]
async fn the_spans_route_takes_the_reader_and_refuses_a_writer_token() {
    let app = super::common::app_with_reader();
    let trace = "0102030405060708090a0b0c0d0e0f10";
    send(app.clone(), post("/v1/traces", common::export("success"))).await;
    let path = format!("/v1/runs/{trace}/spans");
    // The writer token is refused on the read route.
    let (status, body) = send(app.clone(), get_with_auth(&path, Some(common::TOKEN))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized", "{body}");
    // No token is refused.
    let (status, body) = send(app.clone(), get_with_auth(&path, None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized", "{body}");
}

#[tokio::test]
async fn a_run_without_spans_yet_answers_an_empty_span_list() {
    let app = super::common::app_with_reader();
    // A run can exist before its first span lands; seed one directly.
    app.store
        .query("CREATE (r:Run {trace_id: 'aabbccdd00112233'}) RETURN count(r)")
        .unwrap();
    let (status, body) = send(
        app,
        get_with_auth(
            "/v1/runs/aabbccdd00112233/spans",
            Some(common::READER_TOKEN),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["trace_id"], "aabbccdd00112233", "{body}");
    assert_eq!(body["spans"].as_array().unwrap().len(), 0, "{body}");
}
