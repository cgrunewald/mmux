#!/usr/bin/env python3
"""Regenerates the slow-test list of the PR gate (nextest profile `gate`, .config/nextest.toml).

The gate (ci.yml) runs every test except these; the Monitor workflow (monitor.yml) runs them all.

  cargo nextest run --workspace --profile ci        # writes target/nextest/ci/junit.xml
  scripts/gate-slow-tests.py target/nextest/ci/junit.xml [--threshold 1.0]

Measure on a busy machine (the full suite in parallel), the way CI runs it: a test that takes >= the threshold
(seconds) there goes to the monitor. Rewrites the block between the BEGIN/END markers in .config/nextest.toml.
"""
import argparse
import collections
import pathlib
import re
import xml.etree.ElementTree as ET

ROOT = pathlib.Path(__file__).resolve().parent.parent
TOML = ROOT / ".config" / "nextest.toml"
BEGIN = "# BEGIN slow tests (scripts/gate-slow-tests.py)"
END = "# END slow tests"


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("junit")
    ap.add_argument("--threshold", type=float, default=1.0)
    a = ap.parse_args()
    slow = collections.defaultdict(set)
    for tc in ET.parse(a.junit).iter("testcase"):
        if float(tc.get("time", 0)) >= a.threshold:
            slow[tc.get("classname")].add(tc.get("name"))
    lines = []
    for binary in sorted(slow):
        names = " | ".join(f"test(={n})" for n in sorted(slow[binary]))
        lines.append(f"    | (binary_id({binary}) & ({names}))")
    n = sum(len(v) for v in slow.values())
    block = "\n".join([BEGIN, f"# {n} tests >= {a.threshold:g} s under load", "default-filter = '''not (", "    none()", *lines, ")'''", END])
    text = TOML.read_text()
    pat = re.compile(re.escape(BEGIN) + ".*?" + re.escape(END), re.S)
    if not pat.search(text):
        raise SystemExit(f"{TOML}: no {BEGIN!r} block")
    TOML.write_text(pat.sub(lambda _: block, text))
    print(f"{n} slow tests in {len(slow)} binaries -> {TOML.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
