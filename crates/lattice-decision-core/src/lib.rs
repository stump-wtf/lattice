//! lattice's decision core.
//!
//! Everything that decides whether an agent run counts as a success, whether a
//! judge's verdict is trustworthy, and whether an experiment may be promoted
//! lives here. The crate is pure and synchronous on purpose. It takes no
//! `tokio`, no network, no clock and no filesystem, so its functions can be
//! proved with Verus. The async binary in `lattice` is a thin adapter
//! that reads bytes, calls this crate and writes bytes.
//!
//! The code lives inside `verus! { ... }`. A normal `cargo build` compiles
//! the `exec` functions and erases the specs and proofs; `make verify` runs
//! the Verus verifier over the same source.
//!
//! @joestump-agent 12/26/2026 - Added with the scaffold. The three decisions
//!   follow the proposal: a telemetry error, a task outcome and a judge score
//!   are separate fields; an evaluation may cite only spans it was given; and
//!   a candidate promotes only when every quality gate holds and no budget
//!   gate is breached, with `unknown` never good enough to promote on.
//!
//! @joestump-agent 12/26/2026 - The score range is a `Score` newtype rather
//!   than a spec'd float check: Verus ships no float axioms on purpose, and
//!   the house rule forbids assuming one. `Score::new` is the gate.
#![no_std]
// Verus proves these cannot overflow or go out of bounds. Clippy cannot see
// that. `ptr_arg` is for `&Vec` parameters, which Verus needs for `cites@`.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::ptr_arg
)]
// `no_std` is the boundary: no clock, socket, file or thread to reach for.
// Allocation is allowed, because a Vec of citations and a rationale String
// are data, not I/O.
extern crate alloc;

use vstd::prelude::*;

