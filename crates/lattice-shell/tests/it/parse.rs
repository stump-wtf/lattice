//! The parsers: no input panics, and what we print we can read.
//!
//! @joestump 12/29/2026 - The arbitrary-byte parser property now covers
//!   both OTLP encodings.
use lattice_shell::otel;
use proptest::prelude::*;

proptest! {
    #[test]
    fn no_body_panics(body: Vec<u8>) {
        let _ = otel::decode(&body);
        let _ = otel::decode_protobuf_with_policy(
            &body,
            lattice_shell::config::MessageContent::Keep,
        );
    }

    #[test]
    fn a_trace_id_is_32_hex_or_none(text: String) {
        let got = otel::parse_trace_id(&text);
        prop_assert_eq!(got.is_some(), text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn a_span_id_is_16_hex_or_none(text: String) {
        let got = otel::parse_span_id(&text);
        prop_assert_eq!(got.is_some(), text.len() == 16 && text.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn a_marker_maps_to_a_task_result(text: String) {
        let result = otel::task_result(&text);
        let want = match text.as_str() {
            "success" => lattice_decision_core::outcome::TaskResult::Success,
            "partial" => lattice_decision_core::outcome::TaskResult::Partial,
            "failure" => lattice_decision_core::outcome::TaskResult::Failure,
            _ => lattice_decision_core::outcome::TaskResult::Unknown,
        };
        prop_assert_eq!(result, want);
    }

    #[test]
    fn a_timestamp_is_u128_or_zero(start: u64, end: u64) {
        let body = format!(
            r#"{{"resourceSpans":[{{"scopeSpans":[{{"spans":[{{"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","startTimeUnixNano":"{start}","endTimeUnixNano":"{end}"}}]}}]}}]}}"#
        );
        let decoded = otel::decode(body.as_bytes()).unwrap();
        let traces = otel::group(&decoded, &lattice_shell::config::Config::default().eval);
        let observed = otel::observe(&traces[0]);
        prop_assert_eq!(observed[0].duration_ns, u128::from(end.max(start) - start));
    }
}

/// One attribute value, in the shapes OTLP/JSON has.
#[derive(Debug, Clone)]
enum Shape {
    Empty,
    Str(String),
    Int(i64),
    Flag(bool),
    Double(f64),
    List(Vec<Shape>),
}

impl Shape {
    /// The value as OTLP/JSON writes it.
    fn json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Shape::Empty => json!({}),
            Shape::Str(text) => json!({"stringValue": text}),
            Shape::Int(int) => json!({"intValue": int.to_string()}),
            Shape::Flag(flag) => json!({"boolValue": flag}),
            Shape::Double(double) => json!({"doubleValue": double}),
            Shape::List(items) => json!({
                "arrayValue": {"values": items.iter().map(Shape::json).collect::<Vec<_>>()}
            }),
        }
    }

    /// The value as JSON, which is how an array writes each element.
    fn element(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Shape::Empty => serde_json::Value::Null,
            Shape::Str(text) => json!(text),
            Shape::Int(int) => json!(int),
            Shape::Flag(flag) => json!(flag),
            Shape::Double(double) => json!(double),
            Shape::List(items) => json!(items.iter().map(Shape::element).collect::<Vec<_>>()),
        }
    }

    /// The value after a trip through the wire. A double is written as its
    /// shortest decimal and read back a step from the original, so the
    /// expected text is taken from what the decoder actually receives.
    fn as_sent(&self) -> Shape {
        match self {
            Shape::Empty => Shape::Empty,
            Shape::Str(text) => Shape::Str(text.clone()),
            Shape::Int(int) => Shape::Int(*int),
            Shape::Flag(flag) => Shape::Flag(*flag),
            Shape::Double(double) => Shape::Double(
                serde_json::from_str::<f64>(&serde_json::to_string(double).expect("a double"))
                    .expect("a double in JSON"),
            ),
            Shape::List(items) => Shape::List(items.iter().map(Shape::as_sent).collect()),
        }
    }

    /// The exact text the decoder must give this value: `None` only for
    /// an empty value.
    fn text(&self) -> Option<String> {
        match self {
            Shape::Empty => None,
            Shape::Str(text) => Some(text.clone()),
            Shape::Int(int) => Some(int.to_string()),
            Shape::Flag(flag) => Some(flag.to_string()),
            Shape::Double(double) => Some(double.to_string()),
            Shape::List(_) => Some(self.element().to_string()),
        }
    }
}

/// Values of every shape. An array is zero to four elements, each of any
/// shape, so an array three deep is generated.
fn shape() -> impl Strategy<Value = Shape> {
    prop_oneof![
        Just(Shape::Empty),
        any::<String>().prop_map(Shape::Str),
        any::<i64>().prop_map(Shape::Int),
        any::<bool>().prop_map(Shape::Flag),
        prop::num::f64::NORMAL.prop_map(Shape::Double),
    ]
    .prop_recursive(3, 8, 4, |item| {
        prop::collection::vec(item, 0..4).prop_map(Shape::List)
    })
}

proptest! {
    #[test]
    fn an_attribute_of_any_shape_reads_as_its_exact_text(shape in shape()) {
        let body = serde_json::json!({
            "resourceSpans": [{"scopeSpans": [{"spans": [{
                "traceId": "0102030405060708090a0b0c0d0e0f10",
                "spanId": "0102030405060708",
                "attributes": [{"key": "k", "value": shape.json()}],
            }]}]}],
        });
        let decoded = otel::decode(body.to_string().as_bytes()).unwrap();
        let value = &decoded.spans[0].attributes.as_ref().unwrap()[0].value;
        prop_assert_eq!(
            value.as_ref().and_then(|value| value.text()),
            shape.as_sent().text()
        );
    }
}
