#!/usr/bin/env python3
"""Verify a captured scheduling run and package its small evidence bundle."""
import argparse
from collections import Counter
import gzip
import hashlib
import json
from pathlib import Path


def sha(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run-dir", required=True, type=Path)
    parser.add_argument("--output-dir", required=True, type=Path)
    args = parser.parse_args()
    run = args.run_dir.resolve()
    report_bytes = (run / "report.json").read_bytes()
    freeze_bytes = (run / "freeze.json").read_bytes()
    report, freeze = json.loads(report_bytes), json.loads(freeze_bytes)
    assert report["gate"] == "automatic-scheduling"
    assert report["matched"] and report["frozen_inputs_unchanged"]
    assert report["freeze_sha256"] == sha(freeze_bytes)
    assert report["inputs"] == freeze["inputs"]
    assert report["jar_sha256"] == sha((run / "tla2tools.jar").read_bytes())
    for name, expected in freeze["inputs"].items():
        assert sha((run / "inputs" / name).read_bytes()) == expected, name
    cases = json.loads((run / "inputs/checks.json").read_bytes())
    assert len(report["checks"]) == len(cases)
    logs = {}
    for definition, result in zip(cases, report["checks"], strict=True):
        assert all(result[k] == v for k, v in definition.items())
        assert result["matched"], result["name"]
        data = (run / result["name"] / "tlc.log").read_bytes()
        assert sha(data) == result["log_sha256"], result["name"]
        logs[result["name"]] = data
    output = args.output_dir.resolve()
    output.mkdir(parents=True, exist_ok=False)
    (output / "report.json").write_bytes(report_bytes)
    (output / "freeze.json").write_bytes(freeze_bytes)
    inputs = output / "inputs"
    inputs.mkdir()
    for name in freeze["inputs"]:
        (inputs / name).write_bytes((run / "inputs" / name).read_bytes())
    archives = {}
    for name, data in logs.items():
        archive = gzip.compress(data, mtime=0)
        (output / (name + ".log.gz")).write_bytes(archive)
        archives[name] = {"raw_sha256": sha(data), "gzip_sha256": sha(archive)}
    index = {"run": str(run), "report_sha256": sha(report_bytes),
             "freeze_sha256": sha(freeze_bytes), "logs": archives}
    (output / "index.json").write_text(json.dumps(index, indent=2) + "\n")
    outcomes = Counter(c["expect"] for c in report["checks"])
    lines = ["# Automatic scheduling: checked results", "",
             f"All {len(cases)} expected outcomes matched: " + ", ".join(
                 f"{n} {kind}" for kind, n in sorted(outcomes.items())) + ".",
             "", f"Run: `{run}`", "",
             f"Frozen inputs: {len(freeze['inputs'])}; TLC jar SHA-256: `{report['jar_sha256']}`.",
             "", "These are bounded component checks, not a Rust refinement or performance proof.",
             "", "| Positive check | Distinct states |", "| --- | ---: |"]
    for result in report["checks"]:
        if result["expect"] == "pass":
            lines.append(f"| {result['name']} | {result['counts'][1]} |")
    lines += ["", "Exact terminal-witness costs (toy blocks and transitions):", "",
              "| Policy / offered work | Committed | Refused | Samples | Starts | Checkpoint writes | Requested blocks | Completed cycles | Peak blocks |",
              "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    for result in report["checks"]:
        if "cost" in result:
            cost = result["observed_cost"]
            assert cost == result["cost"]
            values = [cost[k] for k in ("committed", "refused", "samples", "starts", "writes", "allocated", "cycles", "peak")]
            lines.append("| " + result["name"] + " | " + " | ".join(map(str, values)) + " |")
    lines += ["", "Periodic/advisory unit-demand witnesses exhaust checkpoint headroom. Gating",
              "finishes the finite cycle but refuses offers and, at the configured watermark,",
              "can still finish below the desired free-space level. Optional scans add cost",
              "on the zero-allocation read trace without removing the periodic cycle.", "",
              "Large calls, sampling gaps, fragmented free space, retained previous checkpoints,",
              "and pinned sources are explicit counterexamples to universal headroom/progress.",
              "Ongoing arrivals finish with mandatory rooted post-call work; skipping it starves.",
              "Completion requires returning guests, further host opportunities, eventual pin",
              "release and sufficient actual allocatable space. Exhaustion instead yields",
              "observable refusal while preserving committed application results and sources.", "",
              "Pressure hold prevents repeat cycles on unchanged geometry. Attempt-based probes",
              "observe abstract external changes; explicit request/reconfiguration clears hold",
              "for retry. Crash loses hold and forces a fresh probe. Watermark recovery permits",
              "admission; changed geometry alone permits retry and supplies no space guarantee.", "",
              "Raw compressed logs, exact configs/input hashes, commands and outcomes are in",
              "the adjacent evidence bundle. README.md describes abstraction limits.", ""]
    (output / "RESULTS.md").write_text("\n".join(lines))
    print("\n".join(lines))


if __name__ == "__main__":
    main()