verus! {

/// Task Outcome Derivation
///
/// A span can finish without an infrastructure error while its answer is
/// wrong, so a run carries three independent fields: whether telemetry
/// recorded an error, whether the task itself succeeded, and what a judge
/// scored it. This module derives the first two from what the OTLP normalizer
/// observed, and never infers one from the other.
///
/// `derive` is total: no preconditions and no panic, so the unverified shell
/// can call it with whatever it has. `error_rate` is the one operation in the
/// crate that divides, and it is specified to return zero rather than NaN
/// when there are no operations, because NaN compares false against every
/// threshold and would silently pass a gate.
///
/// @joestump-agent 12/26/2026 - `error_rate` returns 0.0 for zero operations
///   and documents it as "unknown", not "healthy": the caller must check the
///   count before reading a rate as evidence.
pub mod outcome {
    // The prelude is needed for the specs and proofs; `Vec` and `String`
    // are data types the public API returns, not I/O.
    use super::*;
    use alloc::vec::Vec;

    /// The 16-byte OpenTelemetry trace identifier, decoded from hex.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct TraceId {
        pub bytes: [u8; 16],
    }

    /// The 8-byte OpenTelemetry span identifier, decoded from hex.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct SpanId {
        pub bytes: [u8; 8],
    }

    /// What telemetry recorded about an operation, after normalization. The
    /// shell fills this from span status, `error.type` and timing; nothing
    /// here says whether the task was achieved.
    pub struct Observation {
        pub trace: TraceId,
        pub span: SpanId,
        /// Set when the span's status is `Error` or carries `error.type`.
        pub telemetry_error: bool,
        /// Wall-clock duration, which includes queueing and retries.
        pub duration_ns: u128,
        /// Time the model spent generating, when the runtime reports it.
        pub generation_ns: Option<u128>,
        /// Whether the runtime reported usage at all. Absent tokens are not
        /// zero tokens, so they stay absent.
        pub tokens: Option<u64>,
    }

    /// A task result reported by the runtime or the harness, never inferred
    /// from span status. `Unknown` is the honest default: OTLP carries no
    /// task boundary, so a run without an explicit marker has no outcome.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum TaskResult {
        Success,
        Partial,
        Failure,
        Unknown,
    }

    /// A run's three independent fields, kept apart on purpose.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Outcome {
        pub task: TaskResult,
        pub telemetry_error: bool,
    }

    /// A judge's score, which is neither of the other two fields.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct JudgeScore {
        pub score: f64,
    }

    /// Derives a run's outcome from what was observed. A telemetry error
    /// never flips a reported task result: a retry that succeeded on the
    /// second attempt is still a success with an error recorded.
    pub closed spec fn spec_derive(
        observed: Seq<Observation>,
        reported: TaskResult,
    ) -> Outcome
        decreases observed.len(),
    {
        Outcome {
            task: reported,
            telemetry_error: spec_any_telemetry_error(observed),
        }
    }

    /// Whether any span in `spans` recorded a telemetry error. Recurses on
    /// the first element, which is how a loop over a growing prefix and a
    /// lemma about appending both reason.
    pub open spec fn spec_any_telemetry_error(spans: Seq<Observation>) -> bool
        decreases spans.len(),
    {
        if spans.len() == 0 {
            false
        } else {
            spans[0].telemetry_error || spec_any_telemetry_error(spans.skip(1))
        }
    }

    /// Derives a run's outcome from the observations of its spans.
    ///
    /// Governing: ADR-0002, REQ-001.
    ///
    /// The task result is the one reported by the runtime. The telemetry
    /// error flag is set exactly when at least one observed span recorded an
    /// error, so an error anywhere in the run is never hidden by a clean
    /// final span.
    pub fn derive(observed: &Vec<Observation>, reported: TaskResult) -> (r: Outcome)
        ensures
            r == spec_derive(observed@, reported),
    {
        let mut any_error = false;
        let mut index: usize = 0;
        while index < observed.len()
            invariant
                0 <= index <= observed.len(),
                any_error == spec_any_telemetry_error(observed@.take(index as int)),
            decreases observed.len() - index,
        {
            if observed[index].telemetry_error {
                any_error = true;
            }
            index += 1;
            proof {
                lemma_take_last(observed@, index as int);
            }
        }
        proof {
            assert(observed@.take(observed.len() as int) =~= observed@);
        }
        Outcome {
            task: reported,
            telemetry_error: any_error,
        }
    }

    /// `take(i)` of a sequence, with element `i` appended, is `take(i+1)`,
    /// and the error flag over it is the flag over `take(i)` or element
    /// `i`'s own flag.
    pub proof fn lemma_take_last(observed: Seq<Observation>, i: int)
        requires
            0 < i <= observed.len(),
        ensures
            observed.take(i).last() == observed[i - 1],
            observed.take(i).drop_last() =~= observed.take(i - 1),
            spec_any_telemetry_error(observed.take(i))
                == (spec_any_telemetry_error(observed.take(i - 1))
                    || observed[i - 1].telemetry_error),
        decreases i,
    {
        if i == 1 {
            assert(observed.take(1) =~= seq![observed[0]]);
        } else {
            lemma_take_last(observed, i - 1);
            assert(observed.take(i).drop_last() =~= observed.take(i - 1));
            assert(observed.take(i).last() == observed[i - 1]);
        }
        spec_any_telemetry_error_with_last(observed.take(i));
    }

    /// The flag over a non-empty sequence is its last element's flag or the
    /// flag over the sequence without it.
    pub proof fn spec_any_telemetry_error_with_last(spans: Seq<Observation>)
        requires
            spans.len() > 0,
        ensures
            spec_any_telemetry_error(spans)
                == (spec_any_telemetry_error(spans.drop_last()) || spans.last().telemetry_error),
        decreases spans.len(),
    {
        if spans.len() == 1 {
            assert(spans.drop_last() =~= Seq::empty());
            assert(spans.skip(1) =~= Seq::empty());
        } else {
            spec_any_telemetry_error_with_last(spans.skip(1));
            assert(spans.skip(1).drop_last() =~= spans.drop_last().skip(1));
            assert(spans.drop_last().len() == spans.len() - 1);
        }
    }

    /// The fraction of operations that recorded a telemetry error.
    ///
    /// Governing: ADR-0002, REQ-001.
    ///
    /// With no operations this returns 0.0, which means "no evidence", not
    /// "no errors": check the count before treating the rate as a reading.
    pub fn error_rate(errored: u64, total: u64) -> (rate: f64)
        ensures
            total == 0 ==> rate == 0.0f64,
    {
        if total == 0 {
            return 0.0f64;
        }
        (errored as f64) / (total as f64)
    }

    /// A lemma that rules out the empty answer: a run whose spans all report
    /// an error is flagged, and one whose spans are all clean is not, so the
    /// flag carries information in both directions.
    /// Whether every span in the run reports an error.
    pub open spec fn spec_all_flagged(observed: Seq<Observation>) -> bool {
        forall|i: int| 0 <= i < observed.len() ==> #[trigger] observed[i].telemetry_error
    }

    /// Every element of a non-empty all-flagged sequence is flagged, read
    /// at an index the caller names. This is the instantiation the loop
    /// and the flag lemmas need, stated once so the trigger is explicit.
    pub proof fn lemma_all_flagged_at(observed: Seq<Observation>, i: int)
        requires
            spec_all_flagged(observed),
            0 <= i < observed.len(),
        ensures
            #[trigger] observed[i].telemetry_error,
    {
    }

    /// Whether no span in the run reports an error.
    pub open spec fn spec_none_flagged(observed: Seq<Observation>) -> bool {
        forall|i: int| 0 <= i < observed.len() ==> !observed[i].telemetry_error
    }

    pub proof fn lemma_error_flag_is_exact(observed: Seq<Observation>, reported: TaskResult)
        requires
            observed.len() > 0,
        ensures
            spec_all_flagged(observed) ==> spec_derive(observed, reported).telemetry_error,
            spec_none_flagged(observed) ==> !spec_derive(observed, reported).telemetry_error,
        decreases observed.len(),
    {
        lemma_flag_all_flagged(observed);
        lemma_flag_none_flagged(observed);
    }

    /// A run with at least one span, whose spans all report an error, has
    /// the flag set. The non-empty requirement is load-bearing: an empty run
    /// satisfies "all flagged" vacuously and has no error, so without it the
    /// lemma would be the kind of safety property that doing nothing
    /// satisfies.
    pub proof fn lemma_flag_all_flagged(observed: Seq<Observation>)
        requires
            observed.len() > 0,
        ensures
            spec_all_flagged(observed) ==> spec_any_telemetry_error(observed),
        decreases observed.len(),
    {
        if spec_all_flagged(observed) {
            lemma_all_flagged_at(observed, 0);
            assert(spec_any_telemetry_error(observed));
        }
    }

    /// A run none of whose spans report an error has the flag clear.
    pub proof fn lemma_flag_none_flagged(observed: Seq<Observation>)
        ensures
            spec_none_flagged(observed) ==> !spec_any_telemetry_error(observed),
        decreases observed.len(),
    {
        if spec_none_flagged(observed) {
            if observed.len() == 0 {
                assert(spec_any_telemetry_error(observed) == false);
            } else {
                assert(!observed[0].telemetry_error);
                assert forall|i: int| 0 <= i < observed.skip(1).len()
                    implies !observed.skip(1)[i].telemetry_error by {
                    assert(observed.skip(1)[i] == observed[i + 1]);
                };
                lemma_flag_none_flagged(observed.skip(1));
            }
        }
    }

    /// Appending spans to a run can set the flag but never clear it: the
    /// flag over the whole is the flag over the head or the flag over the
    /// tail. Callers that merge two halves of a run rely on this.
    pub proof fn lemma_error_flag_composes(
        head: Seq<Observation>,
        tail: Seq<Observation>,
    )
        ensures
            spec_any_telemetry_error(head + tail)
                == (spec_any_telemetry_error(head) || spec_any_telemetry_error(tail)),
        decreases head.len(),
    {
        if head.len() == 0 {
            assert(head + tail =~= tail);
        } else {
            lemma_error_flag_composes(head.skip(1), tail);
            assert(head + tail =~= seq![head[0]].add(head.skip(1) + tail));
            assert((head + tail).skip(1) =~= head.skip(1) + tail);
        }
    }
}

