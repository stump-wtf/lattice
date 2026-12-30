//! OTLP/protobuf through the receiver, checked against the JSON encoding.
//!
//! @joestump 12/29/2026 - Added parity, content policy and refusal tests
//!   for protobuf senders.
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use lattice_shell::config::{Config, MessageContent};
use lattice_shell::otel;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::common::v1::{
    AnyValue, ArrayValue, InstrumentationScope, KeyValue,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span, Status};
use prost::Message;
use serde_json::{Value as JsonValue, json};
use tower::ServiceExt;

const TRACE: &str = "0102030405060708090a0b0c0d0e0f10";
const ROOT: &str = "0102030405060708";
const CHILD: &str = "1112131415161718";

/// The same two-scope, two-span export as `sample_proto`, in JSON wire form.
fn sample_json() -> Vec<u8> {
    json!({
        "resourceSpans": [{
            "resource": {"attributes": [
                {"key": "service.name", "value": {"stringValue": "crush"}},
                {"key": "headers", "value": {"stringValue": "test-secret"}},
            ]},
            "scopeSpans": [{
                "scope": {"name": "agent"},
                "spans": [{
                    "traceId": TRACE, "spanId": ROOT, "name": "agent.run", "kind": 2,
                    "startTimeUnixNano": "100", "endTimeUnixNano": "900",
                    "status": {"code": 0},
                    "attributes": [
                        {"key": "lattice.eval.agent", "value": {"stringValue": "crush"}},
                        {"key": "lattice.eval.run_id", "value": {"intValue": "42"}},
                        {"key": "lattice.eval.task_outcome", "value": {"stringValue": "success"}},
                        {"key": "gen_ai.usage.total_tokens", "value": {"intValue": 1234}},
                        {"key": "gen_ai.request.temperature", "value": {"doubleValue": 0.25}},
                        {"key": "sample.cached", "value": {"boolValue": true}},
                        {"key": "gen_ai.input_messages", "value": {"arrayValue": {"values": [
                            {"stringValue": "hello"},
                            {"intValue": "7"},
                            {"boolValue": false},
                            {"doubleValue": 0.25},
                            {"arrayValue": {"values": [{"stringValue": "nested"}]}},
                            {"arrayValue": {"values": []}},
                        ]}}},
                        {"key": "authorization", "value": {"stringValue": "test-secret"}},
                    ],
                }],
            }, {
                "scope": {"name": "tools"},
                "spans": [{
                    "traceId": TRACE, "spanId": CHILD, "parentSpanId": ROOT,
                    "name": "tool.call", "startTimeUnixNano": "110", "endTimeUnixNano": "150",
                    "status": {"code": 2}, "attributes": [
                        {"key": "error.type", "value": {"stringValue": "TimeoutError"}},
                    ],
                }],
            }],
        }],
    })
    .to_string()
    .into_bytes()
}

