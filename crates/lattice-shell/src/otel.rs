//! The OTLP normalizer: decodes JSON and protobuf exports into one shape,
//! reconstructs traces by `trace_id`, and folds each run into the pure
//! observations the core decides on. No decision is made here.
//!
//! OTLP acknowledgement is not end-to-end delivery, so the same export may
//! arrive twice. Deduplication lives in the store, keyed on
//! `(trace_id, span_id)`.
//!
//! @joestump-agent 12/26/2026 - Decodes OTLP/JSON first. Protobuf is a
//!   follow-up: the JSON encoding is what every SDK can emit on the HTTP
//!   transport, and the normalizer is the same once bytes are a `Span`.
//!
//! @joestump 12/26/2026 - A 64-bit integer is read as a string or a number:
//!   proto3 JSON allows both, and refusing the number refused the whole
//!   export. Each span keeps its own resource, so a batch from two agents is
//!   no longer credited to the first. Token counts are read from the integer
//!   form, where they are sent; they were read from the string form only.
//!
//! @joestump 12/28/2026 - Every attribute value type decodes. A
//!   boolean, a double and an array were dropped, so a run marker sent in
//!   one of them was never read. A value now has a text form whatever its
//!   type; an array reads as JSON. Bytes and key-value lists are still not
//! decoded: no marker is sent in one, and they have no text form.
//!
//! @joestump 12/28/2026 - An array is read in the shape OTLP/JSON puts on
//!   the wire, `arrayValue` holding `values`; the bare list no SDK sends
//!   made a real export with an array fail to decode. A run marker is a
//!   string or an integer only, `error.type` a non-empty string only, and
//!   a token count may be an integral double.
//!
//! @joestump 12/28/2026 - Message content and secrets are dropped in
//!   `decode`, before any write, from span and resource attributes alike.
//!   Engram is the record and the graph is a projection (ADR-0001): a prompt,
//!   a completion or a header is content, and content is never projected.
//!   The list is `CONTENT_KEYS`; a marker that is itself on the list, such as
//!   `input`, is no longer read, so a deployment must not name a marker that
//!   way. The key survives with its value emptied, so a run still shows that
//!   content was there and is not.
//!
//! @joestump 12/29/2026 - The unconditional message strip became a policy.
//!   Message-content keys default to keep and can be stripped by
//!   `otel.message_content`; credential-like keys and HTTP header prefixes
//!   are always emptied. Kept message attributes are serialized as JSON on
//!   their span, while raw exports still are not stored.
//!
//! @joestump-agent 12/28/2026 - A double also reads from a decimal string,
//!   the other form proto3 JSON allows; one sent that way refused the
//!   whole export.
//!
//! @joestump 12/29/2026 - OTLP/protobuf uses the published generated
//!   messages and converts into this same shape before the shared
//!   validation, content policy and run reconstruction.
//!
//! @joestump-agent 12/30/2026 - Added with issue #5: a span's kind is read
//!   from the wire in both encodings, and `run_facts` folds one trace's
//!   spans into the facts the run describes itself with: model, harness,
//!   token usage, error type and duration.
//!
//! @joestump 01/01/2027 - Added with issue #27: the strip and secret lists
//!   widened to what Claude Code's exporter actually carries — the system
//!   instructions, the indexed `gen_ai.prompt.*` and `gen_ai.completion.*`
//!   entries, the tool-call argument keys, response headers and the SQL
//!   statement — proved against a recorded export under
//!   `tests/fixtures`.
use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Deserializer};

use crate::config::{Eval as EvalConfig, MessageContent};
use crate::error::Error;
use lattice_decision_core::outcome::{Observation, SpanId, TaskResult, TraceId};

mod protobuf;

/// The encoding named by the receiver's Content-Type header.
pub(crate) enum Encoding {
    Json,
    Protobuf,
}

/// The top level of an OTLP/JSON trace export.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TracesData {
    /// The resource spans in the export. Absent means an empty batch,
    /// which is a legal export.
    #[serde(default)]
    pub resource_spans: Vec<ResourceSpans>,
}

