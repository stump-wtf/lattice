//! The ingest proof: an export decoded, grouped, projected, and read back
//! with openCypher after a restart, plus the server through a real socket.
//!
//! @joestump 12/29/2026 - The socket client presents the test writer token,
//!   and a refused request is answered before its body is sent.
//!
//! @joestump-agent 12/30/2026 - Added with issue #7: the run indexes and
//!   the embedding wiring. The schema carries them, a restart keeps them, a
//!   search after writes finds the run, a scripted endpoint stores vectors
//!   and a dead one keeps the run.
//!
//! @joestump 01/01/2027 - Added with issue #27: a recorded Claude Code
//!   export checked in under `tests/fixtures`, posted over a real socket
//!   under `strip`, with the Run's facts, the absent sentinels and the
//!   hybrid score all asserted.
use axum::http::StatusCode;
use lattice_shell::config::Config;
use lattice_shell::otel::{self, Trace};
use lattice_shell::store::Store;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lattice-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn an_export_is_decoded_grouped_and_marked() {
    let body = super::common::export("success");
    let decoded = otel::decode(&body).unwrap();
    assert_eq!(decoded.spans.len(), 2);
    let config = Config::default();
    let traces: Vec<Trace> = otel::group(&decoded, &config.eval);
    assert_eq!(traces.len(), 1);
    let trace = &traces[0];
    assert_eq!(trace.agent.as_deref(), Some("crush"));
    assert_eq!(trace.run.as_deref(), Some("run-1"));
    assert_eq!(
        trace.outcome,
        lattice_decision_core::outcome::TaskResult::Success
    );

    let observed = otel::observe(trace);
    assert_eq!(observed.len(), 2);
    let outcome = lattice_decision_core::outcome::derive(&observed, trace.outcome);
    assert!(outcome.telemetry_error, "the tool span carries error.type");
    assert_eq!(
        outcome.task,
        lattice_decision_core::outcome::TaskResult::Success
    );
}

#[test]
fn an_unmarked_trace_is_unknown_not_failed() {
    let body = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","name":"agent.run","startTimeUnixNano":"1","endTimeUnixNano":"2"}]}]}]}"#;
    let decoded = otel::decode(body.as_bytes()).unwrap();
    let traces = otel::group(&decoded, &Config::default().eval);
    assert_eq!(
        traces[0].outcome,
        lattice_decision_core::outcome::TaskResult::Unknown
    );
    assert_eq!(
        otel::task_result("bananas"),
        lattice_decision_core::outcome::TaskResult::Unknown
    );
}

/// An export of one span whose only attribute is `key`, set to `value`.
fn export_with_attribute(key: &str, value: serde_json::Value) -> Vec<u8> {
    serde_json::json!({
        "resourceSpans": [{"scopeSpans": [{"spans": [{
            "traceId": "0102030405060708090a0b0c0d0e0f10",
            "spanId": "0102030405060708",
            "name": "agent.run",
            "startTimeUnixNano": "1",
            "endTimeUnixNano": "2",
            "attributes": [{"key": key, "value": value}],
        }]}]}],
    })
    .to_string()
    .into_bytes()
}

/// The value of `key` on the trace's first span, read back as text, or
/// `None` when the decoder dropped it.
fn attribute_text(value: serde_json::Value) -> Option<String> {
    let decoded = otel::decode(&export_with_attribute("k", value)).unwrap();
    let traces = otel::group(&decoded, &Config::default().eval);
    assert_eq!(traces.len(), 1);
    traces[0].spans[0]
        .attributes
        .as_ref()?
        .first()?
        .value
        .as_ref()?
        .text()
}

#[test]
fn every_scalar_attribute_type_is_read_as_text() {
    use serde_json::json;
    let got = [
        attribute_text(json!({"stringValue": "gpt"})),
        attribute_text(json!({"boolValue": true})),
        attribute_text(json!({"intValue": 42})),
        attribute_text(json!({"intValue": "42"})),
        attribute_text(json!({"doubleValue": 1.5})),
        attribute_text(json!({"arrayValue": {"values": []}})),
        attribute_text(json!({})),
    ];
    let want = [
        Some("gpt".to_string()),
        Some("true".to_string()),
        Some("42".to_string()),
        Some("42".to_string()),
        Some("1.5".to_string()),
        Some("[]".to_string()),
        None,
    ];
    assert_eq!(got, want);
}

#[test]
fn a_double_in_proto3_string_form_is_not_a_malformed_export() {
    use serde_json::json;
    for (wire, text) in [
        (json!("NaN"), "NaN"),
        (json!("Infinity"), "inf"),
        (json!("-Infinity"), "-inf"),
    ] {
        assert_eq!(
            attribute_text(json!({"doubleValue": wire})).as_deref(),
            Some(text),
            "a double sent as {wire}"
        );
    }
}

#[test]
fn a_double_sent_as_a_decimal_string_is_read() {
    use serde_json::json;
    // proto3 JSON lets a double arrive as a string holding the number.
    for (wire, text) in [
        (json!("1.5"), "1.5"),
        (json!("-0.25"), "-0.25"),
        (json!("1e3"), "1000"),
        (json!("7"), "7"),
    ] {
        assert_eq!(
            attribute_text(json!({"doubleValue": wire})).as_deref(),
            Some(text),
            "a double sent as {wire}"
        );
    }
}

#[test]
fn a_double_string_that_is_not_a_number_is_a_malformed_export() {
    use serde_json::json;
    // Only the three proto3 spellings name a special value: Rust's own
    // `inf` and `nan` are not on the wire.
    for wire in ["fast", "", "inf", "nan", "infinity", "+Infinity", " 1.5"] {
        let body = export_with_attribute("k", json!({"doubleValue": wire}));
        assert!(
            otel::decode(&body).is_err(),
            "a double sent as {wire:?} is refused"
        );
    }
}

#[test]
fn an_array_attribute_is_read_as_json() {
    let got = attribute_text(serde_json::json!({
        "arrayValue": {"values": [
            {"stringValue": "gpt"},
            {"intValue": "7"},
            {"boolValue": false},
            {"doubleValue": 0.25},
            {"arrayValue": {"values": [{"stringValue": "nested"}]}},
            {},
        ]}
    }));
    assert_eq!(
        got.as_deref(),
        Some(r#"["gpt",7,false,0.25,["nested"],null]"#)
    );
}

/// An export as an SDK writes it, with array attributes: a top-level
/// array, an array holding an array, and an empty array.
fn export_with_arrays() -> &'static str {
    r#"{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"crush"}}]},"scopeSpans":[{"scope":{"name":"gen_ai"},"spans":[{"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","name":"chat gpt-5","kind":1,"startTimeUnixNano":"1","endTimeUnixNano":"2","attributes":[{"key":"gen_ai.request.model","value":{"stringValue":"gpt-5"}},{"key":"gen_ai.input.messages","value":{"arrayValue":{"values":[{"stringValue":"hello"},{"arrayValue":{"values":[{"stringValue":"nested"},{"boolValue":true}]}},{"arrayValue":{"values":[]}}]}}},{"key":"gen_ai.usage.total_tokens","value":{"intValue":1234}}]}]}]}]}"#
}

