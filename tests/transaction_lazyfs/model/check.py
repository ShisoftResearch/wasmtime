#!/usr/bin/env python3
"""Run TLC and required counterexamples; write all evidence outside the repo."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--jar", required=True, type=Path)
parser.add_argument("--evidence", required=True, type=Path)
args = parser.parse_args()
source = Path(__file__).resolve().parent
repo = source.parents[2]
root = args.evidence.resolve()
if root == repo or repo in root.parents:
    parser.error("evidence must be outside the repository")
root.mkdir(parents=True, exist_ok=True)
run = Path(tempfile.mkdtemp(prefix="lazyfs-cut-", dir=root))
jar = args.jar.resolve()
results = {"jar_sha256": hashlib.sha256(jar.read_bytes()).hexdigest(), "cases": {}}
for name, violation in [("Safe", None), ("StaleMount", "AuthoritativeRead"),
                        ("ClearLive", "FrozenBacking"), ("AppFirst", "FrozenBacking"),
                        ("ArmSafe", None), ("ArmEarly", "ArmedBeforeGo")]:
    work = run / name
    work.mkdir()
    module = "LazyFSArm.tla" if name.startswith("Arm") else "LazyFSCut.tla"
    for file in [source / module, source / (name + ".cfg")]:
        shutil.copy2(file, work)
    cmd = ["java", "-cp", str(jar), "tlc2.TLC", "-workers", "1",
           "-config", name + ".cfg", module]
    result = subprocess.run(cmd, cwd=work, capture_output=True, text=True, timeout=60)
    output = result.stdout + result.stderr
    (work / "tlc.log").write_text(output)
    ok = (result.returncode == 0 and "No error has been found" in output
          if violation is None else result.returncode != 0 and
          f"Invariant {violation} is violated" in output and
          "The behavior up to this point is" in output)
    results["cases"][name] = {"passed": ok, "returncode": result.returncode,
                              "expected_violation": violation, "command": cmd}
    print(name, "PASS" if ok else "FAIL", work / "tlc.log")
results["source_sha256"] = {
    p.name: hashlib.sha256(p.read_bytes()).hexdigest()
    for p in source.iterdir() if p.is_file()
}
(run / "results.json").write_text(json.dumps(results, indent=2) + "\n")
print(run)
raise SystemExit(0 if all(c["passed"] for c in results["cases"].values()) else 1)
