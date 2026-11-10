#!/usr/bin/env python3
"""Freeze the overlap-E model and require exact TLC outcomes; logs outside checkout."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import time


def digest(data):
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
    if args.timeout <= 0:
        parser.error("timeout must be positive")
    root = Path(__file__).resolve().parent
    out = args.output_dir.resolve()
    if not args.frozen:
        checkout = root.parents[4]
        if out == checkout or checkout in out.parents:
            parser.error("output directory must be outside the checkout")
        captured = {p.name: p.read_bytes() for p in root.iterdir()
                    if p.suffix in {".tla", ".cfg"} or p.name in {"check.py", "checks.json"}}
        cases = json.loads(captured["checks.json"])
        required = {"ETracingMove.tla", "check.py", "checks.json"}
        required.update(case["name"] + ".cfg" for case in cases)
        if not required.issubset(captured):
            parser.error("model/configuration inputs incomplete; wait for parent syntax readiness")
        out.mkdir(parents=True, exist_ok=False)
        inputs = out / "inputs"
        inputs.mkdir()
        for name, data in captured.items():
            (inputs / name).write_bytes(data)
            (inputs / name).chmod(0o444)
        jar = args.jar.read_bytes()
        (out / "tla2tools.jar").write_bytes(jar)
        (out / "tla2tools.jar").chmod(0o444)
        save(out / "freeze.json", {"source": str(root), "inputs": {n: digest(b) for n, b in captured.items()},
                                  "jar_source": str(args.jar.resolve()), "jar_sha256": digest(jar)})
        (out / "freeze.json").chmod(0o444)
        inputs.chmod(0o555)
        return subprocess.run([sys.executable, str(inputs / "check.py"), "--frozen", "--output-dir", str(out),
                               "--timeout", str(args.timeout)], check=False).returncode

    freeze = json.loads((out / "freeze.json").read_text())
    jar = out / "tla2tools.jar"

    def unchanged():
        return (root == out / "inputs" and digest(jar.read_bytes()) == freeze["jar_sha256"]
                and all(digest((root / n).read_bytes()) == h for n, h in freeze["inputs"].items()))

    if not unchanged():
        parser.error("frozen inputs or TLC jar changed")
    report = {"scope": "finite moving-while-E-traced model with logical retained-E rebinding, at most two moves and configured bounded crashes; no Rust/runtime/media/unbounded-concurrency proof or implementation authorization", "freeze": freeze,
              "java_version": subprocess.run(["java", "-version"], capture_output=True, text=True, check=True).stderr,
              "checks": []}
    cases = json.loads((root / "checks.json").read_text())
    if len({c["name"] for c in cases}) != len(cases):
        parser.error("duplicate case names")
    for case in cases:
        if not re.fullmatch(r"[A-Za-z0-9]+", case["name"]):
            parser.error("invalid case name")
        directory = out / case["name"]
        directory.mkdir()
        command = ["java", "-Xmx512m", "-XX:+UseParallelGC", "-cp", str(jar), "tlc2.TLC", "-workers", "1",
                   "-seed", "1", "-fp", "0", "-metadir", str(directory / "states"), "-config",
                   str(root / (case["name"] + ".cfg")), str(root / "ETracingMove.tla")]
        log = directory / "tlc.log"
        start = time.monotonic()
        with log.open("w") as output:
            try:
                code = subprocess.run(command, cwd=root, stdout=output, stderr=subprocess.STDOUT,
                                      timeout=args.timeout, check=False).returncode
            except subprocess.TimeoutExpired:
                code = None
        data = log.read_bytes()
        text = data.decode(errors="replace")
        violations = re.findall(r"Error: Invariant (\w+) is violated", text)
        events = re.findall(r'event\s*=\s*"([^"]+)"', text)
        counts = re.findall(r"([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue", text)
        if case["expect"] == "pass":
            matched = (code == 0 and "No error has been found" in text and not violations
                       and bool(counts) and int(counts[-1][2].replace(",", "")) == 0)
        else:
            ordered = iter(events)
            matched = (code == 12 and violations == [case["invariant"]]
                       and "Error: The behavior up to this point is:" in text
                       and all(any(e == want for e in ordered) for want in case["events"]))
        report["checks"].append({**case, "matched": matched, "returncode": code, "violations": violations,
                                 "counts": [int(n.replace(",", "")) for n in counts[-1]] if counts else None,
                                 "events": events, "seconds": time.monotonic() - start,
                                 "command": command, "cwd": str(root), "log": str(log), "log_sha256": digest(data)})
        save(out / "report.json", report)
        print(("PASS " if matched else "FAIL ") + case["name"], flush=True)
    report["frozen_inputs_unchanged"] = unchanged()
    report["matched"] = report["frozen_inputs_unchanged"] and all(c["matched"] for c in report["checks"])
    save(out / "report.json", report)
    return 0 if report["matched"] else 1


if __name__ == "__main__":
    sys.exit(main())
