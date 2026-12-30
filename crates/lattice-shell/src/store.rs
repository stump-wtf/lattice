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
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use engram::{Database, Error as EngramError, Options, Param};
use lattice_decision_core::outcome::TaskResult;

/// The schema, as one statement list run at startup. Constraints are
/// idempotent (`IF NOT EXISTS`), so a restart on an existing directory is
/// safe. `Run` is keyed on its trace, so a re-exported trace merges into the
/// one run rather than making a second one.
pub const SCHEMA: &str = "
CREATE CONSTRAINT span_identity IF NOT EXISTS FOR (s:Span) REQUIRE (s.trace_id, s.span_id) IS UNIQUE;
CREATE CONSTRAINT run_identity IF NOT EXISTS FOR (r:Run) REQUIRE r.trace_id IS UNIQUE;
CREATE CONSTRAINT evaluation_identity IF NOT EXISTS FOR (e:Evaluation) REQUIRE e.evaluation_id IS UNIQUE;
";

/// An open database. Clone-cheap: every clone is the same database.
#[derive(Clone)]
pub struct Store {
    database: Database,
    writer: Arc<Mutex<()>>,
}

impl Store {
    /// Opens a database at `path`, or in memory when `None`. In-memory is
    /// for tests: nothing survives the close.
    pub fn open(path: Option<&std::path::Path>) -> Result<Self, EngramError> {
        let options = match path {
            Some(path) => Options::durable(path),
            None => Options::in_memory(),
        };
        let database = Database::open(options)?;
        let store = Self {
            database,
            writer: Arc::default(),
        };
        store.migrate()?;
        Ok(store)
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
            let message_content = super::otel::message_content(span);
            let statement = session.run(
                "MATCH (r:Run {trace_id: $trace})
                 MERGE (s:Span {trace_id: $trace, span_id: $span})
                 ON CREATE SET s.name = $name,
                               s.start_ns = $start,
                               s.end_ns = $end,
                               s.telemetry_error = $error,
                               s.parent_span_id = $parent,
                               s.tokens = $tokens,
                               s.message_content = $message_content,
                               s.ordinal = $ordinal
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
                    ("message_content", Param::from(message_content)),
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
    /// This is for tests and the `query` command; the projection write path
    /// above uses typed parameters.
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