#[test]
fn an_export_from_an_sdk_with_arrays_is_accepted() {
    let body = export_with_arrays();
    let decoded = otel::decode(body.as_bytes())
        .unwrap_or_else(|error| panic!("an export with arrays is not malformed: {error:?}"));
    let traces = otel::group(&decoded, &Config::default().eval);
    assert_eq!(traces.len(), 1);
    let texts: Vec<_> = traces[0].spans[0]
        .attributes
        .iter()
        .flatten()
        .map(|entry| entry.value.as_ref().and_then(|value| value.text()))
        .collect();
    assert_eq!(
        texts,
        [
            Some("gpt-5".to_string()),
            Some(r#"["hello",["nested",true],[]]"#.to_string()),
            Some("1234".to_string()),
        ]
    );
}

#[test]
fn a_marker_is_read_from_a_string_or_an_integer() {
    use serde_json::json;
    let mut config = Config::default();
    config.eval.agent_attribute = "k".to_string();
    for (value, want) in [
        (json!({"stringValue": "crush"}), "crush"),
        (json!({"intValue": "42"}), "42"),
    ] {
        let decoded = otel::decode(&export_with_attribute("k", value.clone())).unwrap();
        let traces = otel::group(&decoded, &config.eval);
        assert_eq!(traces[0].agent.as_deref(), Some(want), "from {value}");
    }
}

#[test]
fn a_marker_that_carries_content_is_not_an_id() {
    use serde_json::json;
    let mut config = Config::default();
    config.eval.agent_attribute = "k".to_string();
    config.eval.run_attribute = "k".to_string();
    for value in [
        json!({"boolValue": true}),
        json!({"doubleValue": 7.0}),
        json!({"arrayValue": {"values": [{"stringValue": "crush"}]}}),
        json!({"arrayValue": {"values": []}}),
        json!({}),
    ] {
        let decoded = otel::decode(&export_with_attribute("k", value.clone())).unwrap();
        let traces = otel::group(&decoded, &config.eval);
        assert_eq!(traces[0].agent, None, "{value} is not an agent id");
        assert_eq!(traces[0].run, None, "{value} is not a run id");
    }
}

#[test]
fn an_error_type_must_be_a_non_empty_string() {
    use serde_json::json;
    for (value, is_error) in [
        (json!({"stringValue": "timeout"}), true),
        (json!({"stringValue": ""}), false),
        (json!({"boolValue": false}), false),
        (json!({"intValue": 0}), false),
        (
            json!({"arrayValue": {"values": [{"stringValue": "timeout"}]}}),
            false,
        ),
    ] {
        let decoded = otel::decode(&export_with_attribute("error.type", value.clone())).unwrap();
        assert_eq!(
            otel::telemetry_error(&decoded.spans[0]),
            is_error,
            "error.type of {value}"
        );
    }
}

#[test]
fn an_int_token_count_is_observed() {
    use serde_json::json;
    for value in [
        json!({"intValue": "1234"}),
        json!({"stringValue": "1234"}),
        json!({"doubleValue": 1234.0}),
        json!({"intValue": 1234}),
    ] {
        let decoded = otel::decode(&export_with_attribute(
            "gen_ai.usage.total_tokens",
            value.clone(),
        ))
        .unwrap();
        let traces = otel::group(&decoded, &Config::default().eval);
        let observed = otel::observe(&traces[0]);
        assert_eq!(observed[0].tokens, Some(1234), "tokens from {value}");
    }
}

#[test]
fn a_marker_that_is_not_a_string_is_not_an_outcome() {
    use serde_json::json;
    for value in [
        json!({"boolValue": true}),
        json!({"intValue": "2"}),
        json!({"doubleValue": 1.0}),
        json!({"arrayValue": {"values": [{"stringValue": "success"}]}}),
    ] {
        let decoded = otel::decode(&export_with_attribute(
            "lattice.eval.task_outcome",
            value.clone(),
        ))
        .unwrap();
        let traces = otel::group(&decoded, &Config::default().eval);
        assert_eq!(
            traces[0].outcome,
            lattice_decision_core::outcome::TaskResult::Unknown,
            "a {value} marker is not evidence of a failure"
        );
    }
}

#[test]
fn an_export_lands_in_the_graph_and_survives_a_restart() {
    let dir = temp_dir("durable");
    let store = Store::open(Some(&dir)).unwrap();
    let body = super::common::export("success");
    let decoded = otel::decode(&body).unwrap();
    let traces = otel::group(&decoded, &Config::default().eval);
    let writes = store.write_trace(&traces[0], None).unwrap();
    assert_eq!(writes.written, 4, "an agent, a run and two spans");
    store.close().unwrap();

    let store = Store::open(Some(&dir)).unwrap();
    let rows = store
        .query(
            "MATCH (a:Agent)-[:TRIGGERED]->(r:Run)-[:CONTAINS]->(s:Span)
             WHERE r.trace_id = '0102030405060708090a0b0c0d0e0f10'
             RETURN a.agent_id, r.run_id, r.task_outcome, count(s)",
        )
        .unwrap();
    store.close().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row[0], "crush");
    assert_eq!(row[1], "run-1");
    assert_eq!(row[2], "success");
    assert_eq!(row[3], "2");
}

#[test]
fn an_evaluation_cites_only_its_own_spans() {
    use lattice_decision_core::evaluation::{Judge, Score};
    use lattice_shell::eval;
    let judge = Judge::Deterministic {
        rubric: 1,
        version: 1,
    };
    let one = Score::new(1.0).unwrap();
    assert!(eval::build_evaluation(judge, 1, Some(one), vec![0, 1], "ok".into(), 2).is_ok());
    assert!(eval::build_evaluation(judge, 1, Some(one), vec![2], "bad".into(), 2).is_err());
    assert!(
        Score::new(1.5).is_none(),
        "the score gate refuses out of range"
    );
    assert!(Score::new(f64::NAN).is_none(), "and NaN");
}

#[tokio::test]
async fn the_server_accepts_over_a_real_socket() {
    let server = super::common::start().await;
    let client = reqwest_free_post(server.addr, &super::common::export("success")).await;
    assert_eq!(client, StatusCode::OK);
    server.stop().await;
}