/// One OTLP resource span, as the JSON encoding carries it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceSpans {
    /// The resource that produced the spans.
    pub resource: Option<Resource>,
    /// The scope spans beneath it.
    #[serde(default)]
    pub scope_spans: Vec<ScopeSpans>,
}

/// One OTLP scope, holding spans.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeSpans {
    /// The spans themselves.
    #[serde(default)]
    pub spans: Vec<SpanRecord>,
}

/// The resource that produced telemetry.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resource {
    /// Attribute list, as OTLP/JSON encodes it.
    pub attributes: Option<Vec<KeyValue>>,
}

/// One OTLP span.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpanRecord {
    /// The 16-byte trace identifier, hex.
    pub trace_id: String,
    /// The 8-byte span identifier, hex.
    pub span_id: String,
    /// The 8-byte parent identifier, hex, or empty for a root.
    #[serde(default)]
    pub parent_span_id: String,
    /// What the span is about.
    #[serde(default)]
    pub name: Option<String>,
    /// The span's kind, as OTLP sends it: the wire number, or the name of
    /// one of the `SPAN_KIND_*` values. Absent means unspecified, the OTLP
    /// default.
    #[serde(default, deserialize_with = "decimal")]
    pub kind: Option<String>,
    /// Start of the span, nanoseconds since the epoch, in decimal.
    #[serde(default, deserialize_with = "decimal")]
    pub start_time_unix_nano: Option<String>,
    /// End of the span, nanoseconds since the epoch, in decimal.
    #[serde(default, deserialize_with = "decimal")]
    pub end_time_unix_nano: Option<String>,
    /// Span status.
    #[serde(default)]
    pub status: Option<Status>,
    /// Span attributes.
    #[serde(default)]
    pub attributes: Option<Vec<KeyValue>>,
    /// Attributes of the resource that produced this span. `decode` fills
    /// it in: on the wire a span sits under its resource.
    #[serde(skip)]
    pub resource: Arc<Vec<KeyValue>>,
}

/// A span's status.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// 0 is unset, 1 is ok, 2 is error.
    pub code: Option<u32>,
}

/// An attribute.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyValue {
    /// The attribute key.
    pub key: String,
    /// The attribute value.
    pub value: Option<AnyValue>,
}

/// An attribute value, tagged by kind.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnyValue {
    /// String form.
    #[serde(default)]
    pub string_value: Option<String>,
    /// Integer form, in decimal.
    #[serde(default, deserialize_with = "decimal")]
    pub int_value: Option<String>,
    /// Boolean form.
    #[serde(default)]
    pub bool_value: Option<bool>,
    /// Floating-point form. proto3 JSON also writes the special values
    /// as the strings `NaN`, `Infinity` and `-Infinity`.
    #[serde(default, deserialize_with = "floating")]
    pub double_value: Option<f64>,
    /// Array form, of values of any type.
    #[serde(default)]
    pub array_value: Option<ArrayValue>,
}

/// An array value on the wire: OTLP/JSON nests the elements under
/// `values`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ArrayValue {
    /// The elements.
    #[serde(default)]
    pub values: Vec<AnyValue>,
}

impl AnyValue {
    /// The value as text, for matching markers only. It is not a lookup
    /// key across types: the string `1`, the integer `1` and the double
    /// `1` all read `1`. A scalar is itself; an array is JSON, each
    /// element by the same rule and an empty one `null`. `None` when the
    /// value is empty or of a type that is not decoded. When a value
    /// carries more than one form, which no SDK sends, the first in OTLP's
    /// order wins: string, bool, int, double, array.
    pub fn text(&self) -> Option<String> {
        if let Some(text) = &self.string_value {
            return Some(text.clone());
        }
        if let Some(flag) = self.bool_value {
            return Some(flag.to_string());
        }
        if let Some(int) = &self.int_value {
            return Some(int.clone());
        }
        if let Some(double) = self.double_value {
            return Some(double.to_string());
        }
        let items = &self.array_value.as_ref()?.values;
        Some(serde_json::Value::Array(items.iter().map(|item| item.json()).collect()).to_string())
    }

