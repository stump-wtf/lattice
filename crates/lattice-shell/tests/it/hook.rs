//! The run-outcome hook, end to end: a Claude Code event on stdin becomes
//! one terminal `agent.run` span, the run lands in the graph with its agent,
//! its session id and the hook's honest `unknown` plus the clean fact, the
//! outcome external evidence gives lands through `lattice outcome`, Claude
//! Code's own spans join the session's run, and two such runs fold into the
//! arms the promotion gate compares.
//!
//! @joestump 01/01/2027 - Added with issue #26.
//! @joestump 01/01/2027 - Review of #28: clean end is unknown plus
//!   `ended_cleanly`, external evidence posts `success`, and the session's
//!   spans join one run.
use axum::http::StatusCode;
use http_body_util::BodyExt;
use lattice_decision_core::outcome::TaskResult;
use lattice_decision_core::promotion::{Baseline, Candidate, Decision, Policy};
use lattice_shell::config::Config;
use lattice_shell::{eval, hook, otel};
use serde_json::Value;
use tower::ServiceExt;

/// A transcript of one clean session: a user prompt, two assistant replies
/// with usage, and a final user entry.
fn clean_transcript() -> String {
    concat!(
        r#"{"type":"user","timestamp":"2027-01-01T10:00:00Z","message":{"role":"user"}}"#,
        "\n",
        r#"{"type":"assistant","timestamp":"2027-01-01T10:00:05Z","message":{"model":"claude-opus-5-6","usage":{"input_tokens":10,"cache_creation_input_tokens":20,"cache_read_input_tokens":30,"output_tokens":5},"content":[]}}"#,
        "\n",
        r#"{"type":"user","timestamp":"2027-01-01T10:01:00Z","message":{"role":"user"}}"#,
        "\n",
        r#"{"type":"assistant","timestamp":"2027-01-01T10:01:05Z","message":{"model":"claude-opus-5-6","usage":{"input_tokens":1,"output_tokens":2},"content":[]}}"#,
        "\n",
    )
    .to_string()
}

