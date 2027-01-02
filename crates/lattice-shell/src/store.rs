//! The Engram adapter. Everything the binary knows about the graph lives
//! here: opening the database, the schema, and the one write path. The
//! schema is the proposal's seven node types; this scaffold lands the four
//! the first milestone needs (`Agent`, `Run`, `Span`, `Evaluation`) and
//! leaves `DatasetItem`, `Skill` and `Experiment` to the changes that use
//! them, so no label is created before anything writes it.
//!
//! The graph is a projection. Raw exports are not stored: a span's
//! attributes it was not projected on are lost, as in any projection, and
//! the source of truth for "what happened" stays with the runtime that
//! emitted the trace.
//!
//! @joestump-agent 12/26/2026 - Engram is embedded in-process, per its
//!   embedding docs; the crate is not on crates.io, so it is a git
//!   dependency pinned by tag in the workspace manifest.
//!
//! @joestump 12/26/2026 - A trace split over several exports keeps its
//!   markers, and a run records its telemetry error: both were fixed by the
//!   first export and never updated. Spans carry the `ordinal` a citation
//!   names; without it no `CITES` edge was ever written. Absent tokens and an
//!   abstaining judge's score are absent, not zero.
//!
//! @joestump 12/29/2026 - Kept message attributes are serialized as JSON on
//!   their span for later judges. Stripped values create no content property,
//!   and stored content remains until the operator deletes the data directory.
//! @joestump 12/29/2026 - A run records the name of the writer that most
//!   recently sent an export for it. The token value never reaches the store.
//!
//! @joestump-agent 12/30/2026 - Added with issue #5: the run describes
//!   itself. Model, harness and error type are set from the export that
//!   carries them and never cleared by one that does not; tokens, duration
//!   and span counts fold from every span the run holds, in arrival order,
//!   so a trace split over exports keeps one set of totals and a repeat
//!   export recomputes the same ones in place.
//!
//! @joestump-agent 12/30/2026 - Added with issue #7: the startup schema
//!   carries a vector index over the run's embedding and a BM25 fulltext
//!   index over its error type and attribute text, and every write folds
//!   the run's text (`search_text`) beside its other facts, read back so a
//!   split trace keeps the text of every export.
//!
//! @joestump 01/01/2027 - Review of #28: spans carry the session id and the
//!   clean-end fact they were sent with, and every write joins the spans of
//!   a session into the runs already carrying that session as their run id,
//!   so Claude Code's own spans land beside the hook's marker in one run.
//!   Writers that send no session id are ingested unchanged.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use engram::{Database, Error as EngramError, Options, Param};
use lattice_decision_core::outcome::TaskResult;

/// The schema, as one statement list run at startup. Constraints are
/// idempotent (`IF NOT EXISTS`), so a restart on an existing directory is
/// safe. `Run` is keyed on its trace, so a re-exported trace merges into the
/// one run rather than making a second one. The vector index covers the
/// embedding `ai.text.embed` writes on each run (`http::embed_runs`); the
/// fulltext index scores BM25 by default and covers the error type beside
/// the run's folded text.
pub const SCHEMA: &str = "
CREATE CONSTRAINT span_identity IF NOT EXISTS FOR (s:Span) REQUIRE (s.trace_id, s.span_id) IS UNIQUE;
CREATE CONSTRAINT run_identity IF NOT EXISTS FOR (r:Run) REQUIRE r.trace_id IS UNIQUE;
CREATE CONSTRAINT evaluation_identity IF NOT EXISTS FOR (e:Evaluation) REQUIRE e.evaluation_id IS UNIQUE;
CREATE VECTOR INDEX run_embedding IF NOT EXISTS FOR (r:Run) ON r.embedding;
CREATE FULLTEXT INDEX run_text IF NOT EXISTS FOR (r:Run) ON EACH [r.error_type, r.search_text];
";

/// An open database. Clone-cheap: every clone is the same database.
#[derive(Clone)]
pub struct Store {
    database: Database,
    embedder: &'static str,
    writer: Arc<Mutex<()>>,
}

impl Store {
    /// Opens a database at `path`, or in memory when `None`, with the
    /// default embedding backend: the in-process hash embedder. In-memory
    /// is for tests: nothing survives the close.
    pub fn open(path: Option<&std::path::Path>) -> Result<Self, EngramError> {
        Self::open_with(path, None)
    }