    /// The value as an identifier, for the run markers: a string, or an
    /// integer in its text form. `None` for any other type, so a value
    /// that carries content, as an array does, is never read as an id.
    fn identifier(&self) -> Option<String> {
        self.string_value.clone().or_else(|| self.int_value.clone())
    }

    /// The value as JSON, for an array's elements or a stored message
    /// attribute: `null` when it is empty.
    pub(crate) fn json(&self) -> serde_json::Value {
        if let Some(text) = &self.string_value {
            return serde_json::Value::String(text.clone());
        }
        if let Some(flag) = self.bool_value {
            return serde_json::Value::Bool(flag);
        }
        if let Some(int) = &self.int_value {
            return int
                .parse::<i64>()
                .map(|int| serde_json::Value::Number(int.into()))
                .unwrap_or_else(|_| serde_json::Value::String(int.clone()));
        }
        if let Some(double) = self.double_value {
            return serde_json::Number::from_f64(double)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null);
        }
        self.array_value
            .as_ref()
            .map(|array| serde_json::Value::Array(array.values.iter().map(Self::json).collect()))
            .unwrap_or(serde_json::Value::Null)
    }
}

/// Reads a double in every form proto3 JSON allows: a number, the same
/// number in a string, or one of the three strings it gives the special
/// values. Anything else in a string is not a double. Rust's own `inf` and
/// `nan` spellings are not on the wire, so a decimal string is parsed only
/// when it holds nothing but digits, a sign, a point and an exponent.
fn floating<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Floating {
        Number(f64),
        Text(String),
    }
    Option::<Floating>::deserialize(deserializer)?
        .map(|value| {
            Ok(match value {
                Floating::Number(number) => number,
                Floating::Text(text) => match text.as_str() {
                    "NaN" => f64::NAN,
                    "Infinity" => f64::INFINITY,
                    "-Infinity" => f64::NEG_INFINITY,
                    decimal
                        if decimal
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || b"+-.eE".contains(&byte)) =>
                    {
                        decimal
                            .parse()
                            .map_err(|_| serde::de::Error::custom("not a double"))?
                    }
                    _ => return Err(serde::de::Error::custom("not a double")),
                },
            })
        })
        .transpose()
}

/// Reads a 64-bit integer in either form proto3 JSON allows, a decimal
/// string or a number, and keeps it as text.
fn decimal<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Decimal {
        Text(String),
        Number(serde_json::Number),
    }
    Ok(
        Option::<Decimal>::deserialize(deserializer)?.map(|value| match value {
            Decimal::Text(text) => text,
            Decimal::Number(number) => number.to_string(),
        }),
    )
}

/// A decoded export: every span it carried.
#[derive(Debug, PartialEq)]
pub struct Export {
    /// The spans, in arrival order.
    pub spans: Vec<SpanRecord>,
}

/// Decodes an OTLP/JSON export with the default keep policy. A malformed
/// export is an error, never a panic.
pub fn decode(body: &[u8]) -> Result<Export, Error> {
    decode_with_policy(body, MessageContent::Keep)
}

/// Decodes an OTLP/JSON export and applies the configured content policy.
/// Credential-like keys are always emptied; message-content keys are emptied
/// only under `strip`.
// Governing: ADR-0001, REQ-001, REQ-002
pub fn decode_with_policy(body: &[u8], policy: MessageContent) -> Result<Export, Error> {
    let export: TracesData = serde_json::from_slice(body)
        .map_err(|error| Error::MalformedExport(format!("not OTLP/JSON: {error}")))?;
    normalize(export, policy)
}

/// Decodes an OTLP/protobuf export and applies the same content policy as
/// JSON. The generated prost message is converted before shared validation.
// Governing: ADR-0001, REQ-001, REQ-002, REQ-004
pub fn decode_protobuf_with_policy(body: &[u8], policy: MessageContent) -> Result<Export, Error> {
    normalize(protobuf::decode(body)?, policy)
}