fn sample_proto() -> ExportTraceServiceRequest {
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![
                    attribute("service.name", Value::StringValue("crush".into())),
                    attribute("headers", Value::StringValue("test-secret".into())),
                ],
                ..Resource::default()
            }),
            scope_spans: vec![
                ScopeSpans {
                    scope: Some(InstrumentationScope {
                        name: "agent".into(),
                        ..InstrumentationScope::default()
                    }),
                    spans: vec![Span {
                        trace_id: bytes(TRACE),
                        span_id: bytes(ROOT),
                        name: "agent.run".into(),
                        kind: 2,
                        start_time_unix_nano: 100,
                        end_time_unix_nano: 900,
                        status: Some(Status {
                            code: 0,
                            ..Status::default()
                        }),
                        attributes: vec![
                            attribute("lattice.eval.agent", Value::StringValue("crush".into())),
                            attribute("lattice.eval.run_id", Value::IntValue(42)),
                            attribute(
                                "lattice.eval.task_outcome",
                                Value::StringValue("success".into()),
                            ),
                            attribute("gen_ai.usage.total_tokens", Value::IntValue(1234)),
                            attribute("gen_ai.request.temperature", Value::DoubleValue(0.25)),
                            attribute("sample.cached", Value::BoolValue(true)),
                            attribute(
                                "gen_ai.input_messages",
                                Value::ArrayValue(ArrayValue {
                                    values: vec![
                                        any(Value::StringValue("hello".into())),
                                        any(Value::IntValue(7)),
                                        any(Value::BoolValue(false)),
                                        any(Value::DoubleValue(0.25)),
                                        any(Value::ArrayValue(ArrayValue {
                                            values: vec![any(Value::StringValue("nested".into()))],
                                        })),
                                        any(Value::ArrayValue(ArrayValue::default())),
                                    ],
                                }),
                            ),
                            attribute("authorization", Value::StringValue("test-secret".into())),
                        ],
                        ..Span::default()
                    }],
                    ..ScopeSpans::default()
                },
                ScopeSpans {
                    scope: Some(InstrumentationScope {
                        name: "tools".into(),
                        ..InstrumentationScope::default()
                    }),
                    spans: vec![Span {
                        trace_id: bytes(TRACE),
                        span_id: bytes(CHILD),
                        parent_span_id: bytes(ROOT),
                        name: "tool.call".into(),
                        start_time_unix_nano: 110,
                        end_time_unix_nano: 150,
                        status: Some(Status {
                            code: 2,
                            ..Status::default()
                        }),
                        attributes: vec![attribute(
                            "error.type",
                            Value::StringValue("TimeoutError".into()),
                        )],
                        ..Span::default()
                    }],
                    ..ScopeSpans::default()
                },
            ],
            ..ResourceSpans::default()
        }],
    }
}

fn attribute(key: &str, value: Value) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(any(value)),
        ..KeyValue::default()
    }
}

fn any(value: Value) -> AnyValue {
    AnyValue { value: Some(value) }
}

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