    /// Opens a database at `path`, or in memory when `None`, installing the
    /// embedding backend `model` names: a directory of built-in model files,
    /// or the in-process hash embedder when `None`.
    pub fn open_with(
        path: Option<&std::path::Path>,
        model: Option<&std::path::Path>,
    ) -> Result<Self, EngramError> {
        let options = match path {
            Some(path) => Options::durable(path),
            None => Options::in_memory(),
        };
        let (options, embedder) = crate::embedding::install(options, model)?;
        let database = Database::open(options)?;
        let store = Self {
            database,
            embedder,
            writer: Arc::default(),
        };
        store.migrate()?;
        Ok(store)
    }

    /// The name `ai.text.embed` statements on this store call: the built-in
    /// model's when a model directory was given, the hash embedder's
    /// otherwise.
    pub fn embedder(&self) -> &'static str {
        self.embedder
    }

    /// Applies the schema.
    fn migrate(&self) -> Result<(), EngramError> {
        let mut session = self.database.session()?;
        for statement in SCHEMA.split(';') {
            let statement = statement.trim();
            if !statement.is_empty() {
                let result = session.run(statement, ())?;
                result.summary();
            }
        }
        Ok(())
    }

    /// Closes the database, waiting for every thread to stop.
    pub fn close(&self) -> Result<(), EngramError> {
        self.database.close()?;
        Ok(())
    }

    /// A session for the caller that drives it. Engram's session hands work
    /// to the engine threads and blocks the caller for the reply, so a
    /// caller that drives one across many statements belongs on a blocking
    /// task, as the receiver's projection is.
    pub fn session(&self) -> Result<engram::Session, EngramError> {
        self.database.session()
    }

    /// Writes one trace's projection. A span already present is left as it
    /// is, so a duplicate export changes nothing.
    ///
    /// A trace may arrive over several exports, and the root span, which
    /// carries the markers, ends last and so usually arrives last. Each
    /// marker is therefore set whenever an export carries it, and never
    /// cleared by one that does not. The error flag only ever goes up: the
    /// core proves that the flag over a split run is the flag over either
    /// part (`lemma_error_flag_composes`).
    ///
    /// Governing: ADR-0002, REQ-001; ADR-0001, REQ-002, REQ-003;
    /// ADR-0004, REQ-003.
    pub fn write_trace(
        &self,
        trace: &super::otel::Trace,
        writer: Option<&str>,
    ) -> Result<Writes, EngramError> {
        let _writing = self.writing();
        let mut session = self.database.session()?;
        let trace_hex = hex(&trace.id.bytes);
        let outcome =
            lattice_decision_core::outcome::derive(&super::otel::observe(trace), trace.outcome);
        let mut written = 0u64;
        let mut duplicates = 0u64;
        let run_result = session.run(
            "MERGE (r:Run {trace_id: $trace})
             ON CREATE SET r.created_at = datetime(),
                           r.task_outcome = 'unknown',
                           r.telemetry_error = false",
            [("trace", Param::from(trace_hex.clone()))],
        )?;
        written = written.saturating_add(run_result.summary().counters.nodes_created);
        if let Some(writer) = writer {
            session.run(
                "MATCH (r:Run {trace_id: $trace}) SET r.writer_name = $writer",
                [
                    ("trace", Param::from(trace_hex.clone())),
                    ("writer", Param::from(writer.to_string())),
                ],
            )?;
        }
        if let Some(agent) = &trace.agent {
            let agent_result = session.run(
                "MATCH (r:Run {trace_id: $trace})
                 MERGE (a:Agent {agent_id: $agent})
                 MERGE (a)-[:TRIGGERED]->(r)",
                [
                    ("trace", Param::from(trace_hex.clone())),
                    ("agent", Param::from(agent.clone())),
                ],
            )?;
            written = written.saturating_add(agent_result.summary().counters.nodes_created);
        }
        if let Some(run) = &trace.run {
            session.run(
                "MATCH (r:Run {trace_id: $trace}) SET r.run_id = $run",
                [
                    ("trace", Param::from(trace_hex.clone())),
                    ("run", Param::from(run.clone())),
                ],
            )?;
        }
        if outcome.task != TaskResult::Unknown {
            session.run(
                "MATCH (r:Run {trace_id: $trace}) SET r.task_outcome = $outcome",
                [
                    ("trace", Param::from(trace_hex.clone())),
                    (
                        "outcome",
                        Param::from(super::otel::task_result_name(outcome.task)),
                    ),
                ],
            )?;
        }
        if outcome.telemetry_error {
            session.run(
                "MATCH (r:Run {trace_id: $trace}) SET r.telemetry_error = true",
                [("trace", Param::from(trace_hex.clone()))],
            )?;
        }
        let mut ordinal = 0i64;
        for row in session.run(
            "MATCH (:Run {trace_id: $trace})-[:CONTAINS]->(s:Span) RETURN count(s)",
            [("trace", Param::from(trace_hex.clone()))],
        )? {
            ordinal = row?.int(0).unwrap_or_default();
        }
        for span in &trace.spans {
            let Some(span_id) = super::otel::parse_span_id(&span.span_id) else {
                continue;
            };
            let tokens = super::otel::tokens(span).and_then(|count| i64::try_from(count).ok());
            let tokens_input =
                super::otel::input_tokens(span).and_then(|count| i64::try_from(count).ok());
            let tokens_output =
                super::otel::output_tokens(span).and_then(|count| i64::try_from(count).ok());
            let kind = super::otel::span_kind_name(span.kind.as_deref());
            let message_content = super::otel::message_content(span);
            let span_session = super::otel::session_id(span);
            let ended_cleanly = super::otel::ended_cleanly(span);
            let statement = session.run(
                "MATCH (r:Run {trace_id: $trace})
                 MERGE (s:Span {trace_id: $trace, span_id: $span})
                 ON CREATE SET s.name = $name,
                               s.start_ns = $start,
                               s.end_ns = $end,
                               s.parent_span_id = $parent,
                               s.tokens = $tokens,
                               s.tokens_input = $tokens_input,
                               s.tokens_output = $tokens_output,
                               s.kind = $kind,
                               s.message_content = $message_content,
                               s.session_id = $session,
                               s.ended_cleanly = $ended_cleanly,
                               s.ordinal = $ordinal
                 SET s.telemetry_error = CASE WHEN s.telemetry_error OR $error THEN true ELSE false END,
                     s.tokens = CASE WHEN $tokens IS NULL THEN s.tokens ELSE $tokens END,
                     s.tokens_input = CASE WHEN $tokens_input IS NULL THEN s.tokens_input ELSE $tokens_input END,
                     s.tokens_output = CASE WHEN $tokens_output IS NULL THEN s.tokens_output ELSE $tokens_output END,
                     s.end_ns = CASE WHEN $end = '' THEN s.end_ns ELSE $end END,
                     s.ended_cleanly = CASE WHEN $ended_cleanly IS NULL THEN s.ended_cleanly ELSE $ended_cleanly END,
                     s.session_id = CASE WHEN $session IS NULL THEN s.session_id ELSE $session END
                 MERGE (r)-[:CONTAINS]->(s)",
                [
                    ("trace", Param::from(trace_hex.clone())),
                    ("span", Param::from(hex(&span_id.bytes))),
                    ("name", Param::from(span.name.clone().unwrap_or_default())),
                    (
                        "start",
                        Param::from(span.start_time_unix_nano.clone().unwrap_or_default()),
                    ),
                    (
                        "end",
                        Param::from(span.end_time_unix_nano.clone().unwrap_or_default()),
                    ),
                    ("error", Param::from(super::otel::telemetry_error(span))),
                    ("parent", Param::from(span.parent_span_id.clone())),
                    ("tokens", Param::from(tokens)),
                    ("tokens_input", Param::from(tokens_input)),
                    ("tokens_output", Param::from(tokens_output)),
                    ("kind", Param::from(kind)),
                    ("message_content", Param::from(message_content)),
                    ("session", Param::from(span_session)),
                    ("ended_cleanly", Param::from(ended_cleanly)),
                    ("ordinal", Param::from(ordinal)),
                ],
            )?;
            let nodes = statement.summary().counters.nodes_created;
            if nodes > 0 {
                written = written.saturating_add(nodes);
                ordinal = ordinal.saturating_add(1);
            } else {
                duplicates = duplicates.saturating_add(1);
            }
        }
        // The session this trace belongs to: its run marker when one
        // arrived, else the session id its spans carry. Spans of one
        // session sit in other runs under their own trace ids, so every
        // run already carrying this session id takes the session's spans:
        // the run the hook's marker names is where the session joins.
        // Writers that send no session id are unaffected.
        let join_session = trace
            .run
            .clone()
            .or_else(|| trace.spans.iter().find_map(super::otel::session_id));
        if let Some(join_session) = join_session {
            session.run(
                "MATCH (target:Run {run_id: $session})
                 MATCH (s:Span) WHERE s.session_id = $session
                 MERGE (target)-[:CONTAINS]->(s)",
                [("session", Param::from(join_session))],
            )?;
        }
        // The run describes itself. Model, harness and error type come from
        // the export that carries them, in the marker pattern: set whenever
        // an export carries them, never cleared by one that does not.
        let facts = super::otel::run_facts(trace);
        if let Some(model) = &facts.model {
            session.run(
                "MATCH (r:Run {trace_id: $trace}) SET r.model = $model",
                [
                    ("trace", Param::from(trace_hex.clone())),
                    ("model", Param::from(model.clone())),
                ],
            )?;
        }
        if let Some(harness) = &facts.harness {
            session.run(
                "MATCH (r:Run {trace_id: $trace}) SET r.harness = $harness",
                [
                    ("trace", Param::from(trace_hex.clone())),
                    ("harness", Param::from(harness.clone())),
                ],
            )?;
        }
        if let Some(error_type) = &facts.error_type {
            session.run(
                "MATCH (r:Run {trace_id: $trace}) SET r.error_type = $error_type",
                [
                    ("trace", Param::from(trace_hex.clone())),
                    ("error_type", Param::from(error_type.clone())),
                ],
            )?;
        }
        // Tokens, duration and span counts fold from every span the run
        // holds, in arrival order, so a split trace keeps one set of totals.
        // The run's own facts are read back first, so the folded text keeps
        // what earlier exports carried.
        let mut run_model: Option<String> = None;
        let mut run_harness: Option<String> = None;
        let mut run_error_type: Option<String> = None;
        for row in session.run(
            "MATCH (r:Run {trace_id: $trace}) RETURN r.model, r.harness, r.error_type",
            [("trace", Param::from(trace_hex.clone()))],
        )? {
            let row = row?;
            run_model = row.str(0).map(str::to_string);
            run_harness = row.str(1).map(str::to_string);
            run_error_type = row.str(2).map(str::to_string);
        }
        let mut span_names: Vec<String> = Vec::new();
        let mut rows = session.run(
            "MATCH (r:Run {trace_id: $trace})-[:CONTAINS]->(s:Span)
             RETURN s.tokens, s.tokens_input, s.tokens_output, s.start_ns, s.end_ns, s.kind, s.name
             ORDER BY s.ordinal",
            [("trace", Param::from(trace_hex.clone()))],
        )?;
        let mut span_count = 0i64;
        let mut kinds: BTreeMap<String, i64> = BTreeMap::new();
        let mut tokens_total = 0i64;
        let mut reported_total = false;
        let mut tokens_input = 0i64;
        let mut reported_input = false;
        let mut tokens_output = 0i64;
        let mut reported_output = false;
        let mut first_start: Option<u128> = None;
        let mut last_end: Option<u128> = None;
        for row in rows.by_ref() {
            let row = row?;
            span_count = span_count.saturating_add(1);
            if let Some(kind) = row.str(5) {
                let count = kinds.entry(kind.to_string()).or_insert(0);
                *count = count.saturating_add(1);
            }
            if let Some(name) = row.str(6) {
                span_names.push(name.to_string());
            }
            if let Some(total) = row.int(0) {
                tokens_total = tokens_total.saturating_add(total.max(0));
                reported_total = true;
            }
            if let Some(input) = row.int(1) {
                tokens_input = tokens_input.saturating_add(input.max(0));
                reported_input = true;
            }
            if let Some(output) = row.int(2) {
                tokens_output = tokens_output.saturating_add(output.max(0));
                reported_output = true;
            }
            if let Some(start) = row.str(3).and_then(|text| text.parse::<u128>().ok()) {
                first_start = Some(first_start.map_or(start, |old: u128| old.min(start)));
            }
            if let Some(end) = row.str(4).and_then(|text| text.parse::<u128>().ok()) {
                last_end = Some(last_end.map_or(end, |old: u128| old.max(end)));
            }
        }
        rows.summary();
        let duration = match (first_start, last_end) {
            (Some(start), Some(end)) => i64::try_from(end.saturating_sub(start)).ok(),
            _ => None,
        };
        let span_kinds = {
            let mut map = serde_json::Map::new();
            for (kind, count) in &kinds {
                map.insert(kind.clone(), serde_json::json!(count));
            }
            serde_json::Value::Object(map).to_string()
        };
        // The run's text: what the fulltext index covers and the vector
        // describes — harness, model, the span names in arrival order and
        // the error type.
        let search_text = {
            let mut parts: Vec<String> = Vec::new();
            if let Some(harness) = run_harness {
                parts.push(harness);
            }
            if let Some(model) = run_model {
                parts.push(model);
            }
            parts.extend(span_names);
            if let Some(error_type) = run_error_type {
                parts.push(error_type);
            }
            parts.join(" ")
        };
        session.run(
            "MATCH (r:Run {trace_id: $trace})
             SET r.span_count = $span_count,
                 r.span_kinds = $span_kinds,
                 r.search_text = $search_text,
                 r.duration_ns = $duration_ns,
                 r.tokens_input = $tokens_input,
                 r.tokens_output = $tokens_output,
                 r.tokens_total = $tokens_total",
            [
                ("trace", Param::from(trace_hex.clone())),
                ("span_count", Param::from(span_count)),
                ("span_kinds", Param::from(span_kinds)),
                ("search_text", Param::from(search_text)),
                ("duration_ns", Param::from(duration)),
                (
                    "tokens_input",
                    Param::from(reported_input.then_some(tokens_input)),
                ),
                (
                    "tokens_output",
                    Param::from(reported_output.then_some(tokens_output)),
                ),
                (
                    "tokens_total",
                    Param::from(reported_total.then_some(tokens_total)),
                ),
            ],
        )?;
        Ok(Writes {
            written,
            duplicates,
        })
    }

    /// Holds off other writers. A span's ordinal is counted and then written
    /// in two statements, so two exports of one trace must not interleave.
    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writer.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What one write did, for the log line and the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writes {
    /// Nodes created.
    pub written: u64,
    /// Spans already present, which a duplicate export re-sent.
    pub duplicates: u64,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Store {
    /// Runs a read-only query with the trace bound to `$trace`, and
    /// returns each row rendered as strings. Binding the identifier rather
    /// than splicing it into the text keeps a crafted id from becoming
    /// Cypher.
    pub fn run_for_trace(&self, trace: &str, text: &str) -> Result<Vec<Vec<String>>, EngramError> {
        let mut session = self.database.session()?;
        let mut rows = Vec::new();
        for row in session.run(text, [("trace", Param::from(trace.to_string()))])? {
            let row = row?;
            let mut cells = Vec::new();
            for (index, column) in row.columns().iter().enumerate() {
                cells.push(render(&row, index, column));
            }
            rows.push(cells);
        }
        Ok(rows)
    }

    /// Runs a read-only query and returns each row rendered as strings.
    /// This is for tests, the `query` command, and the run list route, which
    /// splices only a clamped integer into the text; a query that takes a
    /// caller's string binds it instead, as `run_for_trace` above does. The
    /// projection write path above uses typed parameters.
    pub fn query(&self, text: &str) -> Result<Vec<Vec<String>>, EngramError> {
        let mut session = self.database.session()?;
        let mut rows = Vec::new();
        for row in session.run(text, ())? {
            let row = row?;
            let mut cells = Vec::new();
            for (index, column) in row.columns().iter().enumerate() {
                let cell = row
                    .str(index)
                    .map(str::to_string)
                    .or_else(|| row.int(index).map(|value| value.to_string()))
                    .or_else(|| row.by_name(column).map(|value| value.to_string()))
                    .unwrap_or_default();
                cells.push(cell);
            }
            rows.push(cells);
        }
        Ok(rows)
    }
}

/// A small stable hash for the evaluation identity, so the same verdict
/// written twice is one node, not two. Not cryptographic: the identity only
/// needs to be stable within one database.
fn fxhash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

impl Store {
    /// Writes one evaluation, citing the spans it names. A citation is an
    /// index into the run's spans in the order they first arrived, which is
    /// each span's `ordinal`. Writing the same verdict again changes nothing.
    ///
    /// Governing: ADR-0002, REQ-002.
    pub fn write_evaluation(
        &self,
        evaluation: &lattice_decision_core::evaluation::Evaluation,
        trace_hex: &str,
    ) -> Result<(), EngramError> {
        let _writing = self.writing();
        let mut session = self.database.session()?;
        let evaluation_id = format!(
            "{:x}",
            fxhash(&format!(
                "{:?}:{trace_hex}:{:?}",
                evaluation.judge,
                evaluation.score.map(|score| score.value().to_bits())
            ))
        );
        let (rubric, version, model) = match evaluation.judge {
            lattice_decision_core::evaluation::Judge::Deterministic { rubric, version } => {
                (rubric, version, None::<String>)
            }
            lattice_decision_core::evaluation::Judge::Model {
                rubric,
                version,
                model,
            } => (rubric, version, Some(model.to_string())),
        };
        session.run(
            "MATCH (r:Run {trace_id: $trace})
             MERGE (e:Evaluation {evaluation_id: $id})
             ON CREATE SET e.rubric_id = $rubric,
                           e.rubric_version = $version,
                           e.judge_model = $model,
                           e.score = $score,
                           e.rationale = $rationale,
                           e.source = 'lattice',
                           e.created_at = datetime()
             MERGE (e)-[:EVALUATES]->(r)",
            [
                ("trace", Param::from(trace_hex.to_string())),
                ("id", Param::from(evaluation_id.clone())),
                ("rubric", Param::from(rubric as i64)),
                ("version", Param::from(version as i64)),
                ("model", Param::from(model)),
                (
                    "score",
                    Param::from(evaluation.score.map(|score| score.value())),
                ),
                ("rationale", Param::from(evaluation.rationale.clone())),
            ],
        )?;
        for index in &evaluation.cites {
            session
                .run(
                    "MATCH (e:Evaluation {evaluation_id: $id}), (s:Span {trace_id: $trace})
                 WHERE s.ordinal = $ordinal
                 MERGE (e)-[:CITES]->(s)",
                    [
                        ("id", Param::from(evaluation_id.to_string())),
                        ("trace", Param::from(trace_hex.to_string())),
                        ("ordinal", Param::from(*index as i64)),
                    ],
                )?
                .summary();
        }
        Ok(())
    }
}

fn render(row: &engram::Row, index: usize, column: &str) -> String {
    row.str(index)
        .map(str::to_string)
        .or_else(|| row.int(index).map(|value| value.to_string()))
        .or_else(|| row.by_name(column).map(|value| value.to_string()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schema_applies_twice() {
        let store = Store::open(None).unwrap();
        store.migrate().unwrap();
        store.close().unwrap();
    }

    #[test]
    fn a_duplicate_export_creates_no_second_span() {
        let store = Store::open(None).unwrap();
        let body = br#"{"resourceSpans":[{"resource":{"attributes":[{"key":"lattice.eval.agent","value":{"stringValue":"crush"}}]},"scopeSpans":[{"spans":[
            {"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","name":"agent.run","startTimeUnixNano":"100","endTimeUnixNano":"200","attributes":[{"key":"lattice.eval.task_outcome","value":{"stringValue":"success"}}]},
            {"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"1112131415161718","parentSpanId":"0102030405060708","name":"tool.call","startTimeUnixNano":"110","endTimeUnixNano":"150"}
        ]}]}]}"#;
        let config = crate::config::Eval::default();
        let decoded = crate::otel::decode(body).unwrap();
        let traces = crate::otel::group(&decoded, &config);
        assert_eq!(traces.len(), 1);
        let first = store.write_trace(&traces[0], None).unwrap();
        assert_eq!(
            first,
            Writes {
                written: 4,
                duplicates: 0
            }
        );
        let second = store.write_trace(&traces[0], None).unwrap();
        assert_eq!(second.written, 0);
        assert_eq!(second.duplicates, 2);
        store.close().unwrap();
    }
}
