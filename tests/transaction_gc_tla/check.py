#!/usr/bin/env python3
"""Run the finite persistent-GC TLC models and their negative controls."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--jar", type=Path,
        default=Path(os.environ.get("TLA2TOOLS", Path.home() / ".local/lib/tla2tools.jar")),
    )
    parser.add_argument("--java", default="java")
    parser.add_argument("--workers", type=int, default=2)
    parser.add_argument("--timeout", type=int, help="Seconds per configuration; default 300, or 1800 for incremental_directory")
    parser.add_argument("--keep-states", action="store_true", help="Keep generated TLC state caches as well as logs and reports")
    suites = ["progress", "checkpoint", "relocation", "directory_checkpoint", "incremental_directory"]
    parser.add_argument("--suite", action="append", choices=suites)
    parser.add_argument("--output-dir", type=Path)
    args = parser.parse_args()
    if not args.jar.is_file():
        parser.error("TLC jar not found; set TLA2TOOLS or pass --jar")
    if args.workers < 1 or (args.timeout is not None and args.timeout < 1):
        parser.error("workers and timeout must be positive")
    root = Path(__file__).resolve().parent
    output = (args.output_dir or Path(tempfile.mkdtemp(prefix="transaction-gc-tlc-"))).resolve()
    repository = root.parent.parent
    if output == repository or repository in output.parents:
        parser.error("TLC output must be outside the repository")
    output.mkdir(parents=True, exist_ok=True)
    report = {"jar_sha256": digest(args.jar), "checks": []}
    failures = 0
    for suite in args.suite or suites:
        folder = root / suite
        timeout = args.timeout or (1800 if suite == "incremental_directory" else 300)
        definitions = json.loads((folder / "checks.json").read_text())
        if not definitions:
            raise ValueError(f"No checks defined for {suite}")
        for definition in definitions:
            name = definition["name"]
            if not re.fullmatch(r"[A-Za-z0-9_-]+", name):
                raise ValueError(f"Invalid check name: {name}")
            model = (folder / definition["module"]).resolve()
            config = (folder / definition["config"]).resolve()
            if model.parent != folder or config.parent != folder:
                raise ValueError("Models and configurations must be within their suite")
            case_dir = output / f"{suite}-{name}"
            case_dir.mkdir(parents=True, exist_ok=True)
            command = [
                args.java, "-Xmx2g" if suite == "incremental_directory" else "-Xmx1g",
                "-XX:+UseParallelGC", "-cp", str(args.jar.resolve()),
                "tlc2.TLC", "-workers", str(args.workers), "-metadir", str(case_dir / "states"),
                "-config", str(config), str(model),
            ]
            started = time.monotonic()
            log = case_dir / "tlc.log"
            timed_out = False
            with log.open("w") as stream:
                try:
                    result = subprocess.run(
                        command, cwd=folder, stdout=stream, stderr=subprocess.STDOUT,
                        timeout=timeout, check=False,
                    )
                    returncode = result.returncode
                except subprocess.TimeoutExpired:
                    timed_out = True
                    returncode = None
            text = log.read_text(errors="replace")
            expect = definition["expect"]
            if expect == "pass":
                matched = returncode == 0 and "No error has been found" in text
            elif expect == "invariant":
                invariant = definition["invariant"]
                violations = re.findall(r"Error: Invariant (\w+) is violated", text)
                matched = returncode == 12 and violations == [invariant]
            elif expect == "temporal":
                matched = returncode == 13 and "Temporal properties were violated" in text
            else:
                raise ValueError(f"Unknown expectation: {expect}")
            matched = matched and not timed_out
            counts = re.findall(r"[\d,]+ states generated, [\d,]+ distinct states found[^\n]*", text)
            record = {
                "suite": suite, "name": name, "expected": expect, "matched": matched,
                "returncode": returncode, "timed_out": timed_out,
                "elapsed_seconds": round(time.monotonic() - started, 3),
                "timeout_seconds": timeout, "state_cache_retained": args.keep_states,
                "model_sha256": digest(model), "config_sha256": digest(config),
                "command": command, "counts": counts[-1] if counts else None,
                "log": str(log),
            }
            report["checks"].append(record)
            failures += int(not matched)
            print(f"{'PASS' if matched else 'FAIL'} {suite}/{name} (expected {expect})", flush=True)
            (output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
            state_cache = case_dir / "states"
            if not args.keep_states and state_cache.is_dir() and not state_cache.is_symlink():
                shutil.rmtree(state_cache)
    print(f"Report: {output / 'report.json'}")
    return int(failures != 0)


if __name__ == "__main__":
    sys.exit(main())
