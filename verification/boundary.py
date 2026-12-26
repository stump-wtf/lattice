#!/usr/bin/env python3
"""The core boundary: no_std, only vstd, no public `requires`."""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
CORE = ROOT / "crates" / "lattice-decision-core"


def main() -> int:
    failures = []
    source = (CORE / "src" / "lib.rs").read_text(encoding="utf-8")
    if "#![no_std]" not in source:
        failures.append("core is not no_std: add `#![no_std]` to lib.rs")
    manifest = (CORE / "Cargo.toml").read_text(encoding="utf-8")
    deps = re.search(r"^\[dependencies\]\n(.*?)^(?:\[|\Z)", manifest, re.S | re.M)
    names = [
        re.split(r"[.=\s]", line.strip(), maxsplit=1)[0]
        for line in (deps.group(1) if deps else "").splitlines()
        if "=" in line
    ]
    for name in names:
        if name != "vstd":
            failures.append(f"core depends on `{name}`; only vstd is allowed")
    for match in re.finditer(r"pub fn (\w+)\((.*?)\)(.*?)\{", source, re.S):
        name, params, rest = match.group(1), match.group(2), match.group(3)
        if re.search(r"\brequires\b", rest.split("ensures")[0]) and not name.startswith("lemma_"):
            failures.append(f"public function `{name}` has a `requires`; make it total")
    if not re.search(r"verify\s*=\s*true", manifest):
        failures.append("core has no `[package.metadata.verus] verify = true`; cargo verus skips it")
    if failures:
        for failure in failures:
            print(f"boundary: {failure}", file=sys.stderr)
        return 1
    print("boundary: core is no_std, depends only on vstd, and has no public requires")
    return 0


if __name__ == "__main__":
    sys.exit(main())
