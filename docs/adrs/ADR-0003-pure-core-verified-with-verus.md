---
status: accepted
date: 2026-12-26
decision-makers: [joestump]
---

# ADR-0003: A pure decision core, proved with Verus

## Context and Problem Statement

Three decisions in Lattice are quiet when wrong: whether a run
counts as a success, whether an evaluation cites evidence that belongs to
the run it judged, and whether a candidate may replace the incumbent. None
of them crashes when they are wrong; somebody just loses data, money or
trust. Switchman itself proves its failover state machine with Verus, and
the companion follows the same boundary.

## Decision Drivers

* A wrong promotion is silent: the incumbent is replaced and nothing complains.
* Verus cannot see async, tokio, sockets or SQL, so it proves decisions, not services.
* A proof is only as strong as its postcondition, and a green run proves nothing when it checked no item.

## Considered Options

* Tests only
* A pure core proved with Verus, with a thin async shell
* Proofs over the whole binary

## Decision Outcome

Chosen option: **a pure core proved with Verus.** `lattice-decision-core` is
`no_std`, depends only on `vstd`, and holds outcome derivation, evaluation
construction and the promotion gate. Every public function is total: no
`requires`, no panic, a value returned for the bad case. `lattice-shell`
is the shell that reads bytes, calls the core and writes bytes.

Every proved property has two lemmas: a safety one (a bad candidate never
promotes) and a liveness one (a clear candidate is promoted, the flag over
an all-flagged run is set). The first draft had only safety, and a `compare`
that always answered `Hold` would have verified. Mutant 005 breaks both the
code and its spec clause, which is the shape every mutant should have.

Three gates make green mean proved: `make verify` fails below
`verification/floor.txt` and on any trusted code; `make mutants` fails when
a patch that injects a bug still verifies; `make boundary` fails when the
core grows a dependency, loses `no_std`, or gains a public `requires`.

**A score's range is a type, not a proof.** Verus deliberately ships no
axioms about floating point (see its `float.rs` example), so an exec-mode
`0.0 <= v && v <= 1.0` cannot be tied to the same expression in a spec. The
house rule forbids `assume` and hand-written axioms to close that gap, so
the core's `Score` is a newtype whose only constructor refuses NaN and
out-of-range values. An `Evaluation` holds an `Option<Score>`, so it cannot
express an out-of-range score; the construction gate replaces the proof,
and `Score::new` is tested at its boundaries.

### Consequences

* Good, because the promotion gate cannot be weakened by a threshold change without a proof failing.
* Good, because the floor only rises, so a dropped proof is a red build.
* Bad, because Verus is a second toolchain with its own pinned Rust, and it is not part of `make check`.

## More Information

`verification/` holds the gates. Mutants are generated from real edits, so
each one is a bug that existed in the code, not a hand-written diff.
