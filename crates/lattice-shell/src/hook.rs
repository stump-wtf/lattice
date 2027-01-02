//! The run-outcome hook: the first producer of the task outcome marker.
//!
//! Claude Code fires `Stop` after each assistant turn and `SessionEnd` when
//! the session ends, and hands each firing a JSON event on stdin. One event
//! becomes one terminal `agent.run` span, posted as an OTLP/JSON export to
//! the receiver: the span carries the agent, the run — the session, so one
//! session is one run however many times the hook fires — and the task
//! outcome read off the session's transcript. Every firing re-exports that
//! session's one span and the receiver refreshes it to the latest transcript
//! view, so the cumulative counts are not summed across firings.
//!
//! The transcript is the evidence. The last assistant or user entry decides:
//! an API error entry is `failure`, and a normal end records `unknown` plus
//! the fact `ended_cleanly`, because a session that simply stopped is not
//! evidence that the task succeeded (ADR-0002). `success` comes only from
//! external evidence — a Switchboard complete, a merged PR, CI green — which
//! `lattice outcome` posts through the same terminal span. The entries'
//! timestamps, model and token usage become the span's start and end,
//! `gen_ai.request.model` and the token counts.
//!
//! @joestump 01/01/2027 - Added with issue #26.
//! @joestump 01/01/2027 - Review of #28: a clean end is `unknown` plus
//!   `ended_cleanly`, never an inferred `success`, and `lattice outcome`
//!   posts the outcome external evidence gives.
//! @review-agent 01/01/2027 - Review of #28: a zone behind UTC shifted the
//! instant the wrong way, because the sign was dropped and the offset always
//! subtracted; and the post now carries `hook.timeout_seconds`, since a Stop
//! hook with no bound waits on the endpoint instead of on the agent. The span
//! id now comes from the session alone: it had folded in the event's clock,
//! so every firing — even a retry — wrote a second span, and each carried the
//! transcript's whole cumulative usage, which the run then summed.
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use lattice_decision_core::outcome::TaskResult;

use crate::config::{Config, Hook};
use crate::error::{ConfigError, Error};

/// The hook event Claude Code writes to stdin. Fields the runtime adds
/// between versions pass through unread: none of them change the shape.
#[derive(Debug, Clone, Deserialize)]
pub struct HookEvent {
    /// The session the event belongs to. One session is one run.
    pub session_id: String,
    /// The session's transcript, as JSON Lines. Absent or unreadable leaves
    /// the run's facts empty and its outcome unknown.
    pub transcript_path: Option<String>,
    /// The event name: `Stop` after each assistant turn, `SessionEnd` when
    /// the session ends.
    pub hook_event_name: Option<String>,
}

/// What the transcript says about the run: when it began and ended, the
/// model that served it, the tokens it spent, and how the task ended.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptFacts {
    /// The first entry's timestamp, nanoseconds since the epoch.
    pub start_ns: Option<u128>,
    /// The last entry's timestamp, nanoseconds since the epoch.
    pub end_ns: Option<u128>,
    /// The model of the last assistant message that was not synthetic.
    pub model: Option<String>,
    /// Input tokens summed over the messages that reported usage: the plain
    /// input plus the cache writes and reads, all of which the model read.
    /// Absent when no message reported usage.
    pub tokens_input: Option<u64>,
    /// Output tokens summed over the messages that reported usage.
    pub tokens_output: Option<u64>,
    /// How the task ended: failure when the last assistant or user entry is
    /// an API error entry, unknown when it is either and clean — a session
    /// that simply stopped is not evidence of success — and unknown when the
    /// transcript holds neither.
    pub outcome: TaskResult,
    /// Whether the session ended without an API error: the fact recorded
    /// beside an `unknown` outcome, for judges and later evidence.
    pub ended_cleanly: bool,
}

impl Default for TranscriptFacts {
    fn default() -> Self {
        Self {
            start_ns: None,
            end_ns: None,
            model: None,
            tokens_input: None,
            tokens_output: None,
            outcome: TaskResult::Unknown,
            ended_cleanly: false,
        }
    }
}

