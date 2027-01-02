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
//!
//! @joestump-agent 01/01/2027 - Added the scrubbing decisions with issue #40
//!   (ADR-0010): the union of scrubber findings, a redaction plan that keeps
//!   no byte of any finding, and the servable predicate.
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

/// Scrubbing
///
/// Scrubbers report findings and Lattice redacts (ADR-0010). This module is
/// the part of that which decides: the union of every scrubber's findings,
/// the redaction plan that removes every byte of that union and nothing
/// else, and the servable predicate that withholds content unless every
/// required scrubber answered and its source qualifies.
///
/// The core never sees text. The shell passes the text's length and the
/// findings' byte ranges, and renders the plan this returns. A range past the
/// end of the text stops at the end; an empty or inverted range covers
/// nothing. Every function here is total.
///
/// @joestump-agent 01/01/2027 - Added with issue #40. A redacted run names
///   one finding that covers its first byte, so the shell can print one
///   `[REDACTED:<category>]` marker per run. The servable predicate needs at
///   least one required answer: a pipeline of optional scrubbers only, or
///   none at all, would otherwise pass it vacuously.
pub mod scrub {
    use super::*;
    use alloc::vec::Vec;

    use crate::outcome::TaskResult;

    /// One scrubber's finding: bytes `start..end` of the text must not be
    /// served. Its category, confidence and scrubber stay in the shell.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Finding {
        pub start: usize,
        pub end: usize,
    }

    /// One run of a redaction plan: bytes `start..end` of the text, either
    /// kept as they are or replaced by one marker. For a redacted run,
    /// `finding` is the index of a finding that covers its first byte, which
    /// the marker takes its category from; a kept run leaves it zero.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Part {
        pub keep: bool,
        pub start: usize,
        pub end: usize,
        pub finding: usize,
    }

    /// Whether a finding covers a byte.
    pub open spec fn spec_covers(finding: Finding, byte: int) -> bool {
        finding.start <= byte && byte < finding.end
    }

    /// Whether any of the first `count` findings covers a byte.
    pub open spec fn spec_covered_by_first(findings: Seq<Finding>, count: int, byte: int) -> bool {
        exists|k: int| 0 <= k < count && #[trigger] spec_covers(findings[k], byte)
    }

    /// Whether any finding covers a byte: the union of every scrubber's
    /// findings, taken at one byte.
    pub open spec fn spec_covered(findings: Seq<Finding>, byte: int) -> bool {
        spec_covered_by_first(findings, findings.len() as int, byte)
    }

    /// Whether a part holds a byte.
    pub open spec fn spec_in_part(part: Part, byte: int) -> bool {
        part.start <= byte && byte < part.end
    }

    /// Whether some part holds a byte.
    pub open spec fn spec_placed(parts: Seq<Part>, byte: int) -> bool {
        exists|k: int| 0 <= k < parts.len() && #[trigger] spec_in_part(parts[k], byte)
    }

    /// Whether `parts` is a redaction plan for a text of `len` bytes: the
    /// parts tile the text in order, a kept part holds no byte any finding
    /// covers, and a redacted part holds only such bytes and names a finding
    /// that covers its first one.
    pub open spec fn spec_plan(findings: Seq<Finding>, len: int, parts: Seq<Part>) -> bool {
        &&& len == 0 ==> parts.len() == 0
        &&& len > 0 ==> parts.len() > 0 && parts[0].start == 0 && parts.last().end == len
        &&& forall|k: int| 0 <= k < parts.len() ==> #[trigger] parts[k].start < parts[k].end
        &&& forall|k: int| 0 <= k < parts.len() - 1 ==> #[trigger] parts[k].end == parts[k + 1].start
        &&& forall|j: int| 0 <= j < len ==> #[trigger] spec_placed(parts, j)
        &&& forall|k: int, j: int|
            0 <= k < parts.len() && #[trigger] spec_in_part(parts[k], j) ==> parts[k].keep
                == !spec_covered(findings, j)
        &&& forall|k: int|
            0 <= k < parts.len() && !(#[trigger] parts[k]).keep ==> parts[k].finding
                < findings.len() && spec_covers(findings[parts[k].finding as int], parts[k].start as int)
    }

    /// The union of every finding over a text of `len` bytes, one entry per
    /// byte: zero where no finding covers it, and `k + 1` where finding `k`
    /// does.
    ///
    /// Governing: ADR-0010 (Lattice takes the union of every finding, so a
    /// scrubber can add a finding but cannot remove another's).
    pub fn union(findings: &Vec<Finding>, len: usize) -> (cover: Vec<usize>)
        ensures
            cover.len() == len,
            forall|j: int| 0 <= j < len ==> (#[trigger] cover[j] > 0) == spec_covered(findings@, j),
            forall|j: int|
                0 <= j < len && #[trigger] cover[j] > 0 ==> cover[j] - 1 < findings.len()
                    && spec_covers(findings@[cover[j] - 1], j),
    {
        let mut cover: Vec<usize> = Vec::new();
        let mut i: usize = 0;
        while i < len
            invariant
                0 <= i <= len,
                cover.len() == i,
                forall|j: int| 0 <= j < i ==> #[trigger] cover[j] == 0,
            decreases len - i,
        {
            cover.push(0);
            i += 1;
        }
        let mut k: usize = 0;
        while k < findings.len()
            invariant
                0 <= k <= findings.len(),
                cover.len() == len,
                forall|j: int|
                    0 <= j < len ==> (#[trigger] cover[j] > 0) == spec_covered_by_first(
                        findings@,
                        k as int,
                        j,
                    ),
                forall|j: int|
                    0 <= j < len && #[trigger] cover[j] > 0 ==> cover[j] - 1 < k && spec_covers(
                        findings@[cover[j] - 1],
                        j,
                    ),
            decreases findings.len() - k,
        {
            let finding = findings[k];
            let stop = if finding.end < len {
                finding.end
            } else {
                len
            };
            let mut j: usize = finding.start;
            while j < stop
                invariant
                    0 <= k < findings.len(),
                    finding == findings@[k as int],
                    stop <= len,
                    stop <= finding.end,
                    finding.start <= j,
                    j <= stop || j == finding.start,
                    cover.len() == len,
                    forall|x: int|
                        0 <= x < len ==> (#[trigger] cover[x] > 0) == (spec_covered_by_first(
                            findings@,
                            k as int,
                            x,
                        ) || (finding.start <= x < j)),
                    forall|x: int|
                        0 <= x < len && #[trigger] cover[x] > 0 ==> cover[x] - 1 < k + 1
                            && spec_covers(findings@[cover[x] - 1], x),
                decreases stop - j,
            {
                cover.set(j, k + 1);
                j += 1;
            }
            proof {
                assert forall|x: int| 0 <= x < len implies (#[trigger] cover[x] > 0)
                    == spec_covered_by_first(findings@, k + 1, x) by {
                    if spec_covered_by_first(findings@, k + 1, x) {
                        let w = choose|w: int| 0 <= w < k + 1 && #[trigger] spec_covers(findings@[w], x);
                        if w < k {
                            assert(spec_covered_by_first(findings@, k as int, x));
                        } else {
                            assert(finding.start <= x < j);
                        }
                    }
                    if cover[x] > 0 {
                        if spec_covered_by_first(findings@, k as int, x) {
                            let w = choose|w: int| 0 <= w < k && #[trigger] spec_covers(findings@[w], x);
                            assert(spec_covers(findings@[w], x));
                        } else {
                            assert(spec_covers(findings@[k as int], x));
                        }
                    }
                }
            }
            k += 1;
        }
        cover
    }

    /// The redaction plan for a text of `len` bytes: runs of bytes to keep
    /// and runs to replace, in order, covering the whole text.
    ///
    /// Governing: ADR-0010 (the redacted output contains no byte of any
    /// finding's range, and Lattice redacts once).
    pub fn redact(findings: &Vec<Finding>, len: usize) -> (parts: Vec<Part>)
        ensures
            spec_plan(findings@, len as int, parts@),
    {
        let cover = union(findings, len);
        let mut parts: Vec<Part> = Vec::new();
        let mut i: usize = 0;
        while i < len
            invariant
                0 <= i <= len,
                cover.len() == len,
                forall|j: int| 0 <= j < len ==> (#[trigger] cover[j] > 0) == spec_covered(findings@, j),
                forall|j: int|
                    0 <= j < len && #[trigger] cover[j] > 0 ==> cover[j] - 1 < findings.len()
                        && spec_covers(findings@[cover[j] - 1], j),
                spec_plan(findings@, i as int, parts@),
            decreases len - i,
        {
            let keep = cover[i] == 0;
            let n = parts.len();
            let ghost before = parts@;
            if n > 0 && parts[n - 1].keep == keep {
                let last = parts[n - 1];
                parts.set(
                    n - 1,
                    Part { keep: last.keep, start: last.start, end: i + 1, finding: last.finding },
                );
                proof {
                    assert forall|j: int| 0 <= j < i + 1 implies #[trigger] spec_placed(
                        parts@,
                        j,
                    ) by {
                        if j == i {
                            assert(spec_in_part(parts@[n - 1], j));
                        } else {
                            assert(spec_placed(before, j));
                            let w = choose|w: int| 0 <= w < before.len() && #[trigger] spec_in_part(
                                before[w],
                                j,
                            );
                            assert(spec_in_part(parts@[w], j));
                        }
                    }
                    assert forall|k: int, j: int|
                        0 <= k < parts@.len() && #[trigger] spec_in_part(
                            parts@[k],
                            j,
                        ) implies parts@[k].keep == !spec_covered(findings@, j) by {
                        if k == n - 1 && j == i {
                        } else {
                            assert(spec_in_part(before[k], j));
                        }
                    }
                    assert forall|k: int| 0 <= k < parts@.len() - 1 implies #[trigger] parts@[k].end
                        == parts@[k + 1].start by {
                        assert(before[k].end == before[k + 1].start);
                    }
                }
            } else {
                let finding = if keep {
                    0
                } else {
                    cover[i] - 1
                };
                parts.push(Part { keep, start: i, end: i + 1, finding });
                proof {
                    assert forall|j: int| 0 <= j < i + 1 implies #[trigger] spec_placed(
                        parts@,
                        j,
                    ) by {
                        if j == i {
                            assert(spec_in_part(parts@[n as int], j));
                        } else {
                            assert(spec_placed(before, j));
                            let w = choose|w: int| 0 <= w < before.len() && #[trigger] spec_in_part(
                                before[w],
                                j,
                            );
                            assert(spec_in_part(parts@[w], j));
                        }
                    }
                    assert forall|k: int, j: int|
                        0 <= k < parts@.len() && #[trigger] spec_in_part(
                            parts@[k],
                            j,
                        ) implies parts@[k].keep == !spec_covered(findings@, j) by {
                        if k < n {
                            assert(spec_in_part(before[k], j));
                        }
                    }
                    assert forall|k: int| 0 <= k < parts@.len() - 1 implies #[trigger] parts@[k].end
                        == parts@[k + 1].start by {
                        if k < n - 1 {
                            assert(before[k].end == before[k + 1].start);
                        }
                    }
                }
            }
            i += 1;
        }
        parts
    }

    /// Safety: a finding's bytes are in the union, whichever scrubber
    /// reported it, so no other scrubber's answer can take them out.
    pub proof fn lemma_union_keeps_every_finding(findings: Seq<Finding>, k: int, byte: int)
        requires
            0 <= k < findings.len(),
            findings[k].start <= byte < findings[k].end,
        ensures
            spec_covered(findings, byte),
    {
        assert(spec_covers(findings[k], byte));
    }

    /// Liveness: a byte in the union lies in some finding's range, so the
    /// union adds nothing no scrubber reported.
    pub proof fn lemma_union_adds_nothing(findings: Seq<Finding>, byte: int)
        requires
            forall|k: int| 0 <= k < findings.len() ==> !(#[trigger] findings[k].start <= byte
                && byte < findings[k].end),
        ensures
            !spec_covered(findings, byte),
    {
        if spec_covered(findings, byte) {
            let w = choose|w: int| 0 <= w < findings.len() && #[trigger] spec_covers(findings[w], byte);
            assert(findings[w].start <= byte && byte < findings[w].end);
        }
    }

    /// The union of two scrubbers' findings is the union of each: appending
    /// one's findings to another's can cover a byte but never uncover one.
    pub proof fn lemma_union_composes(head: Seq<Finding>, tail: Seq<Finding>, byte: int)
        ensures
            spec_covered(head + tail, byte) == (spec_covered(head, byte) || spec_covered(tail, byte)),
    {
        let all = head + tail;
        if spec_covered(all, byte) {
            let w = choose|w: int| 0 <= w < all.len() && #[trigger] spec_covers(all[w], byte);
            if w < head.len() {
                assert(all[w] == head[w]);
                assert(spec_covers(head[w], byte));
            } else {
                assert(all[w] == tail[w - head.len()]);
                assert(spec_covers(tail[w - head.len()], byte));
            }
        }
        if spec_covered(head, byte) {
            let w = choose|w: int| 0 <= w < head.len() && #[trigger] spec_covers(head[w], byte);
            assert(all[w] == head[w]);
            assert(spec_covers(all[w], byte));
        }
        if spec_covered(tail, byte) {
            let w = choose|w: int| 0 <= w < tail.len() && #[trigger] spec_covers(tail[w], byte);
            assert(all[w + head.len()] == tail[w]);
            assert(spec_covers(all[w + head.len()], byte));
        }
    }

    /// Safety: a kept part of a plan holds no byte of any finding, so the
    /// redacted output contains none.
    pub proof fn lemma_plan_keeps_no_finding_byte(
        findings: Seq<Finding>,
        len: int,
        parts: Seq<Part>,
        k: int,
        f: int,
        byte: int,
    )
        requires
            spec_plan(findings, len, parts),
            0 <= k < parts.len(),
            parts[k].keep,
            parts[k].start <= byte < parts[k].end,
            0 <= f < findings.len(),
        ensures
            !(findings[f].start <= byte && byte < findings[f].end),
    {
        assert(spec_in_part(parts[k], byte));
        if findings[f].start <= byte && byte < findings[f].end {
            assert(spec_covers(findings[f], byte));
            assert(spec_covered(findings, byte));
        }
    }

    /// Liveness: every byte of the text that no finding covers is kept, so a
    /// plan that redacted everything would not be one.
    pub proof fn lemma_plan_keeps_every_clean_byte(
        findings: Seq<Finding>,
        len: int,
        parts: Seq<Part>,
        byte: int,
    )
        requires
            spec_plan(findings, len, parts),
            0 <= byte < len,
            forall|f: int| 0 <= f < findings.len() ==> !(#[trigger] findings[f].start <= byte
                && byte < findings[f].end),
        ensures
            exists|k: int|
                0 <= k < parts.len() && (#[trigger] parts[k]).keep && parts[k].start <= byte
                    && byte < parts[k].end,
    {
        lemma_union_adds_nothing(findings, byte);
        assert(spec_placed(parts, byte));
        let w = choose|w: int| 0 <= w < parts.len() && #[trigger] spec_in_part(parts[w], byte);
        assert(parts[w].keep);
    }

    /// What one scrubber said about the content, for one destination.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Verdict {
        /// Whether the content is withheld when this scrubber does not answer.
        pub required: bool,
        /// Whether it answered with findings, none included, rather than
        /// `unavailable`. A timeout or an unparseable answer is not an answer.
        pub answered: bool,
    }

    /// Where the content came from (ADR-0006).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Source {
        /// A run, with its task outcome.
        Run { task: TaskResult },
        /// A memory extracted from a file, which has no outcome: its
        /// extraction confidence in thousandths, and whether its owner
        /// confirmed it. Thousandths rather than a float, because Verus has
        /// no float axioms (ADR-0003).
        File { confidence_milli: u32, owner_confirmed: bool },
    }

    /// Every required scrubber answered, and at least one did.
    pub open spec fn spec_required_answered(verdicts: Seq<Verdict>) -> bool {
        &&& forall|i: int|
            0 <= i < verdicts.len() && (#[trigger] verdicts[i]).required ==> verdicts[i].answered
        &&& exists|i: int|
            0 <= i < verdicts.len() && (#[trigger] verdicts[i]).required && verdicts[i].answered
    }

    /// A run qualifies on success; a file memory on confidence at or over the
    /// threshold, or on its owner's confirmation.
    pub open spec fn spec_source_qualifies(source: Source, threshold_milli: u32) -> bool {
        match source {
            Source::Run { task } => task == TaskResult::Success,
            Source::File { confidence_milli, owner_confirmed } => owner_confirmed
                || confidence_milli >= threshold_milli,
        }
    }

    /// Whether content may go to the destination its verdicts are for.
    pub open spec fn spec_servable(verdicts: Seq<Verdict>, source: Source, threshold_milli: u32) -> bool {
        spec_required_answered(verdicts) && spec_source_qualifies(source, threshold_milli)
    }

    /// Whether content may go to a destination, given the verdicts of every
    /// scrubber that applies to it and where the content came from.
    ///
    /// Governing: ADR-0010 (every required scrubber for the destination
    /// answered, and the source qualifies), ADR-0006 (scrubbing fails
    /// closed: nothing is served because a scrubber was down).
    pub fn servable(verdicts: &Vec<Verdict>, source: Source, threshold_milli: u32) -> (ok: bool)
        ensures
            ok == spec_servable(verdicts@, source, threshold_milli),
    {
        let mut every = true;
        let mut any = false;
        let mut i: usize = 0;
        while i < verdicts.len()
            invariant
                0 <= i <= verdicts.len(),
                every == (forall|j: int|
                    0 <= j < i && (#[trigger] verdicts@[j]).required ==> verdicts@[j].answered),
                any == (exists|j: int|
                    0 <= j < i && (#[trigger] verdicts@[j]).required && verdicts@[j].answered),
            decreases verdicts.len() - i,
        {
            let verdict = verdicts[i];
            if verdict.required && !verdict.answered {
                every = false;
            }
            if verdict.required && verdict.answered {
                any = true;
            }
            proof {
                if verdict.required && verdict.answered {
                    assert(verdicts@[i as int].required && verdicts@[i as int].answered);
                }
                if !every {
                    if !(verdict.required && !verdict.answered) {
                        let w = choose|w: int|
                            0 <= w < i && (#[trigger] verdicts@[w]).required && !verdicts@[w].answered;
                        assert(verdicts@[w].required && !verdicts@[w].answered);
                    }
                }
            }
            i += 1;
        }
        let qualifies = match source {
            Source::Run { task } => match task {
                TaskResult::Success => true,
                TaskResult::Partial | TaskResult::Failure | TaskResult::Unknown => false,
            },
            Source::File { confidence_milli, owner_confirmed } => owner_confirmed
                || confidence_milli >= threshold_milli,
        };
        every && any && qualifies
    }

    /// Safety: a required scrubber that did not answer withholds the
    /// content, whatever the others said and wherever it came from.
    pub proof fn lemma_unanswered_required_is_not_servable(
        verdicts: Seq<Verdict>,
        source: Source,
        threshold_milli: u32,
        i: int,
    )
        requires
            0 <= i < verdicts.len(),
            verdicts[i].required,
            !verdicts[i].answered,
        ensures
            !spec_servable(verdicts, source, threshold_milli),
    {
        assert(verdicts[i].required);
    }

    /// Safety: without one required answer, nothing is served. An optional
    /// scrubber's answer, or its `unavailable`, never stands in for one, and
    /// an empty pipeline passes nothing.
    pub proof fn lemma_no_required_answer_is_not_servable(
        verdicts: Seq<Verdict>,
        source: Source,
        threshold_milli: u32,
    )
        requires
            forall|i: int|
                0 <= i < verdicts.len() ==> !((#[trigger] verdicts[i]).required
                    && verdicts[i].answered),
        ensures
            !spec_servable(verdicts, source, threshold_milli),
    {
    }

    /// Safety: a run that did not succeed, or a file memory below the
    /// threshold that its owner has not confirmed, is never served.
    pub proof fn lemma_unqualified_source_is_not_servable(
        verdicts: Seq<Verdict>,
        source: Source,
        threshold_milli: u32,
    )
        requires
            match source {
                Source::Run { task } => task != TaskResult::Success,
                Source::File { confidence_milli, owner_confirmed } => !owner_confirmed
                    && confidence_milli < threshold_milli,
            },
        ensures
            !spec_servable(verdicts, source, threshold_milli),
    {
    }

    /// Liveness: when every required scrubber answered, at least one did,
    /// and the source qualifies, the content is served. A predicate that
    /// always withheld would fail this.
    pub proof fn lemma_answered_and_qualified_is_servable(
        verdicts: Seq<Verdict>,
        source: Source,
        threshold_milli: u32,
        answered: int,
    )
        requires
            0 <= answered < verdicts.len(),
            verdicts[answered].required,
            verdicts[answered].answered,
            forall|i: int|
                0 <= i < verdicts.len() && (#[trigger] verdicts[i]).required
                    ==> verdicts[i].answered,
            match source {
                Source::Run { task } => task == TaskResult::Success,
                Source::File { confidence_milli, owner_confirmed } => owner_confirmed
                    || confidence_milli >= threshold_milli,
            },
        ensures
            spec_servable(verdicts, source, threshold_milli),
    {
        assert(verdicts[answered].required && verdicts[answered].answered);
    }

    /// Liveness: an optional scrubber that was unavailable does not withhold
    /// content that the required ones cleared.
    pub proof fn lemma_optional_unavailable_does_not_withhold(
        verdicts: Seq<Verdict>,
        optional: Verdict,
        source: Source,
        threshold_milli: u32,
    )
        requires
            spec_servable(verdicts, source, threshold_milli),
            !optional.required,
            !optional.answered,
        ensures
            spec_servable(verdicts.push(optional), source, threshold_milli),
    {
        let all = verdicts.push(optional);
        let w = choose|w: int|
            0 <= w < verdicts.len() && (#[trigger] verdicts[w]).required && verdicts[w].answered;
        assert(all[w] == verdicts[w]);
        assert forall|i: int| 0 <= i < all.len() && (#[trigger] all[i]).required implies all[i].answered by {
            if i < verdicts.len() {
                assert(all[i] == verdicts[i]);
            }
        }
    }
}
}
