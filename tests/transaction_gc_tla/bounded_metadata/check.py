#!/usr/bin/env python3
"""Separate bounded-metadata gates; leaves the parent runner untouched."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile
import time


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jar", type=Path, default=Path.home() / ".local/lib/tla2tools.jar")
    parser.add_argument("--gate", choices=["A", "B"], default="A")
    parser.add_argument("--workers", type=int, default=2)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--output-dir", type=Path)
    parser.add_argument("--check", action="append", help="Select named checks (repeatable)")
    args = parser.parse_args()
    root = Path(__file__).resolve().parent
    cache = Path.home() / ".cache/wasmtime-gc-tlc"
    cache.mkdir(parents=True, exist_ok=True)
    output = (args.output_dir or Path(tempfile.mkdtemp(prefix="bounded-metadata-tlc-", dir=cache))).resolve()
    repository = root.parents[2]
    if output == repository or repository in output.parents:
        parser.error("TLC output must be outside the repository")
    if not args.jar.is_file() or args.workers < 1 or args.timeout < 1:
        parser.error("A readable jar and positive workers/timeout are required")
    checks = json.loads((root / f"checks-{args.gate.lower()}.json").read_text())
    names = {check["name"] for check in checks}
    if args.check and set(args.check) - names:
        parser.error("Unknown check name")
    output.mkdir(parents=True, exist_ok=True)
    version = subprocess.run(["java", "-version"], capture_output=True, text=True, check=True)
    report = {
        "gate": args.gate, "java_version": version.stderr.strip(), "jar_sha256": digest(args.jar),
        "manifest_sha256": digest(root / f"checks-{args.gate.lower()}.json"),
        "runner_sha256": digest(Path(__file__)), "checks": [],
    }
    for check in checks:
        if args.check and check["name"] not in args.check:
            continue
        model, config = root / check["module"], root / check["config"]
        case = output / check["name"]
        case.mkdir(exist_ok=True)
        command = [
            "java", "-Xmx512m", "-XX:+UseParallelGC", "-cp", str(args.jar.resolve()),
            "tlc2.TLC", "-workers", str(args.workers), "-seed", "1", "-fp", "0",
            "-metadir", str(case / "states"), "-config", str(config), str(model),
        ]
        log = case / "tlc.log"
        start = time.monotonic()
        code, timed_out = None, False
        with log.open("w") as stream:
            try:
                code = subprocess.run(command, cwd=root, stdout=stream,
                                      stderr=subprocess.STDOUT, timeout=args.timeout,
                                      check=False).returncode
            except subprocess.TimeoutExpired:
                timed_out = True
        text = log.read_text(errors="replace")
        violations = re.findall(r"Error: Invariant (\w+) is violated", text)
        if check["expect"] == "pass":
            matched = code == 0 and "No error has been found" in text
        else:
            matched = code == 12 and violations == [check["invariant"]]
        matched = matched and not timed_out
        counts = re.findall(r"[\d,]+ states generated, [\d,]+ distinct states found[^\n]*", text)
        report["checks"].append({
            **check, "matched": matched, "returncode": code, "timed_out": timed_out,
            "model_sha256": digest(model), "config_sha256": digest(config),
            "command": command, "cwd": str(root), "log": str(log),
            "log_sha256": digest(log), "elapsed_seconds": round(time.monotonic()-start, 3),
            "counts": counts[-1] if counts else None,
        })
        (output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
        print(f"{'PASS' if matched else 'FAIL'} {check['name']} ({check['expect']})", flush=True)
    print(f"Report: {output / 'report.json'}")
    return int(any(not check["matched"] for check in report["checks"]))


if __name__ == "__main__":
    raise SystemExit(main())
