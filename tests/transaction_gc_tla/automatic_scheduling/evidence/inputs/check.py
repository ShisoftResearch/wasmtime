#!/usr/bin/env python3
"""Freeze and check automatic-scheduling TLA+ models and exact controls."""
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
    parser.add_argument("--jar", type=Path, default=Path.home() / ".cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar")
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--timeout", type=int, default=60)
    parser.add_argument("--workers", type=int, default=2)
    parser.add_argument("--frozen", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent
    out = args.output_dir.resolve()
    if args.timeout < 1 or args.workers < 1:
        parser.error("positive workers/timeout required")
    if not args.frozen:
        repository = root.parents[2]
        if out == repository or repository in out.parents:
            parser.error("output must be outside the checkout")
        out.mkdir(parents=True, exist_ok=False)
        model = "BoundaryScheduler.tla"
        captured = {n: (root / n).read_bytes() for n in
                    ("check.py", "checks.json", "summarize.py", "README.md", model)}
        cases = json.loads(captured["checks.json"])
        names = [c["name"] for c in cases]
        if len(set(names)) != len(names) or not all(re.fullmatch(r"[A-Za-z0-9]+", n) for n in names):
            parser.error("invalid or duplicate check names")
        for c in cases:
            module = c.get("module", model)
            if not re.fullmatch(r"[A-Za-z0-9]+\.tla", module):
                parser.error("invalid module")
            if module not in captured:
                captured[module] = (root / module).read_bytes()
            captured[c["name"] + ".cfg"] = (root / (c["name"] + ".cfg")).read_bytes()
            found = re.findall(r'^CONSTANT Fault = "([^"]+)"$', captured[c["name"] + ".cfg"].decode(), re.M)
            if found != [c["fault"]]:
                parser.error("manifest/config fault mismatch")
            config = captured[c["name"] + ".cfg"].decode()
            if c["expect"] == "invariant" and c["invariant"] not in re.findall(r"^INVARIANT (\w+)$", config, re.M):
                parser.error("expected invariant is not configured")
            if c["expect"] == "temporal" and len(re.findall(r"^PROPERTY (\w+)$", config, re.M)) != 1:
                parser.error("temporal control must name exactly one property")
        inputs = out / "inputs"
        inputs.mkdir()
        for name, data in captured.items():
            (inputs / name).write_bytes(data)
            (inputs / name).chmod(0o444)
        jar = out / "tla2tools.jar"
        jar.write_bytes(args.jar.read_bytes())
        jar.chmod(0o444)
        command = [sys.executable, str(inputs / "check.py"), "--frozen", "--output-dir", str(out),
                   "--workers", str(args.workers), "--timeout", str(args.timeout)]
        save(out / "freeze.json", {"inputs": {n: digest(b) for n, b in captured.items()},
             "jar_sha256": digest(jar.read_bytes()), "command": command,
             "source": str(root)})
        (out / "freeze.json").chmod(0o444)
        inputs.chmod(0o555)
        return subprocess.run(command, check=False).returncode

    freeze_bytes = (out / "freeze.json").read_bytes()
    freeze = json.loads(freeze_bytes)
    if root != out / "inputs":
        parser.error("frozen mode requires captured runner")
    jar = out / "tla2tools.jar"
    if not all(digest((root / n).read_bytes()) == h for n, h in freeze["inputs"].items()):
        parser.error("frozen inputs changed")
    if digest(jar.read_bytes()) != freeze["jar_sha256"]:
        parser.error("captured jar changed")
    report = {"gate": "automatic-scheduling", "freeze_sha256": digest(freeze_bytes),
              "inputs": freeze["inputs"], "jar_sha256": freeze["jar_sha256"],
              "java_version": subprocess.run(["java", "-version"], capture_output=True, text=True, check=True).stderr,
              "checks": []}
    for case in json.loads((root / "checks.json").read_text()):
        directory = out / case["name"]
        directory.mkdir()
        command = ["java", "-Xmx512m", "-XX:+UseParallelGC", "-cp", str(jar), "tlc2.TLC",
                   "-workers", str(args.workers), "-seed", "1", "-fp", "0", "-metadir",
                   str(directory / "states"), "-config", str(root / (case["name"] + ".cfg")),
                   str(root / case["module"])]
        log = directory / "tlc.log"
        start = time.monotonic()
        with log.open("w") as output:
            try:
                code = subprocess.run(command, stdout=output, stderr=subprocess.STDOUT,
                                      cwd=root, timeout=args.timeout, check=False).returncode
            except subprocess.TimeoutExpired:
                code = None
        data = log.read_bytes()
        text = data.decode(errors="replace")
        invariants = re.findall(r"Error: Invariant (\w+) is violated", text)
        trace = re.findall(r'event\s*\|->\s*"([^"]+)"', text)
        counterexample = (("Error: The behavior up to this point is:" in text
                           or "The following behavior constitutes a counter-example" in text)
                          and len(trace) > 1)
        if case["expect"] == "pass":
            matched = code == 0 and "No error has been found" in text and "0 states left on queue." in text and not invariants
        elif case["expect"] == "invariant":
            matched = code == 12 and invariants == [case["invariant"]] and counterexample
        elif case["expect"] == "temporal":
            matched = (code == 13 and "Temporal properties were violated" in text
                       and "The following behavior constitutes a counter-example" in text
                       and ("Back to state" in text or "Stuttering" in text)
                       and len(trace) > 1 and not invariants)
        else:
            raise ValueError("unknown expected outcome")
        events = iter(trace)
        matched = matched and all(any(e == want for e in events) for want in case.get("required_events", []))
        counters = {field: int(values[-1]) for field in case.get("cost", {})
                    if (values := re.findall(r"\b" + field + r"\s*\|->\s*(\d+)", text))}
        if "cost" in case:
            matched = matched and counters == case["cost"]
        counts = re.findall(r"([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue", text)
        result = {**case, "returncode": code, "matched": matched, "violations": invariants,
                  "counterexample": counterexample, "events": trace, "observed_cost": counters, "counts": counts[-1] if counts else None,
                  "command": command, "seconds": time.monotonic() - start,
                  "log": str(log), "log_sha256": digest(data)}
        report["checks"].append(result)
        save(out / "report.json", report)
        print(("PASS " if matched else "FAIL ") + case["name"], flush=True)
    report["frozen_inputs_unchanged"] = all(digest((root / n).read_bytes()) == h for n, h in freeze["inputs"].items())
    report["matched"] = report["frozen_inputs_unchanged"] and all(c["matched"] for c in report["checks"])
    save(out / "report.json", report)
    return 0 if report["matched"] else 1


if __name__ == "__main__":
    sys.exit(main())