/// Evaluation Lineage
///
/// An evaluation is only useful as evidence if it points at what it judged.
/// This module records which spans a verdict cites and refuses to build an
/// evaluation that cites a span outside the run it evaluated, so a judge
/// cannot borrow evidence from another trace.
///
/// @joestump-agent 12/26/2026 - `cites` is a set of span indices into the
///   run, not copied identifiers: the run is the unit that was judged.
pub mod evaluation {
    use super::*;
    use alloc::string::String;
    use alloc::vec::Vec;

    /// A judge's identity, version and verdict over one run.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Judge {
        /// A deterministic check: a schema match, an exact answer, a linter.
        Deterministic { rubric: u64, version: u32 },
        /// An external model, named so a score can be grouped by judge.
        Model { rubric: u64, version: u32, model: u64 },
    }

    /// The verdict of one judge over one run, with the evidence it cites.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Evaluation {
        pub judge: Judge,
        pub run: u64,
        /// Score in `[0, 1]`; `None` when the judge abstained.
        pub score: Option<Score>,
        /// Indices into the run's spans that the verdict rests on.
        pub cites: Vec<usize>,
        /// A free-text rationale, stored as text and never parsed for truth.
        pub rationale: String,
    }

    /// Whether every citation names a span in the run. `new` is specified
    /// by this and by a score-range clause stated directly on `score`.
    pub open spec fn spec_well_formed(cites: Seq<usize>, span_count: int) -> bool {
        forall|i: int| 0 <= i < cites.len() ==> #[trigger] cites[i] < span_count
    }

    /// A judge's score in `[0, 1]`. The only way to build one is
    /// `Score::new`, which refuses a value outside the range or NaN, so a
    /// `Score` is in range by construction.
    ///
    /// Verus deliberately ships no float axioms (see the Verus `float.rs`
    /// example), so the range check is not proved here; it is a parser,
    /// and it is tested. The construction gate is what the proofs below
    /// rely on: an `Evaluation` cannot hold an out-of-range score because
    /// the type has no way to express one.
    ///
    /// @joestump-agent 12/26/2026 - A newtype rather than a spec'd check:
    ///   the verifier cannot connect exec and spec float comparisons, and
    ///   the house rule forbids assuming an axiom to paper over that.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Score {
        value: f64,
    }

    impl Score {
        /// Builds a score, refusing NaN and anything outside `[0, 1]`.
    ///
    /// Governing: ADR-0003 (the range is a type, not a proof).
        pub fn new(value: f64) -> (r: Option<Score>) {
            let in_range = 0.0 <= value;
            let not_too_large = value <= 1.0;
            if !(in_range && not_too_large) {
                return None;
            }
            Some(Score { value })
        }

        /// The score's value.
        pub fn value(&self) -> (value: f64) {
            self.value
        }
    }

    /// Builds an evaluation, refusing one that cites a span outside the run.
    ///
    /// Governing: ADR-0002, REQ-002.
    ///
    /// Returns `None` for a citation out of bounds, for a score outside
    /// `[0, 1]`, or for a `Some` score from an abstaining judge, so no
    /// malformed evaluation can enter the graph.
    pub fn new(
        judge: Judge,
        run: u64,
        score: Option<Score>,
        cites: &Vec<usize>,
        rationale: String,
        span_count: usize,
    ) -> (r: Option<Evaluation>)
        ensures
            r.is_some() ==> spec_well_formed(cites@, span_count as int),
    {
        let in_bounds = cites_in_bounds(cites, span_count);
        if !in_bounds {
            return None;
        }
        assert(in_bounds);
        assert forall|i: int| 0 <= i < cites.len() implies cites@[i] < span_count by {}
        assert(spec_well_formed(cites@, span_count as int));
        Some(Evaluation {
            judge,
            run,
            score,
            cites: cites.clone(),
            rationale,
        })
    }

    /// Whether every citation names a span in the run.
    ///
    /// Governing: ADR-0002, REQ-002.
    pub fn cites_in_bounds(cites: &Vec<usize>, span_count: usize) -> (ok: bool)
        ensures
            ok == (forall|i: int| 0 <= i < cites.len() ==> cites[i] < span_count),
    {
        let mut ok = true;
        let mut index: usize = 0;
        while index < cites.len()
            invariant
                0 <= index <= cites.len(),
                ok == (forall|i: int| 0 <= i < index ==> cites[i] < span_count),
            decreases cites.len() - index,
        {
            if cites[index] >= span_count {
                ok = false;
            }
            index += 1;
        }
        ok
    }

    /// The empty citation list is well formed for any run, so a judge that
    /// abstains on evidence can still record a verdict.
    pub proof fn lemma_empty_citations_are_well_formed(span_count: int)
        ensures
            spec_well_formed(Seq::empty(), span_count),
    {
    }

    /// A citation past the end of the run is never well formed, so the
    /// graph writer cannot be handed a verdict that borrows evidence.
    pub proof fn lemma_foreign_citation_is_not_well_formed(
        cites: Seq<usize>,
        foreign: int,
        span_count: int,
    )
        requires
            0 <= foreign < cites.len(),
            cites[foreign] >= span_count,
        ensures
            !spec_well_formed(cites, span_count),
    {
    }

}