/// Posts one export through the router and returns the status and answer.
async fn post_body(app: &lattice_shell::http::App, bytes: Vec<u8>) -> (StatusCode, Value) {
    let response = lattice_shell::http::router(app.clone())
        .oneshot(
            axum::http::Request::post("/v1/traces")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {}", super::common::TOKEN))
                .body(axum::body::Body::from(bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::Body::new(response.into_body())
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let answer: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, answer)
}

/// Runs one hook event through the library and the router, and returns the
/// router's answer. The clock belongs to the firing: a later firing of the
/// same session comes at another instant. @review-agent 01/01/2027 - Added
/// while reviewing #28: with one hard-coded clock the second firing reused
/// the first one's span id, which masked the double count.
async fn post_event(
    app: &lattice_shell::http::App,
    event: &Value,
    now_ns: u128,
) -> (StatusCode, Value) {
    let event: hook::HookEvent = serde_json::from_value(event.clone()).unwrap();
    let facts = match event.transcript_path.as_deref() {
        Some(path) => hook::read_transcript(std::path::Path::new(path)),
        None => hook::TranscriptFacts::default(),
    };
    let body = hook::build_export(&event, &facts, &app.config, now_ns);
    post_body(app, serde_json::to_vec(&body).unwrap()).await
}

#[tokio::test]
async fn a_hook_event_lands_a_marked_run_in_the_graph() {
    let dir = std::env::temp_dir().join(format!("lattice-hook-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let transcript = dir.join("transcript.jsonl");
    std::fs::write(&transcript, clean_transcript()).unwrap();

    let app = super::common::app();
    let event = serde_json::json!({
        "session_id": "session-1",
        "transcript_path": transcript.to_str().unwrap(),
        "cwd": "/tmp",
        "hook_event_name": "Stop",
        "stop_hook_active": false,
    });
    let (status, answer) = post_event(&app, &event, 1_800_000_000_000_000_000).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["traces"], 1, "{answer}");

    let rows = app
        .store
        .query(
            "MATCH (a:Agent)-[:TRIGGERED]->(r:Run)-[:CONTAINS]->(s:Span)
             RETURN a.agent_id, r.run_id, r.task_outcome, r.harness, r.model, s.name, r.tokens_total, \
             s.session_id, s.ended_cleanly
             ORDER BY s.ordinal",
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row[0], "claude-code", "the agent node");
    assert_eq!(row[1], "session-1", "the run is the session");
    // A clean end is unknown plus the clean fact, never an inferred success
    // (ADR-0002).
    assert_eq!(row[2], "unknown", "the hook's honest default");
    assert_eq!(row[3], "claude-code", "service.name is the harness");
    assert_eq!(row[4], "claude-opus-5-6", "the model from the transcript");
    assert_eq!(row[5], "agent.run");
    assert_eq!(row[6], "68", "61 in, 7 out: the summed usage");
    assert_eq!(row[7], "session-1", "the session the spans join on");
    assert_eq!(row[8], "true", "the clean-end fact");

    // The outcome external evidence gives lands through the same terminal
    // span, under the session's trace, so the run takes it.
    let outcome = hook::outcome_export(
        "session-1",
        TaskResult::Success,
        &Config::default(),
        1_800_000_000_000_000_000u128,
    );
    let (status, answer) = post_body(&app, serde_json::to_vec(&outcome).unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let outcome_rows = app
        .store
        .query("MATCH (r:Run) RETURN r.task_outcome, r.run_id")
        .unwrap();
    assert_eq!(outcome_rows.len(), 1);
    assert_eq!(
        outcome_rows[0][0], "success",
        "the evidence set the outcome"
    );
    assert_eq!(outcome_rows[0][1], "session-1");

    // The same session firing again lands in the same run and the same
    // measured span: Stop and SessionEnd are one span keyed on the session,
    // and the firing's cumulative usage refreshes it rather than adding a
    // second copy. @review-agent 01/01/2027 - Added while reviewing #28:
    // the second firing used the same clock as the first, masking the double
    // count; a real firing comes at another instant. The run holds two spans
    // by now — the hook's, with the transcript's measures, and the evidence
    // marker, which carries none — so the count is taken over the spans that
    // report tokens.
    let session_end = serde_json::json!({
        "session_id": "session-1",
        "transcript_path": transcript.to_str().unwrap(),
        "cwd": "/tmp",
        "hook_event_name": "SessionEnd",
        "reason": "other",
    });
    let (status, answer) = post_event(&app, &session_end, 1_800_000_000_060_000_000).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let runs = app.store.query("MATCH (r:Run) RETURN count(r)").unwrap();
    assert_eq!(runs[0][0], "1", "one session is one run: {runs:?}");
    let spans = app
        .store
        .query("MATCH (r:Run)-[:CONTAINS]->(s:Span) RETURN count(s)")
        .unwrap();
    assert_eq!(
        spans[0][0], "2",
        "the hook's span and the marker: {spans:?}"
    );
    let measured = app
        .store
        .query(
            "MATCH (r:Run)-[:CONTAINS]->(s:Span)
             WHERE s.tokens IS NOT NULL
             RETURN count(s)",
        )
        .unwrap();
    assert_eq!(
        measured[0][0], "1",
        "one session is one measured span: {measured:?}"
    );
    let totals = app
        .store
        .query("MATCH (r:Run) RETURN r.tokens_total")
        .unwrap();
    assert_eq!(
        totals[0][0], "68",
        "the cumulative usage is the run's total, not its sum over firings: {totals:?}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_session_ending_on_an_api_error_lands_as_failure() {
    let dir = std::env::temp_dir().join(format!("lattice-hook-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let transcript = dir.join("transcript.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            r#"{"type":"assistant","timestamp":"2027-01-01T10:00:05Z","message":{"model":"claude-opus-5-6","usage":{"input_tokens":3,"output_tokens":1},"content":[]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2027-01-01T10:05:00Z","message":{"model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0},"content":[{"type":"text","text":"API Error: can't reach the API server"}]},"isApiErrorMessage":true}"#,
            "\n",
        ),
    )
    .unwrap();

    let app = super::common::app();
    let event = serde_json::json!({
        "session_id": "session-fail",
        "transcript_path": transcript.to_str().unwrap(),
        "hook_event_name": "SessionEnd",
    });
    let (status, answer) = post_event(&app, &event, 1_800_000_000_000_000_000).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    let rows = app
        .store
        .query(
            "MATCH (r:Run)-[:CONTAINS]->(s:Span)
             RETURN r.task_outcome, s.telemetry_error, s.ended_cleanly",
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], "failure");
    assert_eq!(rows[0][1], "true", "an errored end is an errored span");
    assert_eq!(rows[0][2], "false", "an API error is not a clean end");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn evidence_saying_failure_is_not_a_telemetry_error() {
    // A task can fail without the pipeline breaking: a PR closed without
    // merging is a `failure` outcome and a perfectly healthy export. The
    // outcome marker must carry the failure on its task attribute alone, or
    // the run reads as an errored export and the error measures lie.
    // @review-agent 01/01/2027 - Added while reviewing #28: the marker's
    // span status was `Error` on a failure, which projects as telemetry
    // error, and the spec keeps the two fields independent.
    let app = super::common::app();
    let outcome = hook::outcome_export(
        "session-evidence",
        TaskResult::Failure,
        &Config::default(),
        1_800_000_000_000_000_000u128,
    );
    let (status, answer) = post_body(&app, serde_json::to_vec(&outcome).unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    let runs = app
        .store
        .query(
            "MATCH (r:Run {run_id: 'session-evidence'})
             RETURN r.task_outcome, r.telemetry_error",
        )
        .unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0][0], "failure", "the evidence set the outcome");
    assert_eq!(
        runs[0][1], "false",
        "a failed task is not an errored export: {runs:?}"
    );
    let spans = app
        .store
        .query(
            "MATCH (r:Run {run_id: 'session-evidence'})-[:CONTAINS]->(s:Span)
             RETURN s.telemetry_error",
        )
        .unwrap();
    assert_eq!(spans.len(), 1, "the marker is one span: {spans:?}");
    assert_eq!(
        spans[0][0], "false",
        "the marker span reported no error: {spans:?}"
    );
}

#[tokio::test]
async fn promotion_runs_on_real_hook_data() {
    // Two sessions, both ending clean and then confirmed by the outcome
    // external evidence gives: the baseline under one agent and the
    // candidate under another. The runs are measured from the graph, folded
    // into arms, and compared with the evaluation spec's promotion gate.
    let dir = std::env::temp_dir().join(format!("lattice-hook-promote-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let app = super::common::app();
    let baseline_transcript = dir.join("baseline.jsonl");
    std::fs::write(
        &baseline_transcript,
        concat!(
            r#"{"type":"user","timestamp":"2027-01-01T10:00:00Z","message":{"role":"user"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2027-01-01T10:02:00Z","message":{"model":"claude-opus-5-6","usage":{"input_tokens":100,"output_tokens":50},"content":[]}}"#,
            "\n",
        ),
    )
    .unwrap();
    let candidate_transcript = dir.join("candidate.jsonl");
    std::fs::write(
        &candidate_transcript,
        concat!(
            r#"{"type":"user","timestamp":"2027-01-01T11:00:00Z","message":{"role":"user"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2027-01-01T11:01:30Z","message":{"model":"claude-opus-5-6","usage":{"input_tokens":100,"output_tokens":50},"content":[]}}"#,
            "\n",
        ),
    )
    .unwrap();

    let mut baseline_config = Config::default();
    baseline_config.hook.agent = "crush".to_string();
    let candidate_config = Config::default();

    // The hook's export lands the run with its honest unknown; the outcome
    // export posts the success the evidence gives, under the same trace, so
    // the run takes it.
    let ingest = |config: &Config, session: &str, transcript: &std::path::Path| {
        let event = hook::HookEvent {
            session_id: session.to_string(),
            transcript_path: Some(transcript.to_string_lossy().into_owned()),
            hook_event_name: Some("SessionEnd".to_string()),
        };
        let facts = hook::read_transcript(transcript);
        let now_ns = facts.end_ns.unwrap_or(1_800_000_000_000_000_000u128);
        let body = hook::build_export(&event, &facts, config, now_ns);
        let decoded = otel::decode(&serde_json::to_vec(&body).unwrap()).unwrap();
        let trace = &otel::group(&decoded, &config.eval)[0];
        assert_eq!(trace.outcome, TaskResult::Unknown);
        app.store.write_trace(trace, None).unwrap();

        let outcome = hook::outcome_export(session, TaskResult::Success, config, now_ns);
        let decoded = otel::decode(&serde_json::to_vec(&outcome).unwrap()).unwrap();
        let trace = &otel::group(&decoded, &config.eval)[0];
        assert_eq!(trace.outcome, TaskResult::Success);
        app.store.write_trace(trace, None).unwrap();

        let trace_hex: String = trace
            .id
            .bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        (trace_hex, trace.spans.len(), decoded)
    };

    let (baseline_trace, baseline_spans, baseline_decoded) =
        ingest(&baseline_config, "session-base", &baseline_transcript);
    let (candidate_trace, candidate_spans, candidate_decoded) =
        ingest(&candidate_config, "session-cand", &candidate_transcript);
    assert_eq!(baseline_spans, 1);
    assert_eq!(candidate_spans, 1);

    // Each run is judged by the deterministic judge over the outcome span,
    // and the verdict is persisted, so the fold has quality to read back.
    for trace_hex in [&baseline_trace, &candidate_trace] {
        let decoded = if trace_hex == &baseline_trace {
            &baseline_decoded
        } else {
            &candidate_decoded
        };
        let trace = otel::group(decoded, &Config::default().eval).remove(0);
        let outcome = eval::derive_outcome(otel::observe(&trace), trace.outcome);
        let (judge, score) = eval::deterministic_judge(&outcome);
        let evaluation = eval::build_evaluation(
            judge,
            1,
            score,
            vec![0],
            "the deterministic judge scored the run".to_string(),
            1,
        )
        .unwrap();
        eval::persist_evaluation(&app.store, &evaluation, trace_hex).unwrap();
    }

    let baseline = eval::measure(&app.store, &baseline_trace).unwrap();
    let candidate = eval::measure(&app.store, &candidate_trace).unwrap();
    assert_eq!(baseline.outcome, TaskResult::Success);
    assert_eq!(candidate.outcome, TaskResult::Success);
    assert_eq!(baseline.tokens, Some(150));
    assert_eq!(candidate.tokens, Some(150));
    assert_eq!(baseline.quality, Some(1.0));
    assert_eq!(candidate.quality, Some(1.0));
    // The baseline ran two minutes; the candidate, ninety seconds.
    assert_eq!(baseline.latency_ns, 120_000_000_000);
    assert_eq!(candidate.latency_ns, 90_000_000_000);

    let policy = Policy {
        min_success_rate: 0.9,
        max_quality_drop: 0.05,
        max_latency_rise: 0.1,
        max_token_rise: 0.1,
    };
    let baseline_arm = eval::fold_arm(&[baseline]);
    let candidate_arm = eval::fold_arm(&[candidate]);
    let decision = eval::decide(
        &policy,
        &Baseline {
            arm: baseline_arm,
            judge_calibrated: true,
        },
        &Candidate {
            arm: candidate_arm,
            task: TaskResult::Success,
        },
    );
    assert_eq!(decision, Decision::Promote, "REQ-003 on real data");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn claude_code_spans_join_the_sessions_run() {
    // Claude Code's own exporter sends spans under its own trace ids, each
    // carrying `session.id`. The hook posts the session's terminal span
    // under a trace derived from the session; the join hangs every span of
    // the session on the run the marker names. A writer that sends no
    // session id is ingested unchanged, in its own run.
    let dir = std::env::temp_dir().join(format!("lattice-hook-join-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let transcript = dir.join("transcript.jsonl");
    std::fs::write(&transcript, clean_transcript()).unwrap();

    let app = super::common::app();
    // Claude Code-shaped spans: an interaction, the model request beneath
    // it, and a tool execution. One resource, `service.name` the runtime.
    let claude_code = serde_json::json!({
        "resourceSpans": [{
            "resource": {"attributes": [
                {"key": "service.name", "value": {"stringValue": "claude-code"}},
            ]},
            "scopeSpans": [{"scope": {"name": "com.anthropic.claude_code"}, "spans": [
                {
                    "traceId": "aa02030405060708090a0b0c0d0e0f10",
                    "spanId": "bb02030405060708",
                    "name": "claude_code.interaction",
                    "kind": 1,
                    "startTimeUnixNano": "100",
                    "endTimeUnixNano": "900",
                    "attributes": [
                        {"key": "session.id", "value": {"stringValue": "session-cc"}},
                        {"key": "span.type", "value": {"stringValue": "claude_code.interaction"}},
                    ],
                },
                {
                    "traceId": "aa02030405060708090a0b0c0d0e0f10",
                    "spanId": "bb02030405060709",
                    "parentSpanId": "bb02030405060708",
                    "name": "claude_code.llm_request",
                    "kind": 3,
                    "startTimeUnixNano": "120",
                    "endTimeUnixNano": "800",
                    "attributes": [
                        {"key": "session.id", "value": {"stringValue": "session-cc"}},
                        {"key": "gen_ai.request.model", "value": {"stringValue": "claude-opus-5-6"}},
                        {"key": "gen_ai.usage.input_tokens", "value": {"intValue": "100"}},
                        {"key": "gen_ai.usage.output_tokens", "value": {"intValue": "50"}},
                    ],
                },
                {
                    "traceId": "aa02030405060708090a0b0c0d0e0f10",
                    "spanId": "bb0203040506070a",
                    "parentSpanId": "bb02030405060708",
                    "name": "claude_code.tool.execution",
                    "kind": 1,
                    "startTimeUnixNano": "130",
                    "endTimeUnixNano": "700",
                    "attributes": [
                        {"key": "session.id", "value": {"stringValue": "session-cc"}},
                        {"key": "tool_name", "value": {"stringValue": "Bash"}},
                    ],
                },
            ]}],
        }],
    });
    let (status, answer) = post_body(&app, serde_json::to_vec(&claude_code).unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    // The hook fires for the same session.
    let event = serde_json::json!({
        "session_id": "session-cc",
        "transcript_path": transcript.to_str().unwrap(),
        "hook_event_name": "SessionEnd",
    });
    let (status, answer) = post_event(&app, &event, 1_800_000_000_000_000_000).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    // One run carries the session: the one the marker names, holding both
    // Claude Code's spans and the hook's.
    let joined = app
        .store
        .query(
            "MATCH (r:Run {run_id: 'session-cc'})-[:CONTAINS]->(s:Span)
             RETURN count(DISTINCT r), count(s)",
        )
        .unwrap();
    assert_eq!(joined, [["1", "4"]], "one run with both: {joined:?}");
    let names = app
        .store
        .query(
            "MATCH (r:Run {run_id: 'session-cc'})-[:CONTAINS]->(s:Span)
             RETURN s.name ORDER BY s.name",
        )
        .unwrap();
    let names: Vec<&str> = names.iter().map(|row| row[0].as_str()).collect();
    assert_eq!(
        names,
        [
            "agent.run",
            "claude_code.interaction",
            "claude_code.llm_request",
            "claude_code.tool.execution",
        ],
        "the session's spans and the hook's share the run"
    );

    // The measures fold from the joined spans: the hook's usage and Claude
    // Code's request usage together.
    let trace_hex = app
        .store
        .query("MATCH (r:Run {run_id: 'session-cc'}) RETURN r.trace_id")
        .unwrap();
    let measured = eval::measure(&app.store, &trace_hex[0][0]).unwrap();
    assert_eq!(
        measured.tokens,
        Some(218),
        "68 from the hook, 150 from Claude Code"
    );

    // A writer that sends no session id is ingested unchanged: its own run,
    // no session to join on.
    let switchman_ish = serde_json::json!({
        "resourceSpans": [{
            "resource": {"attributes": [
                {"key": "service.name", "value": {"stringValue": "switchman"}},
            ]},
            "scopeSpans": [{"spans": [
                {
                    "traceId": "cc02030405060708090a0b0c0d0e0f10",
                    "spanId": "dd02030405060708",
                    "name": "chat claude-opus-5-6",
                    "kind": 2,
                    "startTimeUnixNano": "100",
                    "endTimeUnixNano": "900",
                    "attributes": [
                        {"key": "gen_ai.request.model", "value": {"stringValue": "claude-opus-5-6"}},
                    ],
                },
            ]}],
        }],
    });
    let (status, answer) = post_body(&app, serde_json::to_vec(&switchman_ish).unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let runs = app.store.query("MATCH (r:Run) RETURN count(r)").unwrap();
    // Three runs: Claude Code's own trace, the session's run that the hook's
    // marker names, and the writer's own trace.
    assert_eq!(runs[0][0], "3", "three traces, three runs: {runs:?}");
    let unjoined = app
        .store
        .query(
            "MATCH (r:Run {trace_id: 'cc02030405060708090a0b0c0d0e0f10'})
             RETURN r.run_id, r.task_outcome",
        )
        .unwrap();
    assert_eq!(
        unjoined,
        [["null", "unknown"]],
        "ingested unchanged: {unjoined:?}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_hook_post_that_never_answers_gives_up() {
    // A receiver that takes the connection and never answers is the shape of
    // one that is up but wedged. `lattice hook` runs inside the agent's turn,
    // so the post has to give up on its own bound instead of holding the
    // session open. @review-agent 01/01/2027 - Added while reviewing #28.
    use std::time::Duration;
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((stream, _)) = server.accept().await {
            tokio::spawn(async move {
                let _held = stream;
                tokio::time::sleep(Duration::from_secs(120)).await;
            });
        }
    });

    let mut config = Config::default();
    config.hook.endpoint = endpoint;
    config.hook.timeout_seconds = 1;

    let input = serde_json::to_vec(&serde_json::json!({
        "session_id": "session-slow",
        "hook_event_name": "Stop",
    }))
    .unwrap();
    // Wrapped so the check fails on a build with no bound at all rather than
    // hanging the suite.
    let outcome = tokio::time::timeout(Duration::from_secs(20), hook::run(&input, &config))
        .await
        .expect("the post gives up on its own bound");
    let error = match outcome {
        Ok(summary) => panic!("the post landed on a server that never answered: {summary:?}"),
        Err(error) => error,
    };
    assert_eq!(error.exit(), 1, "a silent endpoint is not a blocking error");
    assert!(format!("{error}").contains("the run endpoint"), "{error}");
}

#[tokio::test]
async fn a_zero_timeout_is_refused_before_anything_is_sent() {
    // @review-agent 01/01/2027 - Added while reviewing #28.
    let mut config = Config::default();
    config.hook.timeout_seconds = 0;
    let error = hook::post(&config.hook, &serde_json::json!({}))
        .await
        .expect_err("zero is refused, the way the embedding client refuses it");
    assert_eq!(error.exit(), 2, "a bad setting is a config failure");
    // The client message is fixed; the setting is the cause only stderr sees.
    let cause = std::error::Error::source(&error)
        .map(|cause| cause.to_string())
        .unwrap_or_default();
    assert!(cause.contains("timeout_seconds"), "{cause}");
}