/// A minimal client on tokio's TcpStream, so the test needs no HTTP client
/// crate: one request, read the status line.
async fn reqwest_free_post(addr: std::net::SocketAddr, body: &[u8]) -> StatusCode {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST /v1/traces HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\nauthorization: Bearer {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        super::common::TOKEN,
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
    let mut response = Vec::new();
    super::common::with_deadline(stream.read_to_end(&mut response))
        .await
        .unwrap();
    let text = String::from_utf8(response).unwrap();
    text.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[tokio::test]
async fn a_refused_request_is_answered_before_its_body_is_sent() {
    for auth in [None, Some("not-the-token")] {
        let server = super::common::start().await;
        let mut stream = tokio::net::TcpStream::connect(server.addr).await.unwrap();
        let mut head = format!(
            "POST /v1/traces HTTP/1.1\r\nhost: {}\r\ncontent-type: application/json\r\ncontent-length: 1024\r\nconnection: close\r\n",
            server.addr
        );
        if let Some(token) = auth {
            head.push_str(&format!("authorization: Bearer {token}\r\n"));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).await.unwrap();
        // No body is written. If the receiver reads it before refusing, this
        // read waits until the request timeout instead of answering 401.
        let mut response = Vec::new();
        super::common::with_deadline(stream.read_to_end(&mut response))
            .await
            .unwrap();
        let text = String::from_utf8(response).unwrap();
        let status: u16 = text.split_whitespace().nth(1).unwrap().parse().unwrap();
        assert_eq!(status, 401, "{auth:?}: {text}");
        server.stop().await;
    }
}

#[tokio::test]
async fn a_client_that_stalls_in_its_headers_is_cut_off() {
    let server = super::common::start().await;
    let mut stream = tokio::net::TcpStream::connect(server.addr).await.unwrap();
    stream
        .write_all(b"POST /v1/traces HTTP/1.1\r\nhost: x\r\n")
        .await
        .unwrap();
    let closed = tokio::time::timeout(
        lattice_shell::http::HEADER_TIMEOUT + std::time::Duration::from_secs(2),
        async {
            let mut byte = [0u8; 1];
            let mut stream2 = stream;
            loop {
                match stream2.read(&mut byte).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        },
    )
    .await;
    assert!(closed.is_ok(), "the header timeout must end the connection");
    server.stop().await;
}

#[tokio::test]
async fn an_open_connection_does_not_hold_up_shutdown() {
    let server = super::common::start().await;
    let mut stream = tokio::net::TcpStream::connect(server.addr).await.unwrap();
    stream
        .write_all(b"POST /v1/traces HTTP/1.1\r\nhost: x\r\n")
        .await
        .unwrap();
    let started = std::time::Instant::now();
    server.stop().await;
    assert!(
        started.elapsed() < lattice_shell::http::DRAIN + std::time::Duration::from_secs(2),
        "shutdown waited for a stalled connection"
    );
}

const TRACE: &str = "0102030405060708090a0b0c0d0e0f10";

/// One span of `TRACE`, with its attributes as OTLP/JSON.
fn span(id: &str, attributes: &str) -> String {
    format!(r#"{{"traceId":"{TRACE}","spanId":"{id}","attributes":[{attributes}]}}"#)
}

fn text(key: &str, value: &str) -> String {
    format!(r#"{{"key":"{key}","value":{{"stringValue":"{value}"}}}}"#)
}

/// Decodes one export of the given spans and writes it.
fn ingest(store: &Store, spans: &[String]) {
    let body = format!(
        r#"{{"resourceSpans":[{{"scopeSpans":[{{"spans":[{}]}}]}}]}}"#,
        spans.join(",")
    );
    let decoded = otel::decode(body.as_bytes()).unwrap();
    for trace in otel::group(&decoded, &Config::default().eval) {
        store.write_trace(&trace, None).unwrap();
    }
}

#[test]
fn a_trace_split_over_exports_keeps_its_markers_and_its_error() {
    // Children end first, so the root and its markers arrive last; then a
    // late span with no marker must not undo them.
    let store = Store::open(None).unwrap();
    ingest(
        &store,
        &[span("1112131415161718", &text("error.type", "Timeout"))],
    );
    let root = [
        text("lattice.eval.agent", "crush"),
        text("lattice.eval.task_outcome", "success"),
    ];
    ingest(&store, &[span("0102030405060708", &root.join(","))]);
    ingest(&store, &[span("2112131415161718", "")]);
    let runs = store
        .query("MATCH (r:Run) RETURN r.task_outcome, r.telemetry_error")
        .unwrap();
    assert_eq!(runs, [["success", "true"]], "a recovered retry (REQ-001)");
    let agents = store.query("MATCH (a:Agent) RETURN a.agent_id").unwrap();
    assert_eq!(agents, [["crush"]], "no nameless agent");
    let spans = store
        .query("MATCH (s:Span) RETURN s.telemetry_error, s.ordinal ORDER BY s.ordinal")
        .unwrap();
    assert_eq!(spans, [["true", "0"], ["false", "1"], ["false", "2"]]);
}

#[test]
fn an_integer_may_be_a_string_or_a_number() {
    let count =
        |key: &str, value: &str| format!(r#"{{"key":"{key}","value":{{"intValue":{value}}}}}"#);
    // name, attributes, tokens
    let cases = [
        (
            "a string",
            count("gen_ai.usage.total_tokens", "\"42\""),
            Some(42),
        ),
        (
            "a number",
            count("gen_ai.usage.total_tokens", "42"),
            Some(42),
        ),
        (
            "input and output",
            [
                count("gen_ai.usage.input_tokens", "40"),
                count("gen_ai.usage.output_tokens", "2"),
            ]
            .join(","),
            Some(42),
        ),
        ("not reported", String::new(), None),
    ];
    for (name, attributes, want) in cases {
        let body = format!(
            r#"{{"resourceSpans":[{{"scopeSpans":[{{"spans":[{}]}}]}}]}}"#,
            span("0102030405060708", &attributes)
        );
        let decoded = otel::decode(body.as_bytes()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(otel::tokens(&decoded.spans[0]), want, "{name}");
    }
    let store = Store::open(None).unwrap();
    ingest(&store, &[span("0102030405060708", "")]);
    let absent = store
        .query("MATCH (s:Span) WHERE s.tokens IS NULL RETURN count(s)")
        .unwrap();
    assert_eq!(absent, [["1"]], "absent tokens are not zero tokens");
}

#[test]
fn each_trace_is_credited_to_its_own_resource() {
    let resource = |agent: &str, trace: &str| {
        format!(
            r#"{{"resource":{{"attributes":[{}]}},"scopeSpans":[{{"spans":[{{"traceId":"{trace}","spanId":"0102030405060708"}}]}}]}}"#,
            text("lattice.eval.agent", agent)
        )
    };
    let body = format!(
        r#"{{"resourceSpans":[{},{}]}}"#,
        resource("a", TRACE),
        resource("b", "ff02030405060708090a0b0c0d0e0f10")
    );
    let decoded = otel::decode(body.as_bytes()).unwrap();
    let traces = otel::group(&decoded, &Config::default().eval);
    let agents: Vec<_> = traces.iter().map(|t| t.agent.as_deref()).collect();
    assert_eq!(agents, [Some("a"), Some("b")]);
}

#[test]
fn a_signed_byte_is_not_hex() {
    assert!(otel::parse_span_id("+f+f+f+f+f+f+f+f").is_none());
}

#[test]
fn an_evaluation_is_linked_to_the_spans_it_cites_once() {
    use lattice_decision_core::evaluation::{Judge, Score};
    use lattice_shell::eval;
    let store = Store::open(None).unwrap();
    ingest(
        &store,
        &[span("0102030405060708", ""), span("1112131415161718", "")],
    );
    let judge = Judge::Deterministic {
        rubric: 1,
        version: 1,
    };
    let verdict =
        eval::build_evaluation(judge, 1, Score::new(1.0), vec![1], "ok".into(), 2).unwrap();
    eval::persist_evaluation(&store, &verdict, TRACE).unwrap();
    eval::persist_evaluation(&store, &verdict, TRACE).expect("the same verdict again");
    let cited = store
        .query("MATCH (:Evaluation)-[:CITES]->(s:Span) RETURN s.span_id")
        .unwrap();
    assert_eq!(cited, [["1112131415161718"]]);

    let abstained = eval::build_evaluation(judge, 1, None, vec![], "abstained".into(), 2).unwrap();
    eval::persist_evaluation(&store, &abstained, TRACE).unwrap();
    let unscored = store
        .query("MATCH (e:Evaluation) WHERE e.score IS NULL RETURN e.rationale")
        .unwrap();
    assert_eq!(unscored, [["abstained"]], "an abstention is not a zero");
}

/// @joestump 12/28/2026 - An export posted with every content key, on the
///   span as a string, an integer and an array, and on the resource as a
///   string. Each value is unique to its key.
/// @joestump 12/29/2026 - The same export now covers both policies: kept
///   message values are stored as JSON, stripped values are absent, and
///   secrets are absent under either policy.
fn export_with_content() -> Vec<u8> {
    use serde_json::json;
    let text = |key: &str, form: usize| {
        if otel::is_secret_key(key) {
            format!("SECRET-{form}-{key}")
        } else {
            format!("CONTENT-{form}-{key}")
        }
    };
    let value = |key: &str, form: usize| match form {
        0 => json!({"stringValue": text(key, form)}),
        1 => json!({"intValue": format!("9{}{}7", form, key.len())}),
        _ => json!({"arrayValue": {"values": [
            {"stringValue": text(key, form)},
            {"intValue": "9191919191919191919"},
        ]}}),
    };
    let mut spans = Vec::new();
    for form in 0..3 {
        let mut attributes: Vec<serde_json::Value> = policy_keys()
            .iter()
            .map(|key| json!({"key": key, "value": value(key, form)}))
            .collect();
        if form == 0 {
            attributes.push(json!({
                "key": "lattice.eval.task_outcome",
                "value": {"stringValue": "success"},
            }));
        }
        spans.push(json!({
            "traceId": "0102030405060708090a0b0c0d0e0f10",
            "spanId": format!("{form:016x}"),
            "parentSpanId": "ffffffffffffffff",
            "name": "agent.turn",
            "attributes": attributes,
        }));
    }
    let mut resource: Vec<serde_json::Value> = policy_keys()
        .iter()
        .map(|key| json!({"key": key, "value": {"stringValue": text(key, 9)}}))
        .collect();
    resource.push(json!({"key": "service.name", "value": {"stringValue": "crush"}}));
    json!({"resourceSpans": [{
        "resource": {"attributes": resource},
        "scopeSpans": [{"spans": spans}],
    }]})
    .to_string()
    .into_bytes()
}

fn policy_keys() -> Vec<&'static str> {
    otel::MESSAGE_CONTENT_KEYS
        .iter()
        .copied()
        .chain(otel::SECRET_KEYS.iter().copied())
        .chain([
            "http.request.header.authorization",
            "http.request.headers.cookie",
            "http.response.headers.set-cookie",
        ])
        .collect()
}

fn secret_keys() -> Vec<&'static str> {
    otel::SECRET_KEYS
        .iter()
        .copied()
        .chain([
            "http.request.header.authorization",
            "http.request.headers.cookie",
            "http.response.headers.set-cookie",
        ])
        .collect()
}

async fn post_export(app: lattice_shell::http::App) -> (StatusCode, Store) {
    let store = app.store.clone();
    let response = axum::http::Request::post("/v1/traces")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {}", super::common::TOKEN))
        .body(axum::body::Body::from(export_with_content()))
        .unwrap();
    let response = tower::ServiceExt::oneshot(lattice_shell::http::router(app), response)
        .await
        .unwrap();
    (response.status(), store)
}

#[tokio::test]
async fn keep_stores_message_content_as_json_and_still_strips_secrets() {
    for key in otel::MESSAGE_CONTENT_KEYS {
        assert!(
            otel::is_message_content_key(key),
            "{key} is message content"
        );
        assert!(!otel::is_secret_key(key), "{key} is not a secret");
    }
    for key in secret_keys() {
        assert!(otel::is_secret_key(key), "{key} is a secret");
        assert!(
            !otel::is_message_content_key(key),
            "{key} is not message content"
        );
    }
    for kept in [
        "service.name",
        "lattice.eval.agent",
        "http.request.method",
        "output.tokens",
    ] {
        assert!(!otel::is_content_key(kept), "{kept} is not governed");
    }

    let decoded = otel::decode(&export_with_content()).unwrap();
    for span in &decoded.spans {
        for entry in span.attributes.iter().flatten().chain(span.resource.iter()) {
            if otel::is_secret_key(&entry.key) {
                assert!(entry.value.is_none(), "{} kept a secret", entry.key);
            } else if otel::is_message_content_key(&entry.key) {
                assert!(entry.value.is_some(), "{} lost message content", entry.key);
            }
        }
    }

    let (status, store) = post_export(super::common::app()).await;
    assert_eq!(status, StatusCode::OK);
    let spans = store
        .query("MATCH (s:Span) RETURN s.span_id, s.message_content ORDER BY s.span_id")
        .unwrap();
    assert_eq!(spans.len(), 3);
    for (form, row) in spans.iter().enumerate() {
        let content: serde_json::Value = serde_json::from_str(&row[1]).unwrap();
        for key in otel::MESSAGE_CONTENT_KEYS {
            let want = match form {
                0 => serde_json::json!(format!("CONTENT-0-{key}")),
                1 => serde_json::json!(format!("9{}{}7", form, key.len()).parse::<i64>().unwrap()),
                _ => serde_json::json!([format!("CONTENT-2-{key}"), 9191919191919191919i64,]),
            };
            assert_eq!(content["span"][key], want, "{key} on span {form}");
            assert_eq!(
                content["resource"][key],
                serde_json::json!(format!("CONTENT-9-{key}")),
                "{key} on the resource"
            );
        }
    }
    for (label, count) in [("Span", 3), ("Run", 1)] {
        let rows = store.query(&format!("MATCH (n:{label}) RETURN n")).unwrap();
        assert_eq!(rows.len(), count, "the {label}s written");
        for row in &rows {
            for cell in row {
                assert!(!cell.contains("SECRET-"), "{label} carries a secret");
                assert!(
                    !cell.contains("9191919191919191919") || label == "Span",
                    "{label} carries a secret array"
                );
            }
        }
    }
    let runs = store
        .query("MATCH (r:Run) RETURN r.trace_id, r.task_outcome, count { (r)-[:CONTAINS]->() }")
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0][0], "0102030405060708090a0b0c0d0e0f10");
    assert_eq!(runs[0][1], "success", "the marker beside content survives");
    assert_eq!(runs[0][2], "3");
}

#[tokio::test]
async fn strip_empties_message_values_and_secrets_are_always_emptied() {
    let decoded = otel::decode_with_policy(
        &export_with_content(),
        lattice_shell::config::MessageContent::Strip,
    )
    .unwrap();
    for span in &decoded.spans {
        for entry in span.attributes.iter().flatten().chain(span.resource.iter()) {
            if otel::is_content_key(&entry.key) {
                assert!(entry.value.is_none(), "{} kept a value", entry.key);
            }
        }
    }

    let (status, store) = post_export(super::common::app_with_message_content(
        lattice_shell::config::MessageContent::Strip,
    ))
    .await;
    assert_eq!(status, StatusCode::OK);
    let absent = store
        .query("MATCH (s:Span) WHERE s.message_content IS NULL RETURN count(s)")
        .unwrap();
    assert_eq!(absent, [["3"]], "stripped spans carry no content property");
    for label in ["Span", "Run"] {
        let rows = store.query(&format!("MATCH (n:{label}) RETURN n")).unwrap();
        for row in &rows {
            for cell in row {
                assert!(!cell.contains("SECRET-"), "{label} carries a secret");
                assert!(
                    !cell.contains("CONTENT-"),
                    "{label} carries message content"
                );
                assert!(
                    !cell.contains("9191919191919191919"),
                    "{label} carries an array"
                );
            }
        }
    }
    let runs = store
        .query("MATCH (r:Run) RETURN r.task_outcome, count { (r)-[:CONTAINS]->() }")
        .unwrap();
    assert_eq!(runs, [["success", "3"]], "markers survive the strip");
}

#[test]
fn secrets_are_emptied_even_with_keep() {
    let decoded = otel::decode_with_policy(
        &export_with_content(),
        lattice_shell::config::MessageContent::Keep,
    )
    .unwrap();
    for span in &decoded.spans {
        for entry in span.attributes.iter().flatten().chain(span.resource.iter()) {
            if otel::is_secret_key(&entry.key) {
                assert!(
                    entry.value.is_none(),
                    "{} kept a secret under keep",
                    entry.key
                );
            }
        }
    }
}

/// The keys of the nodes one export writes, exactly. The export carries kept
/// message content and no token count, so `message_content` is present and
/// `tokens` is absent: the tightest allowlist for a content-carrying span.
#[test]
fn every_property_the_store_writes_is_on_the_allowlist() {
    let dir = temp_dir("allowlist");
    let store = Store::open(Some(&dir)).unwrap();
    let decoded = otel::decode(&export_with_content()).unwrap();
    let traces = otel::group(&decoded, &Config::default().eval);
    store.write_trace(&traces[0], Some("test-writer")).unwrap();
    let keys = |label: &'static str| {
        let rows = store
            .query(&format!(
                "MATCH (n:{label}) UNWIND keys(n) AS k RETURN DISTINCT k ORDER BY k"
            ))
            .unwrap();
        rows.iter()
            .map(|row| row[0].clone())
            .collect::<Vec<String>>()
    };
    let span_keys = keys("Span");
    let run_keys = keys("Run");
    store.close().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        span_keys,
        [
            "end_ns",
            "kind",
            "message_content",
            "name",
            "ordinal",
            "parent_span_id",
            "span_id",
            "start_ns",
            "telemetry_error",
            "trace_id",
        ]
    );
    assert_eq!(
        run_keys,
        [
            "created_at",
            "harness",
            "search_text",
            "span_count",
            "span_kinds",
            "task_outcome",
            "telemetry_error",
            "trace_id",
            "writer_name",
        ]
    );
}

/// A harness trace as an agent runtime sends it: a request span, a model
/// span carrying the model and its token usage, and a tool span carrying an
/// error type. One resource, so one harness.
fn harness_export() -> Vec<u8> {
    serde_json::json!({
        "resourceSpans": [{
            "resource": {"attributes": [
                {"key": "service.name", "value": {"stringValue": "crush"}},
                {"key": "lattice.eval.agent", "value": {"stringValue": "crush"}},
            ]},
            "scopeSpans": [{"spans": [
                {
                    "traceId": "0102030405060708090a0b0c0d0e0f10",
                    "spanId": "0102030405060708",
                    "name": "request",
                    "kind": 2,
                    "startTimeUnixNano": "100",
                    "endTimeUnixNano": "900",
                    "attributes": [
                        {"key": "lattice.eval.task_outcome", "value": {"stringValue": "success"}},
                        {"key": "lattice.eval.run_id", "value": {"stringValue": "run-7"}},
                    ],
                },
                {
                    "traceId": "0102030405060708090a0b0c0d0e0f10",
                    "spanId": "1112131415161718",
                    "parentSpanId": "0102030405060708",
                    "name": "chat gpt-5",
                    "kind": 3,
                    "startTimeUnixNano": "120",
                    "endTimeUnixNano": "800",
                    "attributes": [
                        {"key": "gen_ai.request.model", "value": {"stringValue": "gpt-5"}},
                        {"key": "gen_ai.usage.input_tokens", "value": {"intValue": "100"}},
                        {"key": "gen_ai.usage.output_tokens", "value": {"intValue": "25"}},
                        {"key": "gen_ai.usage.total_tokens", "value": {"intValue": "125"}},
                    ],
                },
                {
                    "traceId": "0102030405060708090a0b0c0d0e0f10",
                    "spanId": "2112131415161718",
                    "parentSpanId": "0102030405060708",
                    "name": "tool.call",
                    "kind": 1,
                    "startTimeUnixNano": "110",
                    "endTimeUnixNano": "150",
                    "attributes": [
                        {"key": "error.type", "value": {"stringValue": "TimeoutError"}},
                    ],
                },
            ]}],
        }],
    })
    .to_string()
    .into_bytes()
}

#[test]
fn a_harness_trace_folds_its_spans_into_one_run() {
    let store = Store::open(None).unwrap();
    let decoded = otel::decode(&harness_export()).unwrap();
    let traces = otel::group(&decoded, &Config::default().eval);
    assert_eq!(traces.len(), 1);
    let first = store.write_trace(&traces[0], None).unwrap();
    assert_eq!(first.written, 5, "an agent, a run and three spans");
    let runs = store
        .query(
            "MATCH (r:Run) RETURN r.trace_id, r.model, r.harness, r.task_outcome, r.run_id, \
             r.error_type, r.duration_ns, r.span_count, r.span_kinds, \
             r.tokens_input, r.tokens_output, r.tokens_total",
        )
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0],
        [
            "0102030405060708090a0b0c0d0e0f10",
            "gpt-5",
            "crush",
            "success",
            "run-7",
            "TimeoutError",
            "800",
            "3",
            r#"{"client":1,"internal":1,"server":1}"#,
            "100",
            "25",
            "125",
        ]
    );
    store.close().unwrap();
}