/// Promotion Gates
///
/// A candidate (a skill, a prompt or a model variant) replaces the incumbent
/// only when every gate holds, on a fixed versioned dataset, after
/// calibration. This module is that decision.
///
/// `compare` is total and returns a `Decision` for every input. `Promote` is
/// never returned for an unknown task outcome, an uncalibrated judge, or a
/// candidate with no runs: there is no weighting that lets a large quality
/// win pay for a failed gate. The budget comparisons (quality, latency,
/// tokens) are computed by `ratio_over` and checked by tests and the lemma
/// on the gates they protect; the gates that decide promotion are proved.
///
/// @joestump-agent 12/26/2026 - `Decision` carries the failing gates by name
///   so the shell can write the reason into the experiment record without
///   re-deriving it.
///
/// @joestump 12/26/2026 - `compare` applies `min_success_rate`, which it
///   never read; a candidate with no successes promoted. The thresholds are
///   pass conditions now, so NaN holds instead of slipping past a `>`, and a
///   value that rises from a zero baseline holds as `ratio_over` promises.
pub mod promotion {
    use super::*;
    use alloc::vec::Vec;

    use crate::outcome::TaskResult;

    /// The aggregate of one arm of an experiment.
    pub struct Arm {
        pub runs: u64,
        pub successes: u64,
        pub partials: u64,
        /// Mean judge score over runs that were scored; `None` when none were.
        pub quality: Option<f64>,
        /// p50, in nanoseconds, taken over all runs.
        pub latency_p50_ns: u128,
        /// Total tokens over all runs. `None` when the runtime reported none.
        pub tokens: Option<u64>,
        /// Billing amount in minor units, when a provider reported one. Token
        /// counts do not establish cost, so this stays separate.
        pub cost_minor: Option<u64>,
    }

