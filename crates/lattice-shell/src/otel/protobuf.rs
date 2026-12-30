//! OTLP/protobuf to the shared in-memory export.
//!
//! The published prost messages carry the OTLP schema, so the receiver has
//! no generated code or protoc build step of its own. Conversion stops at
//! the same wire shape the JSON decoder uses; validation, content policy,
//! grouping and projection remain shared.
//!
//! @joestump 12/29/2026 - Added protobuf decoding for senders that use
//!   OTLP/HTTP with application/x-protobuf.
//!
//! @joestump-agent 12/30/2026 - Added with issue #5: the span kind crosses
//!   from the protobuf message into the shared shape, so both encodings
//!   carry it into the run's facts.
use std::sync::Arc;

use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue as ProtoAnyValue, any_value::Value};
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
use prost::Message;

use super::{
    AnyValue, ArrayValue, Error, KeyValue, Resource, ResourceSpans as WireResourceSpans,
    ScopeSpans as WireScopeSpans, SpanRecord, Status as WireStatus, TracesData,
};

/// Decodes the generated request into the JSON decoder's in-memory shape.
// Governing: ADR-0001, REQ-004
pub(super) fn decode(body: &[u8]) -> Result<TracesData, Error> {
    let request = ExportTraceServiceRequest::decode(body)
        .map_err(|error| Error::MalformedExport(format!("not OTLP/protobuf: {error}")))?;
    Ok(TracesData {
        resource_spans: request
            .resource_spans
            .into_iter()
            .map(resource_spans)
            .collect(),
    })
}

fn resource_spans(resource_spans: ResourceSpans) -> WireResourceSpans {
    WireResourceSpans {
        resource: resource_spans.resource.map(|resource| Resource {
            attributes: Some(attributes(resource.attributes)),
        }),
        scope_spans: resource_spans
            .scope_spans
            .into_iter()
            .map(scope_spans)
            .collect(),
    }
}

fn scope_spans(scope_spans: ScopeSpans) -> WireScopeSpans {
    // Scope metadata is not projected by either encoding. Its spans are
    // still visited in order, under the resource that owns this scope.
    WireScopeSpans {
        spans: scope_spans.spans.into_iter().map(span).collect(),
    }
}

fn span(span: Span) -> SpanRecord {
    SpanRecord {
        trace_id: hex(&span.trace_id),
        span_id: hex(&span.span_id),
        parent_span_id: hex(&span.parent_span_id),
        name: Some(span.name),
        // proto3 sends the default enum value as absent, as it sends an
        // unset field: kind 0 is no kind at all.
        kind: (span.kind != 0).then(|| span.kind.to_string()),
        start_time_unix_nano: Some(span.start_time_unix_nano.to_string()),
        end_time_unix_nano: Some(span.end_time_unix_nano.to_string()),
        status: span.status.map(|status| WireStatus {
            code: u32::try_from(status.code).ok(),
        }),
        attributes: Some(attributes(span.attributes)),
        resource: Arc::default(),
    }
}

fn attributes(values: Vec<opentelemetry_proto::tonic::common::v1::KeyValue>) -> Vec<KeyValue> {
    values
        .into_iter()
        .map(|entry| KeyValue {
            key: entry.key,
            value: entry.value.map(value),
        })
        .collect()
}

fn value(value: ProtoAnyValue) -> AnyValue {
    match value.value {
        Some(Value::StringValue(value)) => AnyValue {
            string_value: Some(value),
            ..AnyValue::default()
        },
        Some(Value::BoolValue(value)) => AnyValue {
            bool_value: Some(value),
            ..AnyValue::default()
        },
        Some(Value::IntValue(value)) => AnyValue {
            int_value: Some(value.to_string()),
            ..AnyValue::default()
        },
        Some(Value::DoubleValue(value)) => AnyValue {
            double_value: Some(value),
            ..AnyValue::default()
        },
        Some(Value::ArrayValue(value)) => AnyValue {
            array_value: Some(ArrayValue {
                values: value.values.into_iter().map(self::value).collect(),
            }),
            ..AnyValue::default()
        },
        // The JSON normalizer gives these no text form. Keep them empty
        // here too until both encodings gain a representation together.
        Some(Value::KvlistValue(_))
        | Some(Value::BytesValue(_))
        | Some(Value::StringValueStrindex(_))
        | None => AnyValue::default(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