#[test]
fn a_repeat_export_updates_the_run_in_place() {
    let store = Store::open(None).unwrap();
    let decoded = otel::decode(&harness_export()).unwrap();
    let traces = otel::group(&decoded, &Config::default().eval);
    let first = store.write_trace(&traces[0], None).unwrap();
    let again = store.write_trace(&traces[0], None).unwrap();
    assert_eq!(first.written, 5);
    assert_eq!(again.written, 0, "a repeat creates nothing new");
    assert_eq!(again.duplicates, 3, "every span is a duplicate");
    let counts = store.query("MATCH (r:Run) RETURN count(r)").unwrap();
    assert_eq!(counts, [["1"]], "one run, updated in place");
    let facts = store
        .query("MATCH (r:Run) RETURN r.span_count, r.span_kinds, r.tokens_total, r.duration_ns")
        .unwrap();
    assert_eq!(
        facts,
        [["3", r#"{"client":1,"internal":1,"server":1}"#, "125", "800"]]
    );
    store.close().unwrap();
}

#[test]
fn a_split_trace_keeps_the_facts_of_every_export() {
    // The model and tool spans arrive first, the root last; neither export
    // undoes what the other carried.
    let store = Store::open(None).unwrap();
    let export_a = r#"{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"crush"}}]},"scopeSpans":[{"spans":[
        {"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"1112131415161718","name":"chat gpt-5","kind":3,"startTimeUnixNano":"120","endTimeUnixNano":"800","attributes":[
            {"key":"gen_ai.request.model","value":{"stringValue":"gpt-5"}},
            {"key":"gen_ai.usage.input_tokens","value":{"intValue":"100"}},
            {"key":"gen_ai.usage.output_tokens","value":{"intValue":"25"}}
        ]},
        {"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"2112131415161718","parentSpanId":"0102030405060708","name":"tool.call","kind":1,"startTimeUnixNano":"110","endTimeUnixNano":"150","attributes":[
            {"key":"error.type","value":{"stringValue":"TimeoutError"}}
        ]}
    ]}]}]}"#;
    let export_b = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[
        {"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","name":"request","kind":2,"startTimeUnixNano":"100","endTimeUnixNano":"900"}
    ]}]}]}"#;
    for body in [export_a, export_b] {
        let decoded = otel::decode(body.as_bytes()).unwrap();
        for trace in otel::group(&decoded, &Config::default().eval) {
            store.write_trace(&trace, None).unwrap();
        }
    }
    let runs = store
        .query(
            "MATCH (r:Run) RETURN r.model, r.harness, r.error_type, \
             r.tokens_input, r.tokens_output, r.tokens_total, \
             r.duration_ns, r.span_count, r.span_kinds",
        )
        .unwrap();
    assert_eq!(
        runs,
        [[
            "gpt-5",
            "crush",
            "TimeoutError",
            "100",
            "25",
            "125",
            "800",
            "3",
            r#"{"client":1,"internal":1,"server":1}"#,
        ]]
    );
    store.close().unwrap();
}