async fn post(
    app: lattice_shell::http::App,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, JsonValue) {
    let mut request = Request::post("/v1/traces")
        .header("authorization", format!("Bearer {}", super::common::TOKEN));
    if let Some(content_type) = content_type {
        request = request.header("content-type", content_type);
    }
    let response = lattice_shell::http::router(app)
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[test]
fn json_and_protobuf_exports_produce_identical_spans_and_runs() {
    let json = otel::decode(&sample_json()).unwrap();
    let protobuf =
        otel::decode_protobuf_with_policy(&sample_proto().encode_to_vec(), MessageContent::Keep)
            .unwrap();
    assert_eq!(protobuf.spans, json.spans);
    let config = Config::default().eval;
    assert_eq!(otel::group(&protobuf, &config), otel::group(&json, &config));
}

#[test]
fn protobuf_array_and_integer_attributes_round_trip() {
    let decoded =
        otel::decode_protobuf_with_policy(&sample_proto().encode_to_vec(), MessageContent::Keep)
            .unwrap();
    let span = &decoded.spans[0];
    let text = |key: &str| {
        span.attributes
            .iter()
            .flatten()
            .find(|entry| entry.key == key)
            .and_then(|entry| entry.value.as_ref())
            .and_then(|value| value.text())
            .unwrap()
    };
    assert_eq!(text("lattice.eval.run_id"), "42");
    assert_eq!(text("gen_ai.usage.total_tokens"), "1234");
    assert_eq!(text("gen_ai.request.temperature"), "0.25");
    assert_eq!(text("sample.cached"), "true");
    assert_eq!(
        text("gen_ai.input_messages"),
        r#"["hello",7,false,0.25,["nested"],[]]"#
    );
    assert_eq!(otel::tokens(span), Some(1234));
}

#[test]
fn protobuf_double_values_include_proto3_special_values() {
    let mut request = sample_proto();
    let attributes = &mut request.resource_spans[0].scope_spans[0].spans[0].attributes;
    for (key, value) in [
        ("special.nan", f64::NAN),
        ("special.positive", f64::INFINITY),
        ("special.negative", f64::NEG_INFINITY),
    ] {
        attributes.push(attribute(key, Value::DoubleValue(value)));
    }
    let decoded =
        otel::decode_protobuf_with_policy(&request.encode_to_vec(), MessageContent::Keep).unwrap();
    let texts: Vec<_> = decoded.spans[0]
        .attributes
        .iter()
        .flatten()
        .filter(|entry| entry.key.starts_with("special."))
        .map(|entry| entry.value.as_ref().and_then(|value| value.text()))
        .collect();
    assert_eq!(
        texts,
        [
            Some("NaN".to_string()),
            Some("inf".to_string()),
            Some("-inf".to_string()),
        ]
    );
}

#[test]
fn protobuf_credentials_are_emptied_under_both_content_policies() {
    for policy in [MessageContent::Keep, MessageContent::Strip] {
        let decoded =
            otel::decode_protobuf_with_policy(&sample_proto().encode_to_vec(), policy).unwrap();
        for span in &decoded.spans {
            for entry in span.attributes.iter().flatten().chain(span.resource.iter()) {
                if otel::is_secret_key(&entry.key) {
                    assert!(entry.value.is_none(), "{policy:?} kept {}", entry.key);
                }
                if entry.key == "gen_ai.input_messages" {
                    assert_eq!(entry.value.is_some(), policy == MessageContent::Keep);
                }
            }
        }
    }
}

#[tokio::test]
async fn a_protobuf_trace_is_accepted_and_projected() {
    let app = super::common::app();
    let (status, answer) = post(
        app.clone(),
        Some("application/x-protobuf"),
        sample_proto().encode_to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["written"], 4, "{answer}");
    let runs = app
        .store
        .query(
            "MATCH (a:Agent)-[:TRIGGERED]->(r:Run)
             RETURN a.agent_id, r.run_id, r.task_outcome, r.telemetry_error",
        )
        .unwrap();
    assert_eq!(runs, [["crush", "42", "success", "true"]]);
    for label in ["Span", "Run"] {
        for row in app
            .store
            .query(&format!("MATCH (n:{label}) RETURN n"))
            .unwrap()
        {
            assert!(!row[0].contains("test-secret"), "{label} kept a secret");
        }
    }
}

#[tokio::test]
async fn an_unsupported_trace_content_type_is_refused() {
    for content_type in [
        "text/plain",
        "application/protobuf",
        "application/octet-stream",
    ] {
        let (status, answer) = post(super::common::app(), Some(content_type), b"{}".to_vec()).await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{content_type}");
        assert_eq!(
            answer["error"]["code"], "unsupported_media_type",
            "{answer}"
        );
    }
}

#[tokio::test]
async fn malformed_protobuf_answers_the_malformed_export_error() {
    let malformed = [0x0a, 0xff, 0xff];
    assert!(matches!(
        otel::decode_protobuf_with_policy(&malformed, MessageContent::Keep),
        Err(lattice_shell::error::Error::MalformedExport(_))
    ));
    let (status, answer) = post(
        super::common::app(),
        Some("application/x-protobuf"),
        malformed.to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["code"], "malformed_export", "{answer}");
}

#[tokio::test]
async fn content_type_parameters_select_the_matching_decoder() {
    // name, content type, body
    let cases = [
        (
            "JSON with a charset",
            Some("application/json; charset=utf-8"),
            sample_json(),
        ),
        (
            "protobuf with a parameter",
            Some("application/x-protobuf; charset=binary"),
            sample_proto().encode_to_vec(),
        ),
        (
            "missing header keeps JSON compatibility",
            None,
            sample_json(),
        ),
    ];
    for (name, content_type, body) in cases {
        let (status, answer) = post(super::common::app(), content_type, body).await;
        assert_eq!(status, StatusCode::OK, "{name}: {answer}");
        assert_eq!(answer["traces"], 1, "{name}: {answer}");
    }
}