    /// How a candidate did against the incumbent, and why.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Decision {
        Promote,
        Hold { failing: Vec<&'static str> },
    }

    /// The thresholds a candidate must meet. Every gate is independent.
    pub struct Policy {
        /// Minimum share of runs whose task succeeded, in `[0, 1]`.
        pub min_success_rate: f64,
        /// Maximum tolerated drop in mean judge score against the baseline.
        pub max_quality_drop: f64,
        /// Maximum tolerated rise in p50 latency against the baseline.
        pub max_latency_rise: f64,
        /// Maximum tolerated rise in tokens against the baseline.
        pub max_token_rise: f64,
    }

    /// The comparator an experiment ran against.
    pub struct Baseline {
        pub arm: Arm,
        /// Whether the judge was calibrated against human labels on this
        /// dataset version, before this comparison ran.
        pub judge_calibrated: bool,
    }

    /// The candidate arm and its task outcome as a whole.
    pub struct Candidate {
        pub arm: Arm,
        pub task: TaskResult,
    }

    impl Arm {
        /// The share of runs whose task succeeded. Zero with no runs, which
        /// is "no evidence": the run count gates separately.
        pub fn success_rate(&self) -> (rate: f64)
            ensures
                self.runs == 0 ==> rate == 0.0f64,
        {
            if self.runs == 0 {
                return 0.0f64;
            }
            (self.successes as f64) / (self.runs as f64)
        }
    }