#[test]
fn the_span_kind_names_cover_the_otlp_values() {
    assert_eq!(otel::span_kind_name(Some("2")), "server");
    assert_eq!(otel::span_kind_name(Some("SPAN_KIND_CLIENT")), "client");
    assert_eq!(otel::span_kind_name(Some("producer")), "producer");
    assert_eq!(otel::span_kind_name(None), "unspecified");
    assert_eq!(otel::span_kind_name(Some("9")), "unspecified");
}

/// The names `SHOW INDEXES` lists, in the order the graph holds them.
fn index_names(store: &Store) -> Vec<String> {
    store
        .query("SHOW INDEXES")
        .unwrap()
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
}

#[test]
fn the_startup_schema_carries_the_run_indexes() {
    let store = Store::open(None).unwrap();
    let names = index_names(&store);
    assert!(names.contains(&"run_embedding".to_string()), "{names:?}");
    assert!(names.contains(&"run_text".to_string()), "{names:?}");
    store.close().unwrap();
}

#[test]
fn the_indexes_survive_a_restart() {
    let dir = temp_dir("indexes-restart");
    let store = Store::open(Some(&dir)).unwrap();
    let decoded = otel::decode(&super::common::export("success")).unwrap();
    let traces = otel::group(&decoded, &Config::default().eval);
    store.write_trace(&traces[0], None).unwrap();
    store.close().unwrap();

    // Reopening applies the schema again on an existing directory; the
    // indexes must still be there and the run still readable.
    let store = Store::open(Some(&dir)).unwrap();
    let names = index_names(&store);
    assert!(names.contains(&"run_embedding".to_string()), "{names:?}");
    assert!(names.contains(&"run_text".to_string()), "{names:?}");
    let runs = store.query("MATCH (r:Run) RETURN count(r)").unwrap();
    assert_eq!(runs, [["1"]]);
    store.close().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_search_after_writes_finds_the_run() {
    let store = Store::open(None).unwrap();
    let export = |trace: &str, error: &str| {
        format!(
            r#"{{"resourceSpans":[{{"resource":{{"attributes":[{{"key":"service.name","value":{{"stringValue":"crush"}}}}]}},"scopeSpans":[{{"spans":[
                {{"traceId":"{trace}","spanId":"0102030405060708","name":"agent.run","startTimeUnixNano":"100","endTimeUnixNano":"900"}},
                {{"traceId":"{trace}","spanId":"1112131415161718","parentSpanId":"0102030405060708","name":"tool.call","startTimeUnixNano":"110","endTimeUnixNano":"150","attributes":[{{"key":"error.type","value":{{"stringValue":"{error}"}}}}]}}
            ]}}]}}]}}"#
        )
    };
    for (trace, error) in [
        ("0102030405060708090a0b0c0d0e0f10", "timeout"),
        ("ff02030405060708090a0b0c0d0e0f10", "quota"),
    ] {
        let decoded = otel::decode(export(trace, error).as_bytes()).unwrap();
        for trace_grouped in otel::group(&decoded, &Config::default().eval) {
            store.write_trace(&trace_grouped, None).unwrap();
        }
    }
    // The fulltext index finds the timed-out run by its error type.
    let found = store
        .query(
            "CALL db.index.fulltext.queryNodes('run_text', 'timeout') YIELD node, score \
             RETURN node.trace_id",
        )
        .unwrap();
    assert_eq!(found, [["0102030405060708090a0b0c0d0e0f10"]]);
    // Vectors are written by the procedure the ingest path uses, and the
    // vector index answers nearest first.
    store
        .query(
            "MATCH (r:Run {trace_id: '0102030405060708090a0b0c0d0e0f10'}) \
             CALL db.create.setNodeVectorProperty(r, 'embedding', [1.0, 0.0, 0.0]) RETURN count(r)",
        )
        .unwrap();
    store
        .query(
            "MATCH (r:Run {trace_id: 'ff02030405060708090a0b0c0d0e0f10'}) \
             CALL db.create.setNodeVectorProperty(r, 'embedding', [0.0, 1.0, 0.0]) RETURN count(r)",
        )
        .unwrap();
    let nearest = store
        .query(
            "CALL db.index.vector.queryNodes('run_embedding', 2, [1.0, 0.0, 0.0]) YIELD node, score \
             RETURN node.trace_id",
        )
        .unwrap();
    assert_eq!(
        nearest,
        [
            ["0102030405060708090a0b0c0d0e0f10"],
            ["ff02030405060708090a0b0c0d0e0f10"],
        ]
    );
    store.close().unwrap();
}

