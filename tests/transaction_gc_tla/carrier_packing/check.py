#!/usr/bin/env python3
"""Run small frozen carrier-packing models; require exact invariant failures."""
import argparse
import hashlib
import json
from pathlib import Path
import platform
import re
import subprocess
import time

JAR_SHA256 = "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"
INVARIANTS = """TypeOK GroupBounds AcknowledgedWhole DurableLPWhole
RecoveryWholeGroups RecoveryExactFrames AcknowledgedAuthorityComplete NewAuthorityComplete
NoLostFact SealAfterGroups AuthorityScope AuthorityOrdinals AuthorityDigest
AuthorityCounts AuthorityKeys AuthorityFraming ExactNoCrashCost""".split()
FAULTS = ["none", "missing", "scope", "batch", "ordinal", "digest", "counts",
          "keys", "sequence", "trailing", "empty"]


def cases():
    rows = []
    for n, pack, big in [(4, 1, False), (4, 2, False), (6, 1, False),
                         (6, 2, False), (6, 3, False), (5, 3, True),
                         (6, 6, False), (5, 5, True)]:
        name = f"n{n}-g{pack}" + ("-oversize" if big else "")
        base = dict(n=n, pack=pack, big=big, mode="safe", faults=["none"])
        rows.append(dict(base, name=name, crashes=2, expected=None))
        rows.append(dict(base, name=name+"-cost", crashes=0,
                         expected="NoCompletedRun"))
    rows.append(dict(name="reject-malformed", n=4, pack=2, big=False,
                     mode="safe", faults=FAULTS, crashes=1, expected=None))
    rows.append(dict(name="recover-new-witness", n=4, pack=2, big=False,
                     mode="safe", faults=["none"], crashes=1,
                     expected="NoRecoveredNew"))
    negatives = [
        ("early-ack", "early_ack", "none", "AcknowledgedWhole"),
        ("skip-group-unchecked-seal", "skip_group", "none", "NoLostFact"),
        ("missing-closure", "skip_closure", "missing", "NoLostFact"),
        ("partial-group", "partial_group", "none", "RecoveryWholeGroups"),
        ("first-frame-only", "first_frame_only", "none", "RecoveryExactFrames"),
        ("early-reclaim", "early_reclaim", "none", "NoLostFact"),
        ("unchecked-scope", "skip_scope", "scope", "AuthorityScope"),
        ("unchecked-batch", "skip_scope", "batch", "AuthorityScope"),
        ("unchecked-ordinal", "skip_ordinal", "ordinal", "AuthorityOrdinals"),
        ("unchecked-sequence", "skip_ordinal", "sequence", "AuthorityOrdinals"),
        ("unchecked-digest", "skip_digest", "digest", "AuthorityDigest"),
        ("unchecked-counts", "skip_counts", "counts", "AuthorityCounts"),
        ("unchecked-keys", "skip_keys", "keys", "AuthorityKeys"),
        ("unchecked-frame-tail", "skip_framing", "trailing", "AuthorityFraming"),
    ]
    for name, mode, fault, expected in negatives:
        rows.append(dict(name=name, n=4, pack=2, big=False, mode=mode,
                         faults=[fault], crashes=1, expected=expected))
    return rows


def groups(n, pack, big):
    sizes = [70000 if big and i == 2 else 16384 for i in range(1, n+1)]
    result = []
    for size in sizes:
        if result and len(result[-1]) < pack and sum(result[-1])+size <= 65536:
            result[-1].append(size)
        else:
            result.append([size])
    return result


