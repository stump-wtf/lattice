#!/usr/bin/env python3
"""Read a Verus log and fail unless it proves what the floor says.

Exit code alone is not evidence: a run that checked nothing, or that used
trusted code, also exits 0. This reads the result line instead.
"""
import argparse
import re
import sys


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--log", required=True)
    parser.add_argument("--floor", type=int, required=True)
    args = parser.parse_args()
    text = open(args.log, encoding="utf-8", errors="replace").read()
    results = re.findall(r"verification results::?\s+(\d+) verified, (\d+) errors", text)
    if not results:
        print("verify: no result line; nothing was checked", file=sys.stderr)
        return 1
    verified = sum(int(pair[0]) for pair in results)
    errors = sum(int(pair[1]) for pair in results)
    if errors:
        print(f"verify: {errors} errors", file=sys.stderr)
        return 1
    if verified < args.floor:
        print(
            f"verify: {verified} verified, below the floor of {args.floor}; "
            "a proof was dropped or the floor must rise",
            file=sys.stderr,
        )
        return 1
    print(f"verify: {verified} verified, 0 errors (floor {args.floor})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
