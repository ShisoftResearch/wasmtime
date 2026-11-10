#!/usr/bin/env python3
"""Freeze and check finite component experiments, including fault controls."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import time


def sha(data):
    return hashlib.sha256(data).hexdigest()


def save(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--jar", type=Path, default=Path.home() / ".cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar")
    parser.add_argument("--timeout", type=int, default=60)
    parser.add_argument("--frozen", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.timeout < 1:
        parser.error("positive timeout required")
    root = Path(__file__).resolve().parent
    out = args.output_dir.resolve()
    if not args.frozen:
        if root == out or root in out.parents:
            parser.error("output must be outside model sources")
        cases = json.loads((root / "checks.json").read_text())
        captured = {"check.py": Path(__file__).read_bytes(), "checks.json": (root / "checks.json").read_bytes()}
        names = [c["name"] for c in cases]
        if len(set(names)) != len(names):
            parser.error("duplicate case names")
        for case in cases:
            if not re.fullmatch(r"[A-Za-z0-9]+", case["name"]) or not re.fullmatch(r"[A-Za-z0-9]+\.tla", case["module"]):
                parser.error("invalid case or module name")
            for name in (case["module"], case["name"] + ".cfg"):
                captured[name] = (root / name).read_bytes()
        out.mkdir(parents=True, exist_ok=False)
        inputs = out / "inputs"
        inputs.mkdir()
        for name, data in captured.items():
            (inputs / name).write_bytes(data)
            (inputs / name).chmod(0o444)
        jar_data = args.jar.read_bytes()
        (out / "tla2tools.jar").write_bytes(jar_data)
        (out / "tla2tools.jar").chmod(0o444)
        save(out / "freeze.json", {"inputs": {n: sha(b) for n, b in captured.items()}, "jar_sha256": sha(jar_data), "source": str(root)})
        (out / "freeze.json").chmod(0o444)
        inputs.chmod(0o555)
        return subprocess.run([sys.executable, str(inputs / "check.py"), "--frozen", "--output-dir", str(out), "--timeout", str(args.timeout)], check=False).returncode

    freeze = json.loads((out / "freeze.json").read_text())
    jar = out / "tla2tools.jar"
    if root != out / "inputs" or sha(jar.read_bytes()) != freeze["jar_sha256"]:
        parser.error("invalid frozen runner or jar")
    if not all(sha((root / n).read_bytes()) == h for n, h in freeze["inputs"].items()):
        parser.error("captured source changed")
    report = {"gate": "transaction-component-exploration", "freeze_sha256": sha((out / "freeze.json").read_bytes()), "inputs": freeze["inputs"], "jar_sha256": freeze["jar_sha256"], "checks": []}
    for case in json.loads((root / "checks.json").read_text()):
        directory = out / case["name"]
        directory.mkdir()
        command = ["java", "-Xmx512m", "-XX:+UseParallelGC", "-cp", str(jar), "tlc2.TLC", "-workers", "2", "-seed", "1", "-fp", "0", "-metadir", str(directory / "states"), "-config", str(root / (case["name"] + ".cfg")), str(root / case["module"])]
        log = directory / "tlc.log"
        start = time.monotonic()
        with log.open("w") as output:
            try:
                code = subprocess.run(command, cwd=root, stdout=output, stderr=subprocess.STDOUT, timeout=args.timeout, check=False).returncode
            except subprocess.TimeoutExpired:
                code = None
        data = log.read_bytes()
        text = data.decode(errors="replace")
        violations = re.findall(r"Error: Invariant (\w+) is violated", text)
        events = re.findall(r'event\s*=\s*"([^"]+)"', text)
        if case["expect"] == "pass":
            matched = code == 0 and "No error has been found" in text and "0 states left on queue." in text and not violations
        else:
            matched = code == 12 and violations == [case["invariant"]] and "Error: The behavior up to this point is:" in text and len(events) > 1
            ordered = iter(events)
            matched = matched and all(any(e == want for e in ordered) for want in case.get("events", []))
        counts = re.findall(r"([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue", text)
        report["checks"].append({**case, "returncode": code, "matched": matched, "violations": violations, "events": events, "counts": counts[-1] if counts else None, "seconds": time.monotonic() - start, "command": command, "log_sha256": sha(data)})
        save(out / "report.json", report)
        print(("PASS " if matched else "FAIL ") + case["name"], flush=True)
    report["frozen_inputs_unchanged"] = all(sha((root / n).read_bytes()) == h for n, h in freeze["inputs"].items())
    report["matched"] = report["frozen_inputs_unchanged"] and all(c["matched"] for c in report["checks"])
    save(out / "report.json", report)
    return 0 if report["matched"] else 1


if __name__ == "__main__":
    sys.exit(main())