/// Selects the decoder after the receiver has checked Content-Type.
// Governing: ADR-0001, REQ-004
pub(crate) fn decode_with_encoding(
    body: &[u8],
    encoding: Encoding,
    policy: MessageContent,
) -> Result<Export, Error> {
    match encoding {
        Encoding::Json => decode_with_policy(body, policy),
        Encoding::Protobuf => decode_protobuf_with_policy(body, policy),
    }
}

// Governing: ADR-0001, REQ-001, REQ-002, REQ-004
fn normalize(export: TracesData, policy: MessageContent) -> Result<Export, Error> {
    let mut spans = Vec::new();
    for resource_spans in export.resource_spans {
        let resource = Arc::new(
            resource_spans
                .resource
                .and_then(|resource| resource.attributes)
                .unwrap_or_default(),
        );
        for scope_spans in resource_spans.scope_spans {
            for mut span in scope_spans.spans {
                span.resource = Arc::clone(&resource);
                spans.push(span);
            }
        }
    }
    for span in &spans {
        if parse_trace_id(&span.trace_id).is_none() {
            return Err(Error::MalformedExport(format!(
                "span {} has a trace id that is not 32 hex characters",
                span.name.clone().unwrap_or_default()
            )));
        }
        if parse_span_id(&span.span_id).is_none() {
            return Err(Error::MalformedExport(format!(
                "span {} has a span id that is not 16 hex characters",
                span.name.clone().unwrap_or_default()
            )));
        }
    }
    let mut export = Export { spans };
    apply_content_policy(&mut export, policy);
    Ok(export)
}

/// Message-content attribute keys. `gen_ai.*` are the OpenLLM semantic
/// conventions; the bare names are what agent harnesses put on their spans.
// Governing: ADR-0001, REQ-002
pub const MESSAGE_CONTENT_KEYS: [&str; 22] = [
    "gen_ai.input_messages",
    "gen_ai.output_messages",
    "gen_ai.prompt",
    "gen_ai.completion",
    "gen_ai.system_instructions",
    "prompt",
    "completion",
    "messages",
    "input",
    "output",
    "tool.input",
    "tool_input",
    "input.value",
    "tool.output",
    "user_prompt",
    "new_context",
    "response.model_output",
    "system_prompt_preview",
    "user_system_prompt",
    "system_reminders",
    "llm_request.context",
    "error",
];

/// Key prefixes under which message content travels in nested form: the
/// conventions index a conversation, as in `gen_ai.prompt.0.content`.
const MESSAGE_CONTENT_KEY_PREFIXES: [&str; 2] = ["gen_ai.prompt.", "gen_ai.completion."];

/// Credential-like attribute keys. These are always emptied, whatever the
/// message-content policy.
// Governing: ADR-0001, REQ-001
pub const SECRET_KEYS: [&str; 6] = [
    "headers",
    "authorization",
    "api_key",
    "api-key",
    "x-api-key",
    "db.statement",
];

/// The attribute key a runtime stamps its session identifier under. Claude
/// Code's exporter writes `session.id` on every span; a run whose marker
/// names the session joins the spans that carry it.
pub const SESSION_ATTRIBUTE: &str = "session.id";

/// The session id a span carries, when it carries one: a string or an
/// integer, as a marker is. Spans of writers that send no session — today
/// that is switchman and crush — carry none and are not joined.
pub fn session_id(span: &SpanRecord) -> Option<String> {
    find(
        span.attributes.as_deref().unwrap_or_default(),
        SESSION_ATTRIBUTE,
    )
    .and_then(|value| value.identifier())
}

/// Whether a span records that the session it belongs to ended cleanly: the
/// hook's fact, set when the session's last conversation entry was not an
/// API error. Absent on spans that name no such fact.
pub fn ended_cleanly(span: &SpanRecord) -> Option<bool> {
    find(
        span.attributes.as_deref().unwrap_or_default(),
        "lattice.eval.ended_cleanly",
    )
    .and_then(|value| value.bool_value)
}

/// The key prefixes under which HTTP request and response headers travel.
const SECRET_KEY_PREFIXES: [&str; 4] = [
    "http.request.header.",
    "http.request.headers.",
    "http.response.header.",
    "http.response.headers.",
];

