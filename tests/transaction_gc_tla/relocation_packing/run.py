#!/usr/bin/env python3
"""Run bounded TLC checks; all TLC state/temp files go to a new external cache."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import time

ROOT = Path(__file__).resolve().parent
JAR_SHA = "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"
INVS = """TypeOK WholeGroups NoFenceWeakening FinishedBeforePublication
 SourceRecoverable NoUncertifiedAlias FullGroupRecovery DrainBeforeRetire
 ReplayBeforeResume OpenOnlyInstalled PendingUniform PendingFinished NoDuplicateFacts
 RecoveryFactsDurable VisibleContainsDurable NoLostFact ProcessFailureBudget"""
# name, group size, crashes, scope split, boundary choices, fault, expected violation
CASES = [
    ("bad-accept-dirty-without-stabilization", 2, 1, 2, False, "acceptDirtyWithoutStabilization", "NoLostFact"),
    ("reach-dirty-visible", 2, 0, 2, False, "none", "NeverDirtyVisible"),
    ("reach-dirty-stabilized-recovered", 2, 1, 2, False, "none", "NeverDirtyStabilizedRecovered"),
    ("codec", 2, 0, 2, False, "none", None),
    ("quick", 2, 0, 2, False, "none", None),
    ("focused-append-crash1-boundaries", 2, 1, 3, True, "none", None),
    ("focused-lost-ack-crash1-boundaries", 2, 1, 3, True, "none", None),
    ("focused-partial-install-crash1-boundaries", 2, 1, 3, True, "none", None),
    ("single", 1, 0, 2, False, "none", None),
    ("crash1", 2, 1, 2, False, "none", None),
    ("scopehold", 2, 1, 1, False, "none", None),
    ("boundaries", 2, 0, 2, True, "none", None),
    ("bad-premature-alias", 2, 0, 2, False, "prematureAlias", "NoUncertifiedAlias"),
    ("bad-premature-free", 2, 0, 2, False, "prematureFree", "SourceRecoverable"),
    ("bad-retire-with-pending", 2, 0, 2, False, "retireWithPending", "DrainBeforeRetire"),
    ("bad-publish-before-data", 2, 0, 2, False, "publishBeforeData", "NoFenceWeakening"),
    ("bad-recover-prefix", 2, 1, 2, False, "recoverPrefix", "FullGroupRecovery"),
    ("bad-continue-after-ack-loss", 2, 0, 2, False, "continueAfterAckLoss", "ReplayBeforeResume"),
    ("cost-single", 1, 0, 2, False, "none", "NeverExactCost"),
    ("cost-pair", 2, 0, 2, False, "none", "NeverExactCost"),
    ("reach-scope-held", 2, 0, 1, False, "none", "NeverScopeHeld"),
    ("reach-lost-ack-recovered", 2, 0, 2, False, "none", "NeverLostAckRecovered"),
    ("reach-partial-install-recovered", 2, 0, 2, False, "none", "NeverPartialRecovered"),
    ("reach-append-error-recovered", 2, 0, 2, False, "none", "NeverAppendErrorRecovered"),
    ("reach-lost-ack-crash-recovered", 2, 1, 3, False, "none", "NeverLostAckCrashRecovered"),
    ("reach-partial-install-crash-recovered", 2, 1, 3, False, "none", "NeverPartialCrashRecovered"),
    ("reach-append-error-crash-recovered", 2, 1, 3, False, "none", "NeverAppendErrorCrashRecovered"),
    ("reach-orphan-recovered", 2, 1, 2, False, "none", "NeverOrphanRecovered"),
    ("reach-all-boundaries", 2, 0, 2, True, "none", "NeverAllBoundaries"),
    ("reach-two-crashes-recovered", 2, 2, 2, False, "none", "NeverCrashRecovered"),
    ("crash2", 2, 2, 2, False, "none", None),
    ("single-crash1", 1, 1, 2, False, "none", None),
]


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def config(case):
    name, size, crashes, split, boundaries, fault, violation = case
    invs = violation or INVS
    spec = "Spec"
    kind = {"focused-append-crash1-boundaries": "append",
            "focused-lost-ack-crash1-boundaries": "lostAck",
            "focused-partial-install-crash1-boundaries": "partial"}.get(name, "any")
    track_costs = name in {"cost-single", "cost-pair"}
    if name == "codec":
        invs = "TypeOK CodecRejectsMalformed CodecAcceptsBeyondTarget"
        spec = "CodecSpec"
    return f'''CONSTANTS
 GroupSize = {size}
 MaxCrashes = {crashes}
 MaxProcessFailures = 1
 ErrorKind = "{kind}"
 TrackCosts = {str(track_costs).upper()}
 ScopeSplit = {split}
 Boundaries = {str(boundaries).upper()}
 Fault = "{fault}"
SPECIFICATION {spec}
INVARIANTS {invs}
CHECK_DEADLOCK FALSE
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, default=Path.home() / ".cache/wasmtime-gc-tlc/relocation-packing-2026-11-09")
    parser.add_argument("--cases", nargs="*", help="Default: all checks, sequentially")
    parser.add_argument("--evidence", type=Path, default=ROOT / "evidence/recheck",
                        help="Output under this model directory; frozen evidence/final is not the default")
    parser.add_argument("--timeout", type=int, default=300)
    args = parser.parse_args()
    cache = args.cache.resolve()
    if ROOT == cache or ROOT in cache.parents:
        parser.error("TLC cache must be outside the model source directory")
    jar = cache / "tla2tools.jar"
    if not jar.exists() or sha(jar) != JAR_SHA:
        parser.error(f"put the hash-verified TLC jar at {jar}")
    selected = [c for c in CASES if args.cases is None or c[0] in args.cases]
    if args.cases and set(args.cases) != {c[0] for c in selected}:
        parser.error("unknown case name")
    evidence = args.evidence.resolve()
    if ROOT not in evidence.parents:
        parser.error("evidence output must stay under this model directory")
    inputs = evidence / "inputs"
    inputs.mkdir(parents=True, exist_ok=True)
    shutil.copy2(ROOT / "RelocationPacking.tla", inputs / "RelocationPacking.tla")
    tmp = cache / "tmp"
    tmp.mkdir(parents=True, exist_ok=True)
    results = []
    summary_path = evidence / "results.json"
    if summary_path.exists():
        results = json.loads(summary_path.read_text())["results"]
    failed = False
    for case in selected:
        name = case[0]
        cfg = inputs / (name + ".cfg")
        cfg.write_text(config(case))
        # Keep convenient runnable configs beside the source, too.
        (ROOT / cfg.name).write_text(config(case))
        log_path = evidence / (name + ".log")
        command = ["java", "-XX:+UseParallelGC", "-Xmx768m",
                   f"-Djava.io.tmpdir={tmp}", "-cp", str(jar), "tlc2.TLC",
                   "-workers", "1", "-seed", "20261109", "-fp", "0", "-cleanup",
                   "-metadir", str(cache / (name + "-state")),
                   "-config", cfg.name, "RelocationPacking.tla"]
        start = time.monotonic()
        print(f"START {name}", flush=True)
        with log_path.open("w") as log:
            try:
                proc = subprocess.run(command, cwd=inputs, stdout=log,
                                      stderr=subprocess.STDOUT, timeout=args.timeout)
                code = proc.returncode
            except subprocess.TimeoutExpired:
                code = "timeout"
        output = log_path.read_text()
        expected = case[-1]
        if expected:
            ok = code == 12 and f"Invariant {expected} is violated" in output
            verdict = "expected counterexample" if ok else "FAILED"
        else:
            ok = code == 0 and "Model checking completed. No error has been found." in output
            verdict = "safe" if ok else "FAILED"
        states = re.findall(r"([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue", output)
        depth = re.findall(r"depth of the complete state graph search is (\d+)", output)
        result = {"case": name, "verdict": verdict, "exit_code": code,
                  "expected_invariant": expected, "seconds": round(time.monotonic() - start, 3),
                  "states": states[-1] if states else None,
                  "depth": int(depth[-1]) if depth else None,
                  "command": command, "cwd": str(inputs),
                  "model_sha256": sha(inputs / "RelocationPacking.tla"),
                  "config_sha256": sha(cfg), "log_sha256": sha(log_path)}
        results = [r for r in results if r["case"] != name] + [result]
        summary_path.write_text(json.dumps({"jar_sha256": JAR_SHA, "results": results}, indent=2) + "\n")
        print(f"{name}: {verdict}; states={result['states']}; seconds={result['seconds']}", flush=True)
        failed |= not ok
        if not ok:
            print(output[-3500:], flush=True)
            break
    raise SystemExit(1 if failed else 0)


if __name__ == "__main__":
    main()