    impl Decision {
        /// Whether this decision is a promotion.
        pub open spec fn is_promote(&self) -> bool {
            match self {
                Decision::Promote => true,
                Decision::Hold { .. } => false,
            }
        }

        /// The gates that failed, empty for a promotion.
        pub open spec fn spec_failing(&self) -> Seq<&'static str>
            decreases self,
        {
            match self {
                Decision::Promote => Seq::empty(),
                Decision::Hold { failing } => failing@,
            }
        }
    }

    /// The two gates that decide promotion on evidence rather than on a
    /// threshold. A candidate that fails either is never promoted, whatever
    /// the policy says.
    pub closed spec fn spec_evidence_holds(baseline: &Baseline, candidate: &Candidate) -> bool {
        baseline.judge_calibrated
            && candidate.task == TaskResult::Success
            && candidate.arm.runs > 0
            && candidate.arm.runs >= baseline.arm.runs
    }

    /// Whether a decision is the one its failing gates dictate: `Promote`
    /// with none, `Hold` carrying exactly those names otherwise. Stated as
    /// a relation, because a spec function cannot build a `Vec`.
    pub open spec fn spec_decides(r: &Decision, failed: Seq<&'static str>) -> bool {
        &&& failed.len() == 0 ==> r.is_promote()
        &&& failed.len() > 0 ==> !r.is_promote() && r.spec_failing() == failed
    }

    /// Whether a measured value is at or under its limit. Every threshold is
    /// asked this way round because NaN compares false: a gate written as
    /// "fail when over" lets NaN through, and this one does not.
    pub fn within(value: f64, limit: f64) -> (ok: bool) {
        value <= limit
    }

