//! The promotion gates that rest on floats, which Verus cannot prove
//! (ADR-0003), and the candidate that must get through them all.
//!
//! @joestump 12/26/2026 - Added after a candidate with no successes, one with
//!   a NaN quality and one with latency rising from zero were each promoted.
use lattice_decision_core::outcome::TaskResult;
use lattice_decision_core::promotion::{Arm, Baseline, Candidate, Decision, Policy, compare};

const NAN: f64 = f64::NAN;

fn arm() -> Arm {
    Arm {
        runs: 10,
        successes: 10,
        partials: 0,
        quality: Some(0.9),
        latency_p50_ns: 100,
        tokens: Some(100),
        cost_minor: None,
    }
}

fn policy() -> Policy {
    Policy {
        min_success_rate: 0.9,
        max_quality_drop: 0.05,
        max_latency_rise: 0.1,
        max_token_rise: 0.1,
    }
}

fn decide(policy: &Policy, baseline: Arm, candidate: Arm) -> Decision {
    let baseline = Baseline {
        arm: baseline,
        judge_calibrated: true,
    };
    let candidate = Candidate {
        arm: candidate,
        task: TaskResult::Success,
    };
    compare(policy, &baseline, &candidate)
}

#[test]
fn a_candidate_that_clears_every_gate_is_promoted() {
    assert_eq!(decide(&policy(), arm(), arm()), Decision::Promote);
    let at_the_limit = Arm {
        successes: 9,
        ..arm()
    };
    assert_eq!(decide(&policy(), arm(), at_the_limit), Decision::Promote);
}

#[test]
fn a_candidate_that_misses_one_threshold_holds_on_that_gate() {
    let zero_latency = || Arm {
        latency_p50_ns: 0,
        ..arm()
    };
    let zero_tokens = || Arm {
        tokens: Some(0),
        ..arm()
    };
    // name, baseline, candidate, the one gate that fails
    let cases = [
        (
            "no successes",
            arm(),
            Arm {
                successes: 0,
                ..arm()
            },
            "success rate is below the minimum",
        ),
        (
            "too few successes",
            arm(),
            Arm {
                successes: 8,
                ..arm()
            },
            "success rate is below the minimum",
        ),
        (
            "quality fell",
            arm(),
            Arm {
                quality: Some(0.8),
                ..arm()
            },
            "quality dropped",
        ),
        (
            "quality is NaN",
            arm(),
            Arm {
                quality: Some(NAN),
                ..arm()
            },
            "quality dropped",
        ),
        (
            "baseline quality is NaN",
            Arm {
                quality: Some(NAN),
                ..arm()
            },
            arm(),
            "quality dropped",
        ),
        (
            "quality is missing",
            arm(),
            Arm {
                quality: None,
                ..arm()
            },
            "quality is unknown",
        ),
        (
            "slower",
            arm(),
            Arm {
                latency_p50_ns: 120,
                ..arm()
            },
            "latency rose",
        ),
        ("latency from zero", zero_latency(), arm(), "latency rose"),
        (
            "more tokens",
            arm(),
            Arm {
                tokens: Some(120),
                ..arm()
            },
            "tokens rose",
        ),
        ("tokens from zero", zero_tokens(), arm(), "tokens rose"),
        (
            "tokens are missing",
            arm(),
            Arm {
                tokens: None,
                ..arm()
            },
            "tokens are unknown",
        ),
    ];
    for (name, baseline, candidate, gate) in cases {
        let got = decide(&policy(), baseline, candidate);
        assert_eq!(
            got,
            Decision::Hold {
                failing: vec![gate]
            },
            "{name}"
        );
    }
}

#[test]
fn a_threshold_that_is_not_a_number_never_promotes() {
    let policies = [
        Policy {
            min_success_rate: NAN,
            ..policy()
        },
        Policy {
            max_quality_drop: NAN,
            ..policy()
        },
        Policy {
            max_latency_rise: NAN,
            ..policy()
        },
        Policy {
            max_token_rise: NAN,
            ..policy()
        },
    ];
    for policy in &policies {
        assert_ne!(decide(policy, arm(), arm()), Decision::Promote);
    }
}