/// Reads one transcript. An unreadable file leaves the facts empty rather
/// than failing the hook: a marker still attributes the run to its agent
/// and session even when the transcript cannot be read.
pub fn read_transcript(path: &Path) -> TranscriptFacts {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "the hook could not read the transcript");
            return TranscriptFacts::default();
        }
    };
    let mut facts = TranscriptFacts::default();
    let mut tokens_input = 0u64;
    let mut tokens_output = 0u64;
    let mut usage_seen = false;
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = entry
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(stamp) = entry.get("timestamp").and_then(Value::as_str)
            && let Some(ns) = parse_timestamp(stamp)
        {
            if facts.start_ns.is_none() {
                facts.start_ns = Some(ns);
            }
            facts.end_ns = Some(ns);
        }
        let message = entry.get("message").unwrap_or(&Value::Null);
        if kind == "assistant" {
            if let Some(model) = message.get("model").and_then(Value::as_str)
                && !model.is_empty()
                && model != "<synthetic>"
            {
                facts.model = Some(model.to_string());
            }
            if let Some(usage) = message.get("usage") {
                usage_seen = true;
                let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or_default();
                tokens_input = tokens_input
                    .saturating_add(count("input_tokens"))
                    .saturating_add(count("cache_creation_input_tokens"))
                    .saturating_add(count("cache_read_input_tokens"));
                tokens_output = tokens_output.saturating_add(count("output_tokens"));
            }
        }
        // The last assistant or user entry decides: an API error entry that
        // ends the session is a failure; a normal end is unknown plus the
        // clean fact, because absence of an error is not evidence of
        // success (ADR-0002).
        if matches!(kind, "assistant" | "user") {
            let api_error = entry.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true);
            facts.outcome = if api_error {
                TaskResult::Failure
            } else {
                TaskResult::Unknown
            };
            facts.ended_cleanly = !api_error;
        }
    }
    if usage_seen {
        facts.tokens_input = Some(tokens_input);
        facts.tokens_output = Some(tokens_output);
    }
    facts
}

/// The trace a session's spans land under, derived once so every producer
/// of the session — the hook and `lattice outcome` alike — posts into the
/// same run.
fn session_trace(session: &str) -> String {
    let digest = Sha256::digest(format!("lattice:run:{session}"));
    let bytes: Vec<u8> = digest.iter().copied().take(16).collect();
    hex(&bytes)
}

/// Builds the OTLP/JSON export for one hook event: one terminal
/// `agent.run` span under the session's trace. The span id is derived from
/// the session alone, so every firing of one session — a retry of the same
/// firing and a later firing both — re-exports that one span, and the
/// store's upsert makes the last transcript view win.
///
/// @review-agent 01/01/2027 - Was folded with the event's nanosecond clock,
/// which made even a retry a second span, against this doc comment's own
/// promise; and each firing carries the transcript's full cumulative usage,
/// so two spans summed to double the tokens. Now every firing is one span.
pub fn build_export(
    event: &HookEvent,
    facts: &TranscriptFacts,
    config: &Config,
    now_ns: u128,
) -> Value {
    let session = event.session_id.as_str();
    let trace_id = session_trace(session);
    // The span id is the digest bytes after the trace's, so it is stable
    // per session and cannot name another session's span.
    let span_bytes: Vec<u8> = Sha256::digest(format!("lattice:run:{session}"))
        .iter()
        .copied()
        .skip(16)
        .take(8)
        .collect();
    let span_id = hex(&span_bytes);
    let start = facts.start_ns.unwrap_or(now_ns);
    // The span ends when the transcript does, or now when the transcript
    // carries no timestamp: the hook fires at completion, so now is the
    // latest honest end.
    let end = facts.end_ns.unwrap_or(now_ns).max(start);
    let attributes = {
        let mut attributes = vec![
            json!({"key": config.eval.agent_attribute, "value": {"stringValue": config.hook.agent}}),
            json!({"key": config.eval.run_attribute, "value": {"stringValue": session}}),
            json!({"key": config.eval.outcome_attribute, "value": {"stringValue": crate::otel::task_result_name(facts.outcome)}}),
            json!({"key": crate::otel::SESSION_ATTRIBUTE, "value": {"stringValue": session}}),
            json!({"key": "lattice.eval.ended_cleanly", "value": {"boolValue": facts.ended_cleanly}}),
        ];
        if let Some(model) = &facts.model {
            attributes
                .push(json!({"key": "gen_ai.request.model", "value": {"stringValue": model}}));
        }
        if let Some(tokens) = facts.tokens_input {
            attributes.push(json!({"key": "gen_ai.usage.input_tokens", "value": {"intValue": tokens.to_string()}}));
        }
        if let Some(tokens) = facts.tokens_output {
            attributes.push(json!({"key": "gen_ai.usage.output_tokens", "value": {"intValue": tokens.to_string()}}));
        }
        attributes
    };
    json!({
        "resourceSpans": [{
            "resource": {"attributes": [
                {"key": "service.name", "value": {"stringValue": config.hook.agent}},
            ]},
            "scopeSpans": [{
                "scope": {"name": "lattice.hook"},
                "spans": [{
                    "traceId": trace_id,
                    "spanId": span_id,
                    "name": "agent.run",
                    "kind": 1,
                    "startTimeUnixNano": start.to_string(),
                    "endTimeUnixNano": end.to_string(),
                    "status": {"code": if facts.outcome == TaskResult::Failure { 2 } else { 1 }},
                    "attributes": attributes,
                }],
            }],
        }],
    })
}