/// Whether an attribute key holds message content.
pub fn is_message_content_key(key: &str) -> bool {
    MESSAGE_CONTENT_KEYS.contains(&key)
        || MESSAGE_CONTENT_KEY_PREFIXES
            .iter()
            .any(|prefix| key.starts_with(prefix))
}

/// Whether an attribute key holds a credential-like secret.
pub fn is_secret_key(key: &str) -> bool {
    SECRET_KEYS.contains(&key)
        || SECRET_KEY_PREFIXES
            .iter()
            .any(|prefix| key.starts_with(prefix))
}

/// Whether an attribute key is governed by either content rule.
pub fn is_content_key(key: &str) -> bool {
    is_message_content_key(key) || is_secret_key(key)
}

/// Applies the content policy to every span and resource. Secrets are
/// always emptied. Under `strip`, message-content values are emptied too;
/// under `keep`, they remain for the store to serialize as JSON. An entry
/// keeps its key, so a marker or token count on another key is untouched.
// Governing: ADR-0001, REQ-001, REQ-002
pub fn apply_content_policy(export: &mut Export, policy: MessageContent) {
    for span in &mut export.spans {
        let mut resource = Vec::clone(&span.resource);
        clear(&mut resource, policy);
        span.resource = Arc::new(resource);
        if let Some(attributes) = span.attributes.as_mut() {
            clear(attributes, policy);
        }
    }
}

/// Empties the values governed by the policy in one attribute list.
fn clear(attributes: &mut [KeyValue], policy: MessageContent) {
    for entry in attributes.iter_mut() {
        if is_secret_key(&entry.key)
            || (policy == MessageContent::Strip && is_message_content_key(&entry.key))
        {
            entry.value = None;
        }
    }
}

/// Serializes the kept message-content attributes on one span as JSON for
/// later judges. Span and resource attributes are kept apart so a repeated
/// key cannot overwrite the other. Returns `None` when there is no kept
/// message value, so a stripped export creates no content property.
// Governing: ADR-0001, REQ-002, REQ-003
pub fn message_content(span: &SpanRecord) -> Option<String> {
    let span_content = content_object(span.attributes.as_deref().unwrap_or_default());
    let resource_content = content_object(span.resource.as_ref());
    if span_content.is_empty() && resource_content.is_empty() {
        return None;
    }
    Some(
        serde_json::json!({
            "span": span_content,
            "resource": resource_content,
        })
        .to_string(),
    )
}

/// Collects the message-content values that survived the policy.
fn content_object(attributes: &[KeyValue]) -> serde_json::Map<String, serde_json::Value> {
    let mut values = serde_json::Map::new();
    for entry in attributes {
        if is_message_content_key(&entry.key)
            && let Some(value) = &entry.value
        {
            values.insert(entry.key.clone(), value.json());
        }
    }
    values
}

/// The spans of one trace, grouped, with the run markers read from them.
#[derive(Debug, Clone, PartialEq)]
pub struct Trace {
    /// The trace's identifier, decoded.
    pub id: TraceId,
    /// Its spans, in arrival order.
    pub spans: Vec<SpanRecord>,
    /// The agent that produced it, if a span or the resource carried the
    /// marker.
    pub agent: Option<String>,
    /// The run identifier a span carried, if any.
    pub run: Option<String>,
    /// The runtime's own task outcome marker.
    pub outcome: TaskResult,
}

/// Groups decoded spans by trace and reads the run markers. Orphan spans
/// are kept: a trace whose root never arrived is still evidence.
pub fn group(decoded: &Export, config: &EvalConfig) -> Vec<Trace> {
    let mut by_trace: HashMap<TraceId, Vec<SpanRecord>> = HashMap::new();
    for span in &decoded.spans {
        if let Some(id) = parse_trace_id(&span.trace_id) {
            by_trace.entry(id).or_default().push(span.clone());
        }
    }
    let mut traces: Vec<Trace> = by_trace
        .into_iter()
        .map(|(id, spans)| {
            let agent = marker(&spans, &config.agent_attribute);
            let run = marker(&spans, &config.run_attribute);
            let outcome = match marker(&spans, &config.outcome_attribute) {
                Some(marker) => task_result(&marker),
                None => TaskResult::Unknown,
            };
            Trace {
                id,
                spans,
                agent,
                run,
                outcome,
            }
        })
        .collect();
    traces.sort_by_key(|trace| trace.id.bytes);
    traces
}

