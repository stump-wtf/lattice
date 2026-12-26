#!/usr/bin/env python3
"""Run every mutant in verification/mutants/ against `make verify`.

A mutant is a patch that puts one bug into the core. A mutant that still
verifies means the proof is too weak to catch that bug; a mutant that does
not apply or does not compile is a stale mutant. Either fails the build.

@joestump 12/26/2026 - A mutant counts as caught only when Verus reports a
  failed proof. Any non-zero exit used to count, so a mutant that did not
  compile passed, and so did every mutant with no Verus installed.
"""
import argparse
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
MUTANTS = ROOT / "verification" / "mutants"
CORE = ROOT / "crates" / "lattice-decision-core" / "src" / "lib.rs"


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--toolchain", default="1.100.1")
    args = parser.parse_args()
    floor = (ROOT / "verification" / "floor.txt").read_text().strip()
    original = CORE.read_text(encoding="utf-8")
    failures = []
    for mutant in sorted(MUTANTS.glob("*.patch")):
        try:
            subprocess.run(
                ["git", "apply", "--check", str(mutant)],
                cwd=ROOT,
                check=True,
                capture_output=True,
            )
        except subprocess.CalledProcessError as error:
            failures.append(f"{mutant.name}: does not apply: {error.stderr.decode().strip()}")
            continue
        try:
            subprocess.run(["git", "apply", str(mutant)], cwd=ROOT, check=True, capture_output=True)
            result = subprocess.run(
                [
                    "cargo",
                    "verus",
                    "focus",
                    "-p",
                    "lattice-decision-core",
                    "--release",
                    "--",
                    "--no-cheating",
                ],
                cwd=ROOT,
                env={"PATH": __import__("os").environ["PATH"], "RUSTUP_TOOLCHAIN": args.toolchain},
                capture_output=True,
                text=True,
            )
            log = result.stdout + result.stderr
            results = re.findall(r"verification results::?\s+\d+ verified, (\d+) errors", log)
            if not results:
                tail = " | ".join(log.strip().splitlines()[-3:])
                failures.append(f"{mutant.name}: Verus reported no result: {tail}")
            elif not any(int(errors) for errors in results):
                failures.append(f"{mutant.name}: still verifies; the proof is too weak")
        finally:
            CORE.write_text(original, encoding="utf-8")
    if failures:
        for failure in failures:
            print(f"mutants: {failure}", file=sys.stderr)
        print(f"mutants: {floor} is the floor", file=sys.stderr)
        return 1
    print("mutants: every mutant fails verification")
    return 0


if __name__ == "__main__":
    sys.exit(main())
