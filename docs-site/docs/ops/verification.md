---
title: Verification
sidebar_position: 8
description: How Lattice proves its decision core with Verus, holds the proofs to a floor, checks them with mutants, and guards the core boundary.
---

# Verification

The decision core is proved with [Verus](https://github.com/verus-lang/verus),
a verifier for Rust. Tests show the code works on the inputs someone thought
of; the proofs show the specified properties hold on every input. Four gates
keep the proofs honest, because a green verifier run on its own proves less
than it looks like.

| Gate | Command | Fails when | Needs Verus |
|---|---|---|---|
| Proofs | `make verify` | A proof fails, nothing was checked, trusted code was used, or fewer items verified than the floor | Yes |
| Floor | part of `make verify` | The verified count dropped below `verification/floor.txt` | Yes |
| Mutants | `make mutants` | A deliberately broken core still verifies, or a mutant no longer applies | Yes |
| Boundary | `make boundary` | The core is not `no_std`, depends on anything but `vstd`, has a public `requires`, or is not marked for Verus | No |

`make check` runs lint, tests and the boundary check, and needs no Verus.
`make proofs` runs `verify` then `mutants`. CI runs `make boundary proofs` on
every pull request and every push to `main`, with Verus installed from its
release archive and checked against a pinned SHA-256.

## What is proved

| Property | Where | Record |
|---|---|---|
| The telemetry error flag is set exactly when at least one span reported an error; a reported task outcome is passed through untouched | `outcome::derive` | [ADR-0002](/decisions/ADR-0002-three-fields-never-one) |
| A non-empty run whose spans all errored is flagged, and one whose spans are all clean is not | `outcome::lemma_error_flag_is_exact` | ADR-0002 |
| The flag over a run split in two is the flag over either half, so merging exports can set it but never clear it | `outcome::lemma_error_flag_composes` | ADR-0002 |
| `error_rate` is `0.0`, not NaN, with no operations | `outcome::error_rate` | [ADR-0003](/decisions/ADR-0003-pure-core-verified-with-verus) |
| An evaluation exists only if every citation names a span of its own run | `evaluation::new`, `cites_in_bounds` | ADR-0002 |
| `Promote` only when the judge is calibrated, the task outcome is `success`, there are runs, and no fewer than the baseline | `promotion::compare` | ADR-0003 |
| Anything but `Promote` names at least one failing gate, and no failing gate means `Promote` | `promotion::compare` | ADR-0003 |

The requirements these implement are in the
[evaluation spec](/specs/evaluation/spec).

### What is not proved

**The score range.** Verus ships no floating-point axioms, on purpose, so an
executable `0.0 <= v` cannot be tied to the same comparison in a
specification. Instead of assuming an axiom, a judge's score is a `Score`
newtype whose only constructor, `Score::new`, refuses NaN and anything outside
`[0, 1]`. The range holds by construction and is covered by tests, not by a
proof.

**The shell.** Nothing in `lattice-shell` is verified. That is why the
boundary rule exists: the core must be safe to call with whatever the shell
has.

## `make verify`

Verus ships its own pinned Rust toolchain, separate from the Rust 1.96 the
rest of the workspace uses. To install the pinned release:

```bash
rustup toolchain install 1.100.1
# From https://github.com/verus-lang/verus/releases, tag
# release/0.2026.12.20.7c69201, download the asset
# verus-0.2026.12.20.7c69201-<platform>.zip, unzip it, and put the
# unzipped directory on PATH. It holds `verus` and `cargo-verus`.
make verify
```

The release must be exactly `0.2026.12.20.7c69201`: the workspace pins `vstd`
to the same release tag, and the verifier rejects any other `vstd`. Bump both
together.

The target runs:

```bash
RUSTUP_TOOLCHAIN=1.100.1 cargo verus focus -p lattice-decision-core --release -- --no-cheating
```

- `focus` verifies the core without re-verifying `vstd` itself, which would
  refuse the next flag.
- `--no-cheating` refuses trusted escape hatches such as `assume`, so every
  obligation is discharged by the verifier rather than taken on trust.

The log goes to `target/verus.log`, and
[`verification/check.py`](https://github.com/stump-wtf/lattice/blob/main/verification/check.py)
reads it. An exit code of 0 is not evidence on its own: a run that checked
nothing also exits 0. So the check passes only when the log has a
`verification results:: N verified, 0 errors` line and `N` is at or above the
floor:

```text
verify: 59 verified, 0 errors (floor 59)
```

## The floor

[`verification/floor.txt`](https://github.com/stump-wtf/lattice/blob/main/verification/floor.txt)
holds the minimum number of verified items, currently 59. If a proof is
deleted, or a function quietly drops out of verification, the count falls
and the build fails with:

```text
verify: 57 verified, below the floor of 59; a proof was dropped or the floor must rise
```

When you add proofs, raise the floor to the new count in the same change, so
the new proofs are held too.

## Mutants

A proof is only as strong as its postcondition. A lemma that states the wrong
thing verifies just as green as one that states the right thing. Mutants
check that the proofs would notice a real bug.

Each file in
[`verification/mutants/`](https://github.com/stump-wtf/lattice/tree/main/verification/mutants)
is a patch that puts one bug into the core.
[`verification/mutants.py`](https://github.com/stump-wtf/lattice/blob/main/verification/mutants.py)
applies each one in turn, runs the verifier, and restores the file. The build
fails if a mutant:

- **still verifies**, meaning a proof is too weak to catch the bug it was
  written for;
- **does not apply**, meaning the core moved on and the mutant is stale;
- **gets no verification result**, for example because it does not compile.
  A mutant counts as caught only when Verus reports a failed proof, not on any
  non-zero exit.

| Mutant | The bug |
|---|---|
| `001-error-flag-ignores-last-span.patch` | `derive` skips the last span's error, so a clean-looking run hides a failure |
| `002-promote-without-calibration.patch` | `compare` stops checking that the judge was calibrated |
| `003-promote-on-unknown-outcome.patch` | `compare` treats an `unknown` task outcome as a success |
| `004-evaluation-accepts-foreign-citation.patch` | `evaluation::new` accepts a citation outside the run |
| `005-compare-never-promotes.patch` | `compare` never promotes, and its liveness clause is weakened to match |

When you change a lemma, break the transition it protects, confirm that
`make verify` fails, and keep that break as a new mutant.

## The boundary

[`verification/boundary.py`](https://github.com/stump-wtf/lattice/blob/main/verification/boundary.py)
checks the rules that make the core provable and safe to call:

| Check | Why |
|---|---|
| `lib.rs` contains `#![no_std]` | No clock, socket, file or thread to reach for |
| `[dependencies]` holds only `vstd` | Any other crate is unverified code inside the core |
| No `pub fn` has a `requires` (proof lemmas named `lemma_*` may) | The shell is not verified, so a public precondition is unchecked at every call site |
| `Cargo.toml` has `[package.metadata.verus] verify = true` | Without it, `cargo verus` silently skips the crate |

It needs only Python, so it runs in `make check` on every machine.

## Three lessons

These cost time while the proofs were written, and are kept in
[AGENTS.md](https://github.com/stump-wtf/lattice/blob/main/AGENTS.md) so they
are not learned twice.

### Verus ships no float axioms on purpose

An executable `0.0 <= v` cannot be tied to the same expression in a spec, and
`assume` is forbidden by `--no-cheating`. Do not try to prove the score range.
It is a `Score` newtype, a type rather than a proof
([ADR-0003](/decisions/ADR-0003-pure-core-verified-with-verus)).

### A lemma with a vacuous hypothesis is false

"All spans errored implies the flag is set" holds for no run and fails for an
empty one: an empty run satisfies "all spans errored" and is not flagged.
Read the failing obligation before adding an `assert`. The fix here was
`requires observed.len() > 0` on `lemma_flag_all_flagged` and
`lemma_error_flag_is_exact`: proof lemmas may carry a precondition, public
executable functions may not.

### Safety alone is satisfied by doing nothing

A `compare` that always answered `Hold` passed every safety property: it never
promoted anything it should not. Every gate needs a liveness clause too, here
"no failing gates implies `Promote`", and a mutant that breaks it.
`005-compare-never-promotes.patch` patches both the code *and* the spec,
which AGENTS.md calls the shape every mutant should have.