/// Folds a trace into the observations the core derives an outcome from.
pub fn observe(trace: &Trace) -> Vec<Observation> {
    let mut observations = Vec::new();
    for span in &trace.spans {
        let Some(span_id) = parse_span_id(&span.span_id) else {
            continue;
        };
        let start = span.start_time_unix_nano.as_deref().and_then(parse_nanos);
        let end = span.end_time_unix_nano.as_deref().and_then(parse_nanos);
        let duration_ns = match (start, end) {
            (Some(start), Some(end)) => end.saturating_sub(start),
            _ => 0,
        };
        observations.push(Observation {
            trace: trace.id,
            span: span_id,
            telemetry_error: telemetry_error(span),
            duration_ns,
            generation_ns: None,
            tokens: tokens(span),
        });
    }
    observations
}

/// The facts one trace's spans carry about the run they belong to: the
/// model, the harness and the first error type. Measured from the spans,
/// never from a stored aggregate. Tokens, duration and span counts fold
/// from the graph in the store, because a trace may arrive over several
/// exports and the run describes all of them.
///
/// Governing: ADR-0001, ADR-0002.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RunFacts {
    /// The model from `gen_ai.request.model`, when a span carried it.
    pub model: Option<String>,
    /// The harness, from `service.name`.
    pub harness: Option<String>,
    /// The first non-empty `error.type` seen on the trace.
    pub error_type: Option<String>,
}

/// Folds one trace's spans into the facts the run describes itself with.
/// A span that reported nothing leaves its fact absent: absent is not zero.
///
/// Governing: ADR-0001, ADR-0002.
pub fn run_facts(trace: &Trace) -> RunFacts {
    let mut facts = RunFacts::default();
    for span in &trace.spans {
        if facts.model.is_none() {
            facts.model = find(
                span.attributes.as_deref().unwrap_or_default(),
                "gen_ai.request.model",
            )
            .and_then(|value| value.identifier());
        }
        if facts.harness.is_none() {
            facts.harness =
                find(&span.resource, "service.name").and_then(|value| value.identifier());
        }
        if facts.error_type.is_none() {
            facts.error_type = find(span.attributes.as_deref().unwrap_or_default(), "error.type")
                .and_then(|value| value.string_value.clone())
                .filter(|text| !text.is_empty());
        }
    }
    facts
}

/// The OTLP span kind names, by wire value: the number an SDK sends, or the
/// trailing word of a `SPAN_KIND_*` name. Anything else reads unspecified,
/// the OTLP default, because an unreadable kind is not a kind.
pub fn span_kind_name(kind: Option<&str>) -> &'static str {
    let text = kind.unwrap_or_default().trim();
    if let Ok(number) = text.parse::<u32>() {
        return match number {
            1 => "internal",
            2 => "server",
            3 => "client",
            4 => "producer",
            5 => "consumer",
            _ => "unspecified",
        };
    }
    let name = text.rsplit_once('_').map_or(text, |(_, last)| last);
    match name.to_ascii_lowercase().as_str() {
        "internal" => "internal",
        "server" => "server",
        "client" => "client",
        "producer" => "producer",
        "consumer" => "consumer",
        _ => "unspecified",
    }
}

/// The input tokens a span reported, when it reported them.
pub fn input_tokens(span: &SpanRecord) -> Option<u64> {
    integer_on(span, "gen_ai.usage.input_tokens")
}

/// The output tokens a span reported, when it reported them.
pub fn output_tokens(span: &SpanRecord) -> Option<u64> {
    integer_on(span, "gen_ai.usage.output_tokens")
}