/// Builds the export `lattice outcome` posts: a terminal `agent.run` span
/// under the session's trace, carrying the outcome external evidence gives
/// the run — a Switchboard complete, a merged PR, CI green — so it lands in
/// the run the hook's marker names.
///
/// @review-agent 01/01/2027 - It is a second span, not the hook's one: its
///   id is fresh per clock, so "the same span as the hook's" was never true
///   of a post at another instant, and on the hook's own span a re-export
///   would have overwritten the transcript's measures with none.
pub fn outcome_export(run_id: &str, result: TaskResult, config: &Config, now_ns: u128) -> Value {
    let digest = Sha256::digest(format!("{run_id}|outcome|{now_ns}"));
    let span_bytes: Vec<u8> = digest.iter().copied().take(8).collect();
    json!({
        "resourceSpans": [{
            "resource": {"attributes": [
                {"key": "service.name", "value": {"stringValue": config.hook.agent}},
            ]},
            "scopeSpans": [{
                "scope": {"name": "lattice.hook"},
                "spans": [{
                    "traceId": session_trace(run_id),
                    "spanId": hex(&span_bytes),
                    "name": "agent.run",
                    "kind": 1,
                    "startTimeUnixNano": now_ns.to_string(),
                    "endTimeUnixNano": now_ns.to_string(),
                    // A failed task is not an errored export: the marker's
                    // attribute says how the run ended, telemetry error says
                    // whether the pipeline itself broke. A code 2 here would
                    // project as `telemetry_error` on evidence alone, which
                    // the spec keeps independent of the outcome.
                    // @review-agent 01/01/2027 - Review of #28: was code 2
                    // for a failure, so `lattice outcome <run> failure` read
                    // as a broken export and polluted the error measures.
                    "status": {"code": 1},
                    "attributes": [
                        {"key": config.eval.agent_attribute, "value": {"stringValue": config.hook.agent}},
                        {"key": config.eval.run_attribute, "value": {"stringValue": run_id}},
                        {"key": config.eval.outcome_attribute, "value": {"stringValue": crate::otel::task_result_name(result)}},
                        {"key": crate::otel::SESSION_ATTRIBUTE, "value": {"stringValue": run_id}},
                    ],
                }],
            }],
        }],
    })
}

/// Posts one export to the receiver's `/v1/traces` and returns the status
/// code. A refusal outside `2xx` is an error carrying the body, because the
/// run was asked to land and did not.
pub async fn post(hook: &Hook, body: &Value) -> Result<u16, Error> {
    let url = format!("{}/v1/traces", hook.endpoint.trim_end_matches('/'));
    // A Stop hook runs while the agent waits on it, so an endpoint that takes
    // the connection and never answers has to fail rather than hold the
    // session open. Zero is refused the way the embedding client refuses it.
    if hook.timeout_seconds == 0 {
        return Err(Error::Config {
            source: ConfigError::Invalid {
                setting: "hook.timeout_seconds",
                message: "timeout_seconds must be above zero".to_string(),
            },
        });
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(hook.timeout_seconds))
        .build()
        .map_err(|error| Error::Upstream(format!("{url}: {error}")))?;
    let mut request = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(body);
    if let Some(token) = hook.token.as_deref() {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|error| Error::Upstream(format!("{url}: {error}")))?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(status);
    }
    let text = response.text().await.unwrap_or_default();
    Err(Error::Upstream(format!("answered {status}: {text}")))
}

