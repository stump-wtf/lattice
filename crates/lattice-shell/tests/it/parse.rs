//! The parsers: no input panics, and what we print we can read.
use lattice_shell::otel;
use proptest::prelude::*;

proptest! {
    #[test]
    fn no_body_panics(body: Vec<u8>) {
        let _ = otel::decode(&body);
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