/// Whether a span recorded an error: its status is `Error`, or it carries
/// `error.type` as a non-empty string. A `false` or a `0` under that key
/// is not an error type.
///
/// Governing: ADR-0002, REQ-001.
pub fn telemetry_error(span: &SpanRecord) -> bool {
    span.status
        .as_ref()
        .is_some_and(|status| status.code == Some(2))
        || find(span.attributes.as_deref().unwrap_or_default(), "error.type").is_some_and(|value| {
            value
                .string_value
                .as_ref()
                .is_some_and(|text| !text.is_empty())
        })
}

/// The tokens a span reported: the total when it gives one, else input plus
/// output, which is all the GenAI conventions define. `None` when it reported
/// neither, because absent tokens are not zero tokens.
pub fn tokens(span: &SpanRecord) -> Option<u64> {
    if let Some(total) = integer_on(span, "gen_ai.usage.total_tokens") {
        return Some(total);
    }
    let input = integer_on(span, "gen_ai.usage.input_tokens");
    let output = integer_on(span, "gen_ai.usage.output_tokens");
    match (input, output) {
        (None, None) => None,
        _ => Some(
            input
                .unwrap_or_default()
                .saturating_add(output.unwrap_or_default()),
        ),
    }
}

/// Maps a task outcome marker to a `TaskResult`. An unrecognised marker is
/// `Unknown`, never a failure: an unknown word from a runtime is not
/// evidence that the task failed.
pub fn task_result(marker: &str) -> TaskResult {
    match marker {
        "success" => TaskResult::Success,
        "partial" => TaskResult::Partial,
        "failure" => TaskResult::Failure,
        _ => TaskResult::Unknown,
    }
}

/// The marker a `TaskResult` is written as: the inverse of `task_result`, so
/// the graph holds the same words a runtime sends.
pub fn task_result_name(result: TaskResult) -> &'static str {
    match result {
        TaskResult::Success => "success",
        TaskResult::Partial => "partial",
        TaskResult::Failure => "failure",
        TaskResult::Unknown => "unknown",
    }
}

/// Decodes a hex trace identifier.
pub fn parse_trace_id(text: &str) -> Option<TraceId> {
    decode_hex::<16>(text).map(|bytes| TraceId { bytes })
}

/// Decodes a hex span identifier.
pub fn parse_span_id(text: &str) -> Option<SpanId> {
    decode_hex::<8>(text).map(|bytes| SpanId { bytes })
}

fn decode_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if pairs.len() != N || !rest.is_empty() {
        return None;
    }
    let mut bytes = [0u8; N];
    for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
        // Digit by digit: `u8::from_str_radix` also accepts a sign, as in `+f`.
        let high = char::from(*high).to_digit(16)?;
        let low = char::from(*low).to_digit(16)?;
        *byte = u8::try_from((high << 4) | low).ok()?;
    }
    Some(bytes)
}

fn parse_nanos(text: &str) -> Option<u128> {
    text.parse::<u128>().ok()
}

/// A run marker: from any span of the trace, else from any of their
/// resources. Only a string or an integer value is a marker.
fn marker(spans: &[SpanRecord], name: &str) -> Option<String> {
    spans
        .iter()
        .find_map(|span| find(span.attributes.as_deref().unwrap_or_default(), name)?.identifier())
        .or_else(|| {
            spans
                .iter()
                .find_map(|span| find(&span.resource, name)?.identifier())
        })
}

fn integer_on(span: &SpanRecord, name: &str) -> Option<u64> {
    let value = find(span.attributes.as_ref()?, name)?;
    let parsed = value
        .int_value
        .as_ref()
        .or(value.string_value.as_ref())
        .and_then(|text| text.parse().ok());
    parsed.or_else(|| {
        // A count a runtime sent as a double, `1234.0`, is still a count.
        value
            .double_value
            .filter(|double| double.fract() == 0.0)
            .and_then(|double| {
                (0.0..=u64::MAX as f64)
                    .contains(&double)
                    .then_some(double as u64)
            })
    })
}

fn find<'a>(attributes: &'a [KeyValue], name: &str) -> Option<&'a AnyValue> {
    attributes
        .iter()
        .find(|entry| entry.key == name)?
        .value
        .as_ref()
}