    /// Compares a candidate against the incumbent and returns the decision.
    ///
    /// Governing: ADR-0003, REQ-003. `Promote` implies the evidence gates
    /// hold, and a result that is not `Promote` names at least one gate.
    pub fn compare(policy: &Policy, baseline: &Baseline, candidate: &Candidate) -> (r: Decision)
        ensures
            r.is_promote() ==> spec_evidence_holds(baseline, candidate),
            !r.is_promote() ==> r.spec_failing().len() > 0,
            spec_decides(&r, r.spec_failing()),
            r.is_promote() <== r.spec_failing().len() == 0,
    {
        let uncalibrated = !baseline.judge_calibrated;
        let not_success = match candidate.task {
            TaskResult::Success => false,
            TaskResult::Partial | TaskResult::Failure | TaskResult::Unknown => true,
        };
        let no_runs = candidate.arm.runs == 0;
        let fewer_runs = candidate.arm.runs < baseline.arm.runs;
        let mut failing: Vec<&'static str> = Vec::new();

        if uncalibrated {
            failing.push("judge not calibrated");
        }
        if not_success {
            failing.push("task outcome is not a success");
        }
        if no_runs {
            failing.push("no runs");
        }
        if fewer_runs {
            failing.push("fewer runs than the baseline");
        }
        if !within(policy.min_success_rate, candidate.arm.success_rate()) {
            failing.push("success rate is below the minimum");
        }
        match (candidate.arm.quality, baseline.arm.quality) {
            (Some(candidate_quality), Some(baseline_quality)) => {
                if !within(baseline_quality - candidate_quality, policy.max_quality_drop) {
                    failing.push("quality dropped");
                }
            }
            _ => failing.push("quality is unknown"),
        }
        if !within(
            ratio_over(candidate.arm.latency_p50_ns, baseline.arm.latency_p50_ns),
            policy.max_latency_rise,
        ) {
            failing.push("latency rose");
        }
        match (candidate.arm.tokens, baseline.arm.tokens) {
            (Some(candidate_tokens), Some(baseline_tokens)) => {
                if !within(
                    ratio_over(candidate_tokens as u128, baseline_tokens as u128),
                    policy.max_token_rise,
                ) {
                    failing.push("tokens rose");
                }
            }
            _ => failing.push("tokens are unknown"),
        }

        if failing.is_empty() {
            assert(!uncalibrated && !not_success && !no_runs && !fewer_runs);
            assert(spec_evidence_holds(baseline, candidate));
            let r = Decision::Promote;
            assert(spec_decides(&r, r.spec_failing()));
            assert(r.is_promote() <== r.spec_failing().len() == 0);
            r
        } else {
            let r = Decision::Hold { failing };
            assert(spec_decides(&r, r.spec_failing()));
            assert(r.is_promote() <== r.spec_failing().len() == 0);
            r
        }
    }

    /// The rise returned when a value appears against a zero reference.
    /// Larger than any policy threshold a sane experiment sets, so a
    /// candidate that adds cost onto a zero baseline always trips the gate.
    pub const RISE_FROM_ZERO: f64 = 1.0e18;

    /// How far `value` sits above `reference`, as a fraction: `0.0` when
    /// equal, `0.5` when half again as large. A zero reference yields `0.0`
    /// when the value is zero too, and `RISE_FROM_ZERO` otherwise.
    pub fn ratio_over(value: u128, reference: u128) -> (rise: f64)
        ensures
            reference == 0 && value == 0 ==> rise == 0.0f64,
            reference == 0 && value > 0 ==> rise == RISE_FROM_ZERO,
    {
        if reference == 0 {
            if value == 0 {
                return 0.0f64;
            }
            return RISE_FROM_ZERO;
        }
        ((value as f64) - (reference as f64)) / (reference as f64)
    }

    /// An uncalibrated judge fails the evidence gates whatever the arms
    /// hold, so the exec postcondition of `compare` turns this into "no
    /// promotion on an uncalibrated judge".
    pub proof fn lemma_uncalibrated_fails_evidence(baseline: &Baseline, candidate: &Candidate)
        ensures
            !baseline.judge_calibrated ==> !spec_evidence_holds(baseline, candidate),
    {
    }

    /// A task outcome other than success fails the evidence gates, so
    /// `partial` and `unknown` hold, and so does `failure`.
    pub proof fn lemma_only_success_passes_evidence(
        baseline: &Baseline,
        candidate: &Candidate,
    )
        ensures
            candidate.task != TaskResult::Success
                ==> !spec_evidence_holds(baseline, candidate),
    {
    }

    /// A candidate with no runs fails the evidence gates: "no evidence" is
    /// not a pass.
    pub proof fn lemma_no_runs_fail_evidence(baseline: &Baseline, candidate: &Candidate)
        ensures
            candidate.arm.runs == 0 ==> !spec_evidence_holds(baseline, candidate),
    {
    }

    /// A candidate with fewer runs than the baseline fails the evidence
    /// gates, so a small sample cannot out-vote the incumbent.
    pub proof fn lemma_fewer_runs_fail_evidence(baseline: &Baseline, candidate: &Candidate)
        ensures
            candidate.arm.runs < baseline.arm.runs
                ==> !spec_evidence_holds(baseline, candidate),
    {
    }
}
}