/// What one hook firing posted, for the line it prints on stdout.
#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    /// The trace the run landed under.
    pub trace_id: String,
    /// The span this firing wrote.
    pub span_id: String,
    /// The outcome marker, in the words the graph holds.
    pub outcome: &'static str,
    /// The receiver's answer.
    pub status: u16,
}

/// Posts the outcome external evidence gives a run, as the terminal span:
/// what `lattice outcome` does after a Switchboard complete, a merged PR or
/// CI green on the head.
pub async fn post_outcome(
    run_id: &str,
    result: TaskResult,
    config: &Config,
) -> Result<Summary, Error> {
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let body = outcome_export(run_id, result, config, now_ns);
    let trace_id = body
        .pointer("/resourceSpans/0/scopeSpans/0/spans/0/traceId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let span_id = body
        .pointer("/resourceSpans/0/scopeSpans/0/spans/0/spanId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let status = post(&config.hook, &body).await?;
    Ok(Summary {
        trace_id,
        span_id,
        outcome: crate::otel::task_result_name(result),
        status,
    })
}

/// One hook firing, end to end: read the event from stdin's bytes, fold the
/// transcript into facts, build the export and post it.
pub async fn run(input: &[u8], config: &Config) -> Result<Summary, Error> {
    let event: HookEvent = serde_json::from_slice(input)
        .map_err(|error| Error::BodyRefused(format!("hook event: {error}")))?;
    let facts = match event.transcript_path.as_deref() {
        Some(path) => read_transcript(Path::new(path)),
        None => TranscriptFacts::default(),
    };
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let body = build_export(&event, &facts, config, now_ns);
    let trace_id = body
        .pointer("/resourceSpans/0/scopeSpans/0/spans/0/traceId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let span_id = body
        .pointer("/resourceSpans/0/scopeSpans/0/spans/0/spanId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let status = post(&config.hook, &body).await?;
    Ok(Summary {
        trace_id,
        span_id,
        outcome: crate::otel::task_result_name(facts.outcome),
        status,
    })
}

/// Lowercase hex of bytes, the spelling OTLP/JSON uses for ids.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Reads a transcript timestamp — `2027-01-01T16:19:16.706Z`, with optional
/// fractional seconds and a `Z` or `±HH:MM` zone — as nanoseconds since the
/// epoch. Anything else is `None`.
pub fn parse_timestamp(text: &str) -> Option<u128> {
    let (date, rest) = text.split_once('T')?;
    let (year, month, day) = parse_date(date)?;
    // The zone is the last sign in the time; the clock itself uses colons.
    let rest = rest.strip_suffix('Z').unwrap_or(rest);
    let (time, zone) = match rest.rfind(['+', '-']) {
        Some(sign) => rest.split_at(sign),
        None => (rest, ""),
    };
    let (hour, minute, second, nano) = parse_clock(time)?;
    // The sign belongs to the offset: `+01:00` means the wall clock is ahead
    // of UTC, so the instant is earlier, and `-05:00` means behind, so the
    // instant is later. Dropping the sign shifts a timestamp by twice the
    // offset the wrong way, which puts every Detroit entry ten hours off.
    let (offset, offset_hours, offset_minutes) = if zone.is_empty() {
        (1i64, 0i64, 0i64)
    } else {
        let (sign, digits) = zone.split_at(1);
        let (hours, minutes) = digits.split_once(':')?;
        (
            if sign == "-" { -1 } else { 1 },
            hours.parse().ok()?,
            minutes.parse().ok()?,
        )
    };
    let days = days_from_civil(year, month, day);
    let zone_seconds = offset
        .saturating_mul(offset_hours.saturating_mul(3_600))
        .saturating_add(offset.saturating_mul(offset_minutes.saturating_mul(60)));
    let seconds = days
        .saturating_mul(86_400)
        .saturating_add(hour.saturating_mul(3_600))
        .saturating_add(minute.saturating_mul(60))
        .saturating_add(second)
        .saturating_sub(zone_seconds);
    // Before the epoch would be a negative duration; clamp to zero rather
    // than wrap, because no transcript begins there.
    let nanos = u128::try_from(seconds.max(0))
        .unwrap_or_default()
        .saturating_mul(1_000_000_000);
    Some(nanos.saturating_add(nano))
}

/// Reads a `YYYY-MM-DD` date.
fn parse_date(text: &str) -> Option<(i64, i64, i64)> {
    let mut parts = text.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || month == 0 || month > 12 || day == 0 || day > 31 {
        return None;
    }
    Some((year, month, day))
}

/// Reads an `HH:MM:SS[.frac]` clock. The fraction is fractional seconds,
/// read to nanoseconds; anything past the ninth digit is dropped.
fn parse_clock(text: &str) -> Option<(i64, i64, i64, u128)> {
    let (time, fraction) = match text.split_once('.') {
        Some((time, fraction)) => (time, fraction),
        None => (text, ""),
    };
    let mut parts = time.split(':');
    let hour: i64 = parts.next()?.parse().ok()?;
    let minute: i64 = parts.next()?.parse().ok()?;
    let second: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let scales: [u128; 9] = [
        100_000_000,
        10_000_000,
        1_000_000,
        100_000,
        10_000,
        1_000,
        100,
        10,
        1,
    ];
    let mut nano: u128 = 0;
    for (index, byte) in fraction.bytes().take(9).enumerate() {
        if !byte.is_ascii_digit() {
            return None;
        }
        let scale = scales.get(index).copied().unwrap_or(1);
        nano = nano.saturating_add(u128::from(byte.saturating_sub(b'0')).saturating_mul(scale));
    }
    Some((hour, minute, second, nano))
}

/// Days from 1970-01-01 to the given civil date, the algorithm RFC 8601
/// dates are usually converted with.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 {
        year.saturating_sub(1)
    } else {
        year
    };
    let era = if year >= 0 {
        year
    } else {
        year.saturating_sub(399)
    }
    .saturating_div(400);
    let year_of_era = year.saturating_sub(era.saturating_mul(400));
    let month = if month > 2 {
        month.saturating_sub(3)
    } else {
        month.saturating_add(9)
    };
    let day_of_year = (153i64.saturating_mul(month))
        .saturating_add(2)
        .saturating_div(5)
        .saturating_add(day)
        .saturating_sub(1);
    let day_of_era = year_of_era
        .saturating_mul(365)
        .saturating_add(year_of_era.saturating_div(4))
        .saturating_sub(year_of_era.saturating_div(100))
        .saturating_add(day_of_year);
    era.saturating_mul(146_097)
        .saturating_add(day_of_era)
        .saturating_sub(719_468)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_read_as_nanoseconds_since_the_epoch() {
        // 2027-01-01T00:00:00Z is 20819 days after the epoch.
        assert_eq!(
            parse_timestamp("2027-01-01T00:00:00Z"),
            Some(20819 * 86_400 * 1_000_000_000)
        );
        assert_eq!(
            parse_timestamp("2027-01-01T16:19:16.706Z"),
            Some((20819 * 86_400 + 16 * 3600 + 19 * 60 + 16) * 1_000_000_000 + 706_000_000)
        );
        // A zone shifts the instant, not the wall clock.
        assert_eq!(
            parse_timestamp("2027-01-01T01:00:00+01:00"),
            Some(20819 * 86_400 * 1_000_000_000)
        );
        assert_eq!(
            parse_timestamp("2027-01-01T02:00:00+02:00"),
            parse_timestamp("2027-01-01T00:00:00Z")
        );
        // Behind UTC the wall clock is earlier than the instant. Detroit in
        // winter is -05:00, so 05:00 there is 10:00 in UTC.
        assert_eq!(
            parse_timestamp("2027-01-01T05:00:00-05:00"),
            Some((20819 * 86_400 + 10 * 3600) * 1_000_000_000)
        );
        assert_eq!(
            parse_timestamp("2027-01-01T23:30:00-01:30"),
            parse_timestamp("2027-01-02T01:00:00Z")
        );
        // A zero offset is the same instant as `Z`, either sign.
        assert_eq!(
            parse_timestamp("2027-01-01T00:00:00+00:00"),
            parse_timestamp("2027-01-01T00:00:00Z")
        );
        assert_eq!(
            parse_timestamp("2027-01-01T00:00:00-00:00"),
            parse_timestamp("2027-01-01T00:00:00Z")
        );
        // No fractional seconds, and a fraction longer than nanoseconds.
        assert_eq!(parse_timestamp("1970-01-01T00:00:01Z"), Some(1_000_000_000));
        assert_eq!(
            parse_timestamp("1970-01-01T00:00:00.123456789012Z"),
            Some(123_456_789)
        );
        for bad in [
            "",
            "2027-01-01",
            "2027-13-01T00:00:00Z",
            "2027-01-01T25:00:00Z",
            "2027-01-01T00:00:00.5xZ",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_last_assistant_or_user_entry_decides() {
        let dir = std::env::temp_dir().join(format!("lattice-hook-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("transcript.jsonl");

        // A clean session ends in success, with the first and last entry's
        // timestamps, the last real model and the summed usage.
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"user","timestamp":"2027-01-01T10:00:00Z","message":{"role":"user"}}"#,
                "\n",
                r#"{"type":"assistant","timestamp":"2027-01-01T10:00:05Z","message":{"model":"claude-opus-5-6","usage":{"input_tokens":10,"cache_creation_input_tokens":20,"cache_read_input_tokens":30,"output_tokens":5},"content":[]}}"#,
                "\n",
                r#"{"type":"user","timestamp":"2027-01-01T10:01:00Z","message":{"role":"user"}}"#,
                "\n",
                r#"{"type":"assistant","timestamp":"2027-01-01T10:01:05Z","message":{"model":"claude-opus-5-6","usage":{"input_tokens":1,"output_tokens":2},"content":[]}}"#,
                "\n",
                r#"not json"#,
                "\n",
            ),
        )
        .unwrap();
        let facts = read_transcript(&path);
        // A clean end is unknown plus the clean fact: a session that simply
        // stopped is not evidence that the task succeeded (ADR-0002).
        assert_eq!(facts.outcome, TaskResult::Unknown);
        assert!(facts.ended_cleanly);
        assert_eq!(
            facts.start_ns,
            Some(20819 * 86_400 * 1_000_000_000 + 10 * 3600 * 1_000_000_000)
        );
        assert_eq!(
            facts.end_ns,
            Some(20819 * 86_400 * 1_000_000_000 + (10 * 3600 + 60 + 5) * 1_000_000_000)
        );
        assert_eq!(facts.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(facts.tokens_input, Some(61));
        assert_eq!(facts.tokens_output, Some(7));

        // The same session, but the run ends on an API error entry.
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"assistant","timestamp":"2027-01-01T10:00:05Z","message":{"model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0},"content":[]},"isApiErrorMessage":true}"#,
                "\n",
            ),
        )
        .unwrap();
        let facts = read_transcript(&path);
        assert_eq!(facts.outcome, TaskResult::Failure);
        assert!(!facts.ended_cleanly, "an API error is not a clean end");
        assert_eq!(facts.model, None, "a synthetic message names no model");

        // An error mid-run that recovered ends clean: the last entry
        // decides.
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"assistant","timestamp":"2027-01-01T10:00:05Z","message":{"model":"m","isApiErrorMessage":true}}"#,
                "\n",
                r#"{"type":"assistant","timestamp":"2027-01-01T10:05:00Z","message":{"model":"m","usage":{"input_tokens":1,"output_tokens":1}}}"#,
                "\n",
            ),
        )
        .unwrap();
        let recovered = read_transcript(&path);
        assert_eq!(recovered.outcome, TaskResult::Unknown);
        assert!(recovered.ended_cleanly);

        // A transcript with no conversation is unknown and not clean, and
        // an unreadable one leaves the facts empty.
        std::fs::write(&path, r#"{"type":"system","subtype":"informational"}"#).unwrap();
        let silent = read_transcript(&path);
        assert_eq!(silent.outcome, TaskResult::Unknown);
        assert!(!silent.ended_cleanly);
        assert_eq!(
            read_transcript(Path::new("/nonexistent/transcript.jsonl")),
            TranscriptFacts::default()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