/// A local endpoint that answers every request with one vector, `[1, 2, 3]`,
/// for the single input. Answers what it saw: each request body.
async fn embedding_endpoint() -> (
    String,
    std::sync::Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
) {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    let seen = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let log = std::sync::Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = server.accept().await {
            let log = std::sync::Arc::clone(&log);
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 4096];
                // Read the head, then the body it names.
                let (head_end, length) = loop {
                    if let Some(at) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&bytes[..at]).to_string();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        break (at + 4, length);
                    }
                    let read = match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => read,
                    };
                    bytes.extend_from_slice(&buffer[..read]);
                };
                while bytes.len() < head_end + length {
                    let read = match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => read,
                    };
                    bytes.extend_from_slice(&buffer[..read]);
                }
                let body: serde_json::Value =
                    serde_json::from_slice(&bytes[head_end..]).unwrap_or_default();
                log.lock().await.push(body);
                let text = serde_json::json!({"data": [
                    {"index": 0, "embedding": [1.0, 2.0, 3.0]}
                ]})
                .to_string();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (url, seen)
}

#[tokio::test]
async fn ingest_stores_the_vector_from_a_scripted_endpoint() {
    let (url, seen) = embedding_endpoint().await;
    let app = super::common::app_with_embedding(&url);
    let response = axum::http::Request::post("/v1/traces")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {}", super::common::TOKEN))
        .body(axum::body::Body::from(super::common::export("success")))
        .unwrap();
    let response = tower::ServiceExt::oneshot(lattice_shell::http::router(app.clone()), response)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let seen = seen.lock().await;
    let request = seen.first().unwrap();
    let input = request["input"].as_array().unwrap();
    assert_eq!(input.len(), 1);
    let text = input[0].as_str().unwrap();
    assert!(text.contains("crush"), "{text}");
    assert!(text.contains("agent.run"), "{text}");
    assert!(text.contains("tool.call"), "{text}");
    assert!(text.contains("TimeoutError"), "{text}");
    drop(seen);
    // The run carries its vector: the endpoint's [1, 2, 3] is the nearest.
    let nearest = app
        .store
        .query(
            "CALL db.index.vector.queryNodes('run_embedding', 1, [1.0, 2.0, 3.0]) YIELD node, score \
             RETURN node.trace_id",
        )
        .unwrap();
    assert_eq!(nearest, [["0102030405060708090a0b0c0d0e0f10"]]);
}

