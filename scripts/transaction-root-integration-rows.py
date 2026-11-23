#!/usr/bin/env python3
"""Plan or run the root crate's transaction integration rows (every tests/transaction_*.rs) under one
concurrency-control policy per build; --run executes them and counts passed/failed/ignored/skips.

The root `default` selects `transaction-cc-lockbased`. Any other policy needs `--no-default-features`
plus the root default features without the policy, which this script derives from Cargo.toml. It also
checks that the root `[dev-dependencies.wasmtime]` list is still wasmtime's `default` without its
policy, so that no test build has two policies. Kotlin tests need Gradle on PATH; set
TRANSACTION_KOTLIN_REQUIRE_GRADLE=1 so that a missing Gradle fails them instead of skipping."""
import argparse
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
POLICIES = ("lockbased", "nowait-abort", "strict-2pl", "wound-wait", "wait-die", "optimistic-validation",
            "timestamp-ordering")
# The rows the Selene correctness runs use (lock-based), by name.
ROWS = {
    "zero": [],
    "undo": ["wasmtime/transaction-logging-undo"],
    "mvcc": ["transaction-mvcc"],
    "offset-mvcc": ["transaction-address-offset", "transaction-mvcc"],
    "offset-redo-mvcc": ["transaction-address-offset", "wasmtime/transaction-logging-redo", "transaction-mvcc"],
    "gcmoving-undo": ["transaction-gc-offset-moving", "wasmtime/transaction-logging-undo"],
}
DEFAULT_ROWS = ("zero", "undo", "offset-mvcc", "offset-redo-mvcc", "gcmoving-undo")


def is_policy(feature):
    return feature.split("/")[-1].startswith("transaction-cc-")


def root_default_without_policy():
    """The root default features without its policy; fails if the dev-dependency would force one."""
    root = tomllib.loads((ROOT / "Cargo.toml").read_text())
    wasmtime = tomllib.loads((ROOT / "crates/wasmtime/Cargo.toml").read_text())
    dev = root["dev-dependencies"]["wasmtime"].get("features", [])
    wanted = [f for f in wasmtime["features"]["default"] if not is_policy(f)]
    missing = [f for f in wanted if f not in dev]
    forced = [f for f in dev if f == "default" or is_policy(f)]
    if missing or forced:
        sys.exit(f"[dev-dependencies.wasmtime] must list wasmtime's default without its policy: "
                 f"missing {missing}, must not list {forced}")
    policies = [f for f in root["features"]["default"] if is_policy(f)]
    if policies != ["transaction-cc-lockbased"]:
        sys.exit(f"the root default must select exactly transaction-cc-lockbased, found {policies}")
    return [f for f in root["features"]["default"] if not is_policy(f)]


def command(policy, row, base):
    tests = sorted(p.stem for p in (ROOT / "tests").glob("transaction_*.rs"))
    cmd = ["cargo", "test", "--no-fail-fast"]
    features = ROWS[row]
    if policy != "lockbased":
        cmd.append("--no-default-features")
        features = [*base, "transaction-cc-" + policy, *features]
    if features:
        cmd += ["--features", ",".join(features)]
    for test in tests:
        cmd += ["--test", test]
    return cmd


def count(log):
    totals = {"passed": 0, "failed": 0, "ignored": 0, "binaries": 0}
    for m in re.finditer(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored", log, re.M):
        for key, value in zip(("passed", "failed", "ignored"), m.groups()):
            totals[key] += int(value)
        totals["binaries"] += 1
    totals["skips"] = sum("skipping" in line for line in log.splitlines())
    totals["failures"] = sorted(set(re.findall(r"^test (\S+) \.\.\. FAILED", log, re.M)))
    return totals


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cc", nargs="+", choices=POLICIES, default=["lockbased"])
    parser.add_argument("--rows", nargs="+", choices=ROWS, default=list(DEFAULT_ROWS))
    parser.add_argument("--run", action="store_true", help="otherwise print commands only")
    parser.add_argument("--output-dir", type=Path, help="fresh directory for logs and report.json (--run)")
    args = parser.parse_args()
    base = root_default_without_policy()
    out = args.output_dir.expanduser().resolve() if args.output_dir else None
    if args.run:
        if out is None or out.exists() or out.is_relative_to(ROOT):
            parser.error("--run requires a fresh --output-dir outside the repository")
        out.mkdir(parents=True)
    report = []
    for policy in args.cc:
        for row in args.rows:
            name = f"{policy}.{row}"
            cmd = command(policy, row, base)
            print(name + ": " + shlex.join(cmd), flush=True)
            if not args.run:
                continue
            env = dict(os.environ, TMPDIR=str(out / ("tmp-" + name)))
            Path(env["TMPDIR"]).mkdir()
            with (out / (name + ".log")).open("w") as log:
                rc = subprocess.run(cmd, cwd=ROOT, env=env, stdout=log, stderr=subprocess.STDOUT).returncode
            subprocess.run(["rm", "-rf", env["TMPDIR"]])
            entry = {"row": name, "command": cmd, "returncode": rc, **count((out / (name + ".log")).read_text())}
            report.append(entry)
            print(f"  rc={rc} passed={entry['passed']} failed={entry['failed']} ignored={entry['ignored']} "
                  f"binaries={entry['binaries']} skips={entry['skips']} {' '.join(entry['failures'])}", flush=True)
            (out / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    return 1 if any(e["returncode"] or e["failed"] or e["skips"] for e in report) else 0


if __name__ == "__main__":
    raise SystemExit(main())
