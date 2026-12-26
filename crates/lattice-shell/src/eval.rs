//! Evaluation orchestration: derive a run's outcome, build judge verdicts,
//! and compare a candidate against the incumbent. Every decision is the
//! core's; this module only supplies what the core needs and persists the
//! result.
//!
//! @joestump-agent 12/26/2026 - Only the deterministic judge exists in the
//!   scaffold. External model judges arrive with the provider adapter and
//!   the calibration record, and until then no evaluation may promote.
use lattice_decision_core::evaluation::{Evaluation, Judge, Score};
use lattice_decision_core::outcome::{Outcome, TaskResult};
use lattice_decision_core::promotion::{Baseline, Candidate, Decision, Policy, compare};

use crate::error::Error;
use crate::store::Store;

/// A run, as the evaluation service reads it back.
#[derive(Debug, Clone)]
pub struct Run {
    /// The trace the run was reconstructed from.
    pub trace_hex: String,
    /// The runtime's own task outcome marker.
    pub outcome: TaskResult,
}

/// Derives a run's three independent fields from what was observed. A
/// telemetry error never flips the task result.
pub fn derive_outcome(
    observed: Vec<lattice_decision_core::outcome::Observation>,
    reported: TaskResult,
) -> Outcome {
    lattice_decision_core::outcome::derive(&observed, reported)
}

/// A deterministic judge over one run: the run passes when its task
/// succeeded and no span recorded a telemetry error. An unknown outcome
/// abstains rather than scoring, because an unmarked run is not evidence.
pub fn deterministic_judge(outcome: &Outcome) -> (Judge, Option<Score>) {
    let judge = Judge::Deterministic {
        rubric: 1,
        version: 1,
    };
    let raw = match (outcome.task, outcome.telemetry_error) {
        (TaskResult::Success, false) => Some(1.0),
        (TaskResult::Success, true) | (TaskResult::Partial, _) => Some(0.5),
        (TaskResult::Failure, _) => Some(0.0),
        (TaskResult::Unknown, _) => None,
    };
    // The three constants are in range by inspection, so `Score::new`
    // cannot refuse them; a refusal here is a bug in this table, not data.
    let score = raw.and_then(Score::new);
    (judge, score)
}

/// Builds an evaluation that cites the given spans, refusing one that cites
/// a span outside the run.
pub fn build_evaluation(
    judge: Judge,
    run: u64,
    score: Option<Score>,
    cites: Vec<usize>,
    rationale: String,
    span_count: usize,
) -> Result<Evaluation, Error> {
    lattice_decision_core::evaluation::new(judge, run, score, &cites, rationale, span_count)
        .ok_or_else(|| Error::InvalidEvaluation("cites a span outside the run".to_string()))
}

/// Compares a candidate against the incumbent. The caller supplies the
/// policy and both arms; this function decides nothing.
pub fn decide(policy: &Policy, baseline: &Baseline, candidate: &Candidate) -> Decision {
    compare(policy, baseline, candidate)
}

/// Persists one evaluation into the graph, citing the spans it names.
pub fn persist_evaluation(
    store: &Store,
    evaluation: &Evaluation,
    trace_hex: &str,
) -> Result<(), Error> {
    store
        .write_evaluation(evaluation, trace_hex)
        .map_err(Error::Database)
}