#[tokio::test]
async fn ingest_keeps_the_run_when_the_endpoint_is_dead() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    drop(server); // Released: connections to it are refused.
    let app = super::common::app_with_embedding(&url);
    let response = axum::http::Request::post("/v1/traces")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {}", super::common::TOKEN))
        .body(axum::body::Body::from(super::common::export("success")))
        .unwrap();
    let response = tower::ServiceExt::oneshot(lattice_shell::http::router(app.clone()), response)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // The failure is counted, not swallowed: the run is kept vectorless and
    // the count says so, where the health route and the sweep can see it.
    let body = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["failed"], 1, "{body}");
    assert_eq!(body["vectorless"], 1, "{body}");
    assert_eq!(body["embedded"], 0, "{body}");
    let runs = app
        .store
        .query("MATCH (r:Run) RETURN count(r), r.search_text")
        .unwrap();
    assert_eq!(runs, [["1", "crush agent.run tool.call TimeoutError"]]);
    let without = app
        .store
        .query("MATCH (r:Run) WHERE r.embedding IS NULL RETURN count(r)")
        .unwrap();
    assert_eq!(without, [["1"]], "the run is kept without a vector");
}

/// Posts one export through the router and returns the parsed
/// acknowledgement, so the embedding counts can be asserted.
async fn post_export_and_body(app: lattice_shell::http::App) -> serde_json::Value {
    let response = axum::http::Request::post("/v1/traces")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {}", super::common::TOKEN))
        .body(axum::body::Body::from(super::common::export("success")))
        .unwrap();
    let response = tower::ServiceExt::oneshot(lattice_shell::http::router(app), response)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn a_repeat_export_of_an_unchanged_run_costs_no_embedding_call() {
    let (url, seen) = embedding_endpoint().await;
    let app = super::common::app_with_embedding(&url);
    let first = post_export_and_body(app.clone()).await;
    assert_eq!(first["embedded"], 1, "{first}");
    assert_eq!(first["skipped"], 0, "{first}");
    assert_eq!(first["vectorless"], 0, "{first}");
    let second = post_export_and_body(app.clone()).await;
    assert_eq!(second["embedded"], 0, "{second}");
    assert_eq!(second["skipped"], 1, "{second}");
    assert_eq!(second["vectorless"], 0, "{second}");
    // The endpoint saw exactly one input, from the first export: the second
    // was recognised by the hash of an unchanged text and sent nothing.
    let seen = seen.lock().await;
    assert_eq!(seen.len(), 1, "the unchanged run was not re-embedded");
}

#[tokio::test]
async fn the_sweep_retries_a_run_whose_embedding_failed() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = format!("http://{}/v1", server.local_addr().unwrap());
    drop(server); // Released: connections to it are refused.
    // One store, two apps: the first embeds against a dead endpoint and
    // leaves the run vectorless, the second embeds against a live one.
    let store = lattice_shell::store::Store::open(None).unwrap();
    let mut config = lattice_shell::config::Config::default();
    config.auth.writer_tokens = vec![lattice_shell::config::WriterToken {
        name: super::common::WRITER.to_string(),
        value: super::common::TOKEN.to_string(),
    }];
    config.embedding.endpoint = Some(dead);
    config.embedding.model = Some("embed-test".to_string());
    config.embedding.timeout_seconds = 2;
    let app = lattice_shell::http::App::new(config.clone(), store.clone()).unwrap();
    let body = post_export_and_body(app).await;
    assert_eq!(body["failed"], 1, "{body}");
    let (url, seen) = embedding_endpoint().await;
    config.embedding.endpoint = Some(url);
    let live = lattice_shell::http::App::new(config, store).unwrap();
    let sweep = lattice_shell::http::sweep(&live.store, live.embedder().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(sweep.embedded, 1);
    assert_eq!(sweep.skipped, 0);
    assert_eq!(sweep.failed, 0);
    assert_eq!(sweep.vectorless, 0);
    let seen = seen.lock().await;
    assert_eq!(seen.len(), 1, "the sweep retried the failed run once");
    // The retried run now carries its vector.
    let with = live
        .store
        .query("MATCH (r:Run) WHERE r.embedding IS NOT NULL RETURN count(r)")
        .unwrap();
    assert_eq!(with, [["1"]]);
}

#[tokio::test]
async fn the_sweep_skips_a_run_whose_text_is_empty_without_a_call() {
    let (url, seen) = embedding_endpoint().await;
    let app = super::common::app_with_embedding(&url);
    // A run with no text at all: nothing describes it, so no input goes out.
    app.store
        .query(
            "CREATE (r:Run {trace_id: 'aabbccddeeff00112233445566778899', \
             search_text: ''})",
        )
        .unwrap();
    let sweep = lattice_shell::http::sweep(&app.store, app.embedder().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(sweep.embedded, 0);
    assert_eq!(sweep.skipped, 1, "empty text is skipped, not failed");
    let seen = seen.lock().await;
    assert_eq!(seen.len(), 0, "no empty input was sent");
}

#[tokio::test]
async fn the_health_route_counts_the_runs_waiting_for_a_vector() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    drop(server); // Released: connections to it are refused.
    let app = super::common::app_with_embedding(&url);
    let body = post_export_and_body(app.clone()).await;
    assert_eq!(body["vectorless"], 1, "{body}");
    let response = axum::http::Request::get("/healthz")
        .body(axum::body::Body::empty())
        .unwrap();
    let response = tower::ServiceExt::oneshot(lattice_shell::http::router(app), response)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    let health: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(health["status"], "ok", "{health}");
    assert_eq!(health["vectorless_runs"], 1, "{health}");
    assert_eq!(health["embedding"]["configured"], true, "{health}");
}

/// The recorded Claude Code export, checked in under `tests/fixtures`:
/// synthetic but shaped like what Claude Code's OTel instrumentation sends,
/// with unique sentinel strings standing in for content and secrets. Every
/// value is unique to its key, so absence can be asserted by value.
const RECORDED_CLAUDE_CODE_EXPORT: &str = include_str!("../fixtures/claude_code_export.json");

#[test]
fn the_recorded_claude_code_export_is_stripped_key_by_key() {
    use lattice_shell::config::MessageContent;
    let decoded = otel::decode_with_policy(
        RECORDED_CLAUDE_CODE_EXPORT.as_bytes(),
        MessageContent::Strip,
    )
    .unwrap();
    assert_eq!(decoded.spans.len(), 4);
    for span in &decoded.spans {
        for entry in span.attributes.iter().flatten().chain(span.resource.iter()) {
            if otel::is_content_key(&entry.key) {
                assert!(
                    entry.value.is_none(),
                    "{} kept a value under strip",
                    entry.key
                );
            }
        }
    }
    // The keys Claude Code actually carries are governed: the system
    // instructions, the indexed prompt, the tool-call arguments, the HTTP
    // headers on both sides, and the statement.
    for key in [
        "gen_ai.system_instructions",
        "gen_ai.prompt",
        "gen_ai.prompt.0.content",
        "gen_ai.completion",
        "tool.input",
        "tool_input",
        "input.value",
        "user_prompt",
        "new_context",
        "response.model_output",
    ] {
        assert!(
            otel::is_message_content_key(key),
            "{key} is message content"
        );
    }
    for key in [
        "headers",
        "authorization",
        "api_key",
        "api-key",
        "x-api-key",
        "http.request.header.x-api-key",
        "http.response.header.set-cookie",
        "db.statement",
    ] {
        assert!(otel::is_secret_key(key), "{key} is a secret");
    }
    // Facts beside the content survive the strip.
    let facts = [
        ("gen_ai.request.model", "claude-sonnet-4-5"),
        ("gen_ai.usage.total_tokens", "1360"),
        ("error.type", "ToolTimeout"),
    ];
    for (key, want) in facts {
        let entry = decoded
            .spans
            .iter()
            .find_map(|span| {
                span.attributes
                    .iter()
                    .flatten()
                    .find(|entry| entry.key == key)
            })
            .unwrap_or_else(|| panic!("{key} is on no span"));
        assert_eq!(
            entry.value.as_ref().unwrap().text().as_deref(),
            Some(want),
            "{key}"
        );
    }
    // The same export under keep still empties every secret.
    let kept =
        otel::decode_with_policy(RECORDED_CLAUDE_CODE_EXPORT.as_bytes(), MessageContent::Keep)
            .unwrap();
    for span in &kept.spans {
        for entry in span.attributes.iter().flatten().chain(span.resource.iter()) {
            if otel::is_secret_key(&entry.key) {
                assert!(
                    entry.value.is_none(),
                    "{} kept a secret under keep",
                    entry.key
                );
            }
        }
    }
}

#[tokio::test]
async fn the_recorded_claude_code_export_is_ingested_over_a_socket_and_scored() {
    let (url, seen) = embedding_endpoint().await;
    let mut config = Config::default();
    config.auth.writer_tokens = vec![lattice_shell::config::WriterToken {
        name: super::common::WRITER.to_string(),
        value: super::common::TOKEN.to_string(),
    }];
    config.otel.message_content = lattice_shell::config::MessageContent::Strip;
    config.embedding.endpoint = Some(url);
    config.embedding.model = Some("embed-test".to_string());
    config.embedding.timeout_seconds = 2;
    let app = lattice_shell::http::App::new(config, Store::open(None).unwrap()).unwrap();
    let server = super::common::start_with(app.clone()).await;
    let status = reqwest_free_post(server.addr, RECORDED_CLAUDE_CODE_EXPORT.as_bytes()).await;
    assert_eq!(status, StatusCode::OK);
    server.stop().await;

    // The Run describes itself from the recorded spans.
    let runs = app
        .store
        .query(
            "MATCH (r:Run) RETURN r.trace_id, r.model, r.harness, r.task_outcome, r.run_id, \
             r.error_type, r.duration_ns, r.span_count, r.span_kinds, \
             r.tokens_input, r.tokens_output, r.tokens_total, r.search_text, r.writer_name",
        )
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0],
        [
            "feedface0102030405060708090a0b0c",
            "claude-sonnet-4-5",
            "claude-code",
            "success",
            "run-cc-recorded-001",
            "ToolTimeout",
            "182340000",
            "4",
            r#"{"client":1,"internal":3}"#,
            "1042",
            "318",
            "1360",
            "claude-code claude-sonnet-4-5 claude_code.interaction claude_code.llm_request \
             claude_code.tool claude_code.tool.execution ToolTimeout",
            "test-writer",
        ]
    );

    // Stripped spans carry no content property, and no cell anywhere holds a
    // sentinel: the values are gone, not just the keys.
    let absent = app
        .store
        .query("MATCH (s:Span) WHERE s.message_content IS NULL RETURN count(s)")
        .unwrap();
    assert_eq!(absent, [["4"]], "stripped spans carry no content property");
    for label in ["Span", "Run"] {
        let rows = app
            .store
            .query(&format!("MATCH (n:{label}) RETURN n"))
            .unwrap();
        assert!(!rows.is_empty(), "the {label}s were written");
        for row in &rows {
            for cell in row {
                assert!(
                    !cell.contains("SENTINEL"),
                    "{label} carries a sentinel: {cell}"
                );
            }
        }
    }

    // The scripted endpoint saw the run's text and stored its vector.
    let seen = seen.lock().await;
    let request = seen.first().unwrap();
    let text = request["input"][0].as_str().unwrap();
    assert!(text.contains("claude-code"), "{text}");
    assert!(text.contains("claude_code.llm_request"), "{text}");
    assert!(text.contains("ToolTimeout"), "{text}");
    drop(seen);

    // The `similar` score: the graph's own hybrid search answers with a
    // score the run leads, and the score is a number.
    let scored = app
        .store
        .query(
            "MATCH (r:Run {trace_id: 'feedface0102030405060708090a0b0c'}) \
             WITH r.embedding AS vec, coalesce(r.search_text, '') AS text \
             CALL engram.search.hybrid({sources: [ \
                 {name: 'dense', vector: {index: 'run_embedding', query: vec, k: 5}}, \
                 {name: 'lexical', fulltext: {index: 'run_text', query: text, k: 5}} \
             ], limit: 5}) \
             YIELD node, score \
             RETURN node.trace_id, score",
        )
        .unwrap();
    assert_eq!(scored.len(), 1, "{scored:?}");
    assert_eq!(scored[0][0], "feedface0102030405060708090a0b0c");
    let score: f64 = scored[0][1]
        .parse()
        .unwrap_or_else(|e| panic!("score {:?}: {e}", scored[0][1]));
    assert!(score > 0.0, "the hybrid score is positive: {score}");
}
