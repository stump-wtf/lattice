.PHONY: build test lint check proofs verify mutants boundary image clean

build:
	cargo build --workspace --locked

test:
	cargo test --workspace --locked

lint:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --locked -- -D warnings

check: lint test boundary

# The proofs: run after any change to the core. Needs Verus; `check` does not.
proofs: verify mutants

# Verus Verification
#
# `make verify` proves the outcome, evaluation and promotion decisions in
# `lattice-decision-core`. Verus ships its own pinned Rust toolchain, so it
# does not run under the 1.96 the rest of this Makefile uses, and it is not
# part of `check`: it needs the Verus binary, which CI installs and a clean
# checkout does not have.
#
# Expects Verus release 0.2026.12.20.7c69201, the release `Cargo.toml` pins
# `vstd` to; the verifier rejects any other `vstd`. To install:
#   rustup toolchain install 1.100.1
#   download, from https://github.com/verus-lang/verus/releases, the asset
#   verus-0.2026.12.20.7c69201-<platform>.zip of tag
#   release/0.2026.12.20.7c69201, unzip it, and put its directory on
#   PATH (it holds `verus` and `cargo-verus`).
#
# The run is green only when it prints the result line and at least the
# number of verified items in `verification/floor.txt`, and the core uses
# no trusted code (`--no-cheating`). `cargo verus verify` would also check
# `vstd` itself, which refuses that flag, so the target is `focus`.
#
# @joestump-agent 12/26/2026 - Added with the scaffold.
VERUS_TOOLCHAIN := 1.100.1
FLOOR := $(shell cat verification/floor.txt)

verify:
	@mkdir -p target
	@RUSTUP_TOOLCHAIN=$(VERUS_TOOLCHAIN) cargo verus focus -p lattice-decision-core --release -- --no-cheating 2>&1 | tee target/verus.log | grep -E '^(error|warning: verification|verification results)' || true
	@python3 verification/check.py --log target/verus.log --floor $(FLOOR)

# Each file in verification/mutants/ is a patch that puts one bug into the
# core. A mutant that still verifies means a proof is too weak to catch the
# bug it was written for, so the build fails.
mutants:
	python3 verification/mutants.py

# The core boundary: no_std, only vstd, and no public `requires`. A public
# function with a precondition is unchecked at every call site, because the
# shell is not verified.
boundary:
	python3 verification/boundary.py

# The container image, for the host's own architecture. CI publishes amd64.
image:
	docker build -t lattice:dev .

clean:
	cargo clean
