//! Evaluation orchestration: derive a run's outcome, build judge verdicts,
//! and compare a candidate against the incumbent. Every decision is the
//! core's; this module only supplies what the core needs and persists the
//! result.
//!
//! @joestump-agent 12/26/2026 - Only the deterministic judge exists in the
//!   scaffold. External model judges arrive with the provider adapter and
//!   the calibration record, and until then no evaluation may promote.
//! @joestump 01/01/2027 - Added with issue #26: the promotion fold. One
//!   run's measurements are read back from the graph and runs are folded
//!   into the `Arm` the core's comparator takes, so a candidate is decided
//!   on what the graph holds, not on hand-built numbers.
use lattice_decision_core::evaluation::{Evaluation, Judge, Score};
use lattice_decision_core::outcome::{Observation, Outcome, TaskResult};
use lattice_decision_core::promotion::{Arm, Baseline, Candidate, Decision, Policy, compare};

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
pub fn derive_outcome(observed: Vec<Observation>, reported: TaskResult) -> Outcome {
    lattice_decision_core::outcome::derive(&observed, reported)
}

/// One run's measurements, as the promotion fold reads them from the graph.
#[derive(Debug, Clone, PartialEq)]
pub struct RunMeasurements {
    /// The task outcome the run's marker carries.
    pub outcome: TaskResult,
    /// Wall-clock duration of the run, nanoseconds: its first span's start
    /// to its last span's end, as the store folds them.
    pub latency_ns: u128,
    /// Total tokens the run's spans reported. Absent when none reported.
    pub tokens: Option<u64>,
    /// Mean judge score over the run's evaluations, absent when no
    /// evaluation scored it.
    pub quality: Option<f64>,
}

/// Reads one run's measurements from the graph. Tokens and duration are
/// folded from its spans, quality from the evaluations attached to it.
// Governing: ADR-0001, REQ-002, REQ-003.
pub fn measure(store: &Store, trace_hex: &str) -> Result<RunMeasurements, Error> {
    let rows = store
        .run_for_trace(
            trace_hex,
            "MATCH (r:Run {trace_id: $trace})-[:CONTAINS]->(s:Span)\n             RETURN r.task_outcome, s.tokens, s.start_ns, s.end_ns\n             ORDER BY s.ordinal",
        )
        .map_err(Error::Database)?;
    let Some(first) = rows.first() else {
        return Err(Error::Search(format!("no run for trace {trace_hex}")));
    };
    let outcome = match first.first().map(String::as_str) {
        Some("success") => TaskResult::Success,
        Some("partial") => TaskResult::Partial,
        Some("failure") => TaskResult::Failure,
        _ => TaskResult::Unknown,
    };
    let mut tokens = 0u64;
    let mut reported = false;
    let mut first_start: Option<u128> = None;
    let mut last_end: Option<u128> = None;
    for row in &rows {
        if let Some(count) = row.get(1).and_then(|text| text.parse::<u64>().ok()) {
            tokens = tokens.saturating_add(count);
            reported = true;
        }
        if let Some(start) = row.get(2).and_then(|text| text.parse::<u128>().ok()) {
            first_start = Some(first_start.map_or(start, |old: u128| old.min(start)));
        }
        if let Some(end) = row.get(3).and_then(|text| text.parse::<u128>().ok()) {
            last_end = Some(last_end.map_or(end, |old: u128| old.max(end)));
        }
    }
    let latency_ns = match (first_start, last_end) {
        (Some(start), Some(end)) => end.saturating_sub(start),
        _ => 0,
    };
    let scores = store
        .run_for_trace(
            trace_hex,
            "MATCH (e:Evaluation)-[:EVALUATES]->(r:Run {trace_id: $trace}) RETURN e.score",
        )
        .map_err(Error::Database)?;
    let scored: Vec<f64> = scores
        .iter()
        .filter_map(|row| row.first().and_then(|text| text.parse::<f64>().ok()))
        .collect();
    let quality = if scored.is_empty() {
        None
    } else {
        Some(scored.iter().sum::<f64>() / scored.len() as f64)
    };
    Ok(RunMeasurements {
        outcome,
        latency_ns,
        tokens: reported.then_some(tokens),
        quality,
    })
}

/// Folds runs into one arm of an experiment: counts from the outcomes,
/// quality the mean over the scored runs, latency the p50 over all runs and
/// tokens the sum over the runs that reported them. A run with no spans
/// measures zero, because the store always folds a duration.
// Governing: ADR-0003, REQ-003.
pub fn fold_arm(runs: &[RunMeasurements]) -> Arm {
    let count = runs.len() as u64;
    let successes = runs
        .iter()
        .filter(|run| run.outcome == TaskResult::Success)
        .count() as u64;
    let partials = runs
        .iter()
        .filter(|run| run.outcome == TaskResult::Partial)
        .count() as u64;
    let scored: Vec<f64> = runs.iter().filter_map(|run| run.quality).collect();
    let quality = if scored.is_empty() {
        None
    } else {
        Some(scored.iter().sum::<f64>() / scored.len() as f64)
    };
    let mut latencies: Vec<u128> = runs.iter().map(|run| run.latency_ns).collect();
    latencies.sort_unstable();
    let latency_p50_ns = latencies
        .get(latencies.len() / 2)
        .copied()
        .unwrap_or_default();
    let reported: Vec<u64> = runs.iter().filter_map(|run| run.tokens).collect();
    let tokens = if reported.is_empty() {
        None
    } else {
        Some(reported.iter().sum())
    };
    Arm {
        runs: count,
        successes,
        partials,
        quality,
        latency_p50_ns,
        tokens,
        cost_minor: None,
    }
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