def sha(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jar", type=Path, default=Path.home()/
                        ".cache/wasmtime-gc-tlc/retained-cut-stream-final-2026-11-04/tla2tools.jar")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    src = Path(__file__).resolve().parent
    out = args.output.resolve()
    repo = src.parents[2]
    if out.is_relative_to(repo):
        parser.error("logs and TLC state must be outside the worktree")
    if sha(args.jar.read_bytes()) != JAR_SHA256:
        parser.error("TLC jar hash differs from the pinned jar")
    out.mkdir(parents=True, exist_ok=False)
    snapshots = {p.name: p.read_bytes() for p in sorted(src.iterdir()) if p.is_file()}
    for name, data in snapshots.items():
        (out/name).write_bytes(data)
    inputs = {name: sha(data) for name, data in snapshots.items()}
    manifest = cases()
    (out/"cases.json").write_text(json.dumps(manifest, indent=2)+"\n")
    rows = []
    for case in manifest:
        expected = case["expected"]
        invariants = INVARIANTS if expected is None else ["TypeOK", expected]
        faults = "{" + ", ".join(json.dumps(f) for f in case["faults"]) + "}"
        cfg = ("SPECIFICATION Spec\nCONSTANTS\n"
               f'N = {case["n"]} Pack = {case["pack"]} MaxCrashes = {case["crashes"]}\n'
               f'Mode = "{case["mode"]}" Faults = {faults} Big = {str(case["big"]).upper()}\n'
               "CHECK_DEADLOCK FALSE\nINVARIANTS " + " ".join(invariants) + "\n")
        config = out/(case["name"]+".cfg")
        config.write_text(cfg)
        cmd = ["java", "-Xmx512m", "-XX:+UseParallelGC", "-cp", str(args.jar.resolve()),
               "tlc2.TLC", "-workers", "1", "-fp", "0", "-seed", "1", "-metadir",
               str(out/(case["name"]+"-states")), "-config", config.name, "CarrierPacking.tla"]
        start = time.monotonic()
        try:
            proc = subprocess.run(cmd, cwd=out, capture_output=True, text=True, timeout=90)
            output = proc.stdout+proc.stderr
            violations = re.findall(r"Invariant (\w+) is violated", output)
            stats = re.search(r"([\d,]+) states generated, ([\d,]+) distinct states found, "
                              r"([\d,]+) states left on queue", output)
            state_counts = [int(v.replace(",", "")) for v in stats.groups()] if stats else None
            matched = (proc.returncode == 0 and state_counts is not None
                       and state_counts[2] == 0
                       and "Model checking completed. No error has been found." in output
                       if expected is None else proc.returncode == 12 and violations == [expected])
            row = dict(case, command=cmd, returncode=proc.returncode,
                       matched=matched, states=state_counts)
            if expected == "NoCompletedRun":
                actual = {k: int(re.findall(r"/\\ " + k + r" = (\d+)", output)[-1])
                          for k in ["appends", "fences", "crashes"]}
                plan = groups(case["n"], case["pack"], case["big"])
                desired = {"appends": len(plan)+1, "fences": 3*(len(plan)+1), "crashes": 0}
                row.update(actual_cost=actual, expected_cost=desired, frame_bytes=plan)
                row["matched"] &= actual == desired
        except subprocess.TimeoutExpired as error:
            output = f"TIMEOUT: {error}\n"
            row = dict(case, command=cmd, matched=False, timeout=True)
        log = out/(case["name"]+".log")
        log.write_text(output)
        row.update(log_sha256=sha(log.read_bytes()), config_sha256=sha(config.read_bytes()),
                   elapsed_seconds=round(time.monotonic()-start, 3))
        rows.append(row)
        print(case["name"], "matched" if row["matched"] else "FAILED",
              row.get("states"), row.get("actual_cost", ""), flush=True)
    report = dict(inputs_sha256=inputs, cases_sha256=sha((out/"cases.json").read_bytes()),
                  jar_sha256=JAR_SHA256, platform=platform.platform(),
                  checks=rows, all_matched=all(r["matched"] for r in rows))
    (out/"report.json").write_text(json.dumps(report, indent=2)+"\n")
    raise SystemExit(0 if report["all_matched"] else 1)


if __name__ == "__main__":
    main()
