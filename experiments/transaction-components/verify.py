#!/usr/bin/env python3
"""Freeze and run the standalone component probes and finite TLA+ checks."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys


def digest(data):
    return hashlib.sha256(data).hexdigest()


def save(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--jar", type=Path, default=Path.home() / ".cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar")
    parser.add_argument("--frozen", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    rel = Path("experiments/transaction-components")
    out = args.output_dir.resolve()
    if not args.frozen:
        if out == root or root in out.parents:
            parser.error("use a fresh output directory outside the checkout")
        names = [rel / "verify.py", rel / "addressing/probe.rs", rel / "addressing/naming.rs", rel / "logging/probe.rs", Path("crates/wasmtime/src/runtime/transaction/ids.rs"), Path("rustfmt.toml")]
        for pattern in ("*.tla", "*.cfg", "check.py", "checks.json"):
            names.extend(p.relative_to(root) for p in sorted((root / rel / "models").glob(pattern)))
        captured = {str(n): (root / n).read_bytes() for n in names}
        out.mkdir(parents=True, exist_ok=False)
        for name, data in captured.items():
            dest = out / "inputs" / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
            dest.chmod(0o444)
        jar = args.jar.read_bytes()
        (out / "tla2tools.jar").write_bytes(jar)
        (out / "tla2tools.jar").chmod(0o444)
        revision = subprocess.run(["git", "rev-parse", "HEAD"], cwd=root, capture_output=True, text=True, check=True).stdout.strip()
        save(out / "freeze.json", {"baseline_commit": revision, "source": str(root), "inputs": {n: digest(b) for n, b in captured.items()}, "jar_sha256": digest(jar)})
        (out / "freeze.json").chmod(0o444)
        return subprocess.run([sys.executable, str(out / "inputs" / rel / "verify.py"), "--frozen", "--output-dir", str(out)], check=False).returncode

    freeze = json.loads((out / "freeze.json").read_text())
    def unchanged():
        return root == out / "inputs" and all(digest((root / n).read_bytes()) == h for n, h in freeze["inputs"].items()) and digest((out / "tla2tools.jar").read_bytes()) == freeze["jar_sha256"]
    if not unchanged():
        parser.error("frozen input mismatch")
    report = {"scope": "standalone experiments, not runtime qualification", "baseline_commit": freeze["baseline_commit"], "freeze_sha256": digest((out / "freeze.json").read_bytes()), "inputs": freeze["inputs"], "commands": []}
    def run(name, command):
        result = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False)
        data = result.stdout + result.stderr
        (out / (name + ".log")).write_text(data)
        entry = {"name": name, "command": command, "returncode": result.returncode, "log_sha256": digest(data.encode())}
        counts = re.findall(r"(\d+) passed; (\d+) failed; (\d+) ignored", data)
        if counts:
            entry["tests"] = dict(zip(("passed", "failed", "ignored"), map(int, counts[-1])))
        report["commands"].append(entry)
        save(out / "validation.json", report)
        print(("PASS " if result.returncode == 0 else "FAIL ") + name, flush=True)
        return result.returncode == 0

    ok = run("rustc-version", ["rustc", "-Vv"])
    ok = run("java-version", ["java", "-version"]) and ok
    for name, relative_source in (("addressing", "addressing/probe.rs"), ("naming", "addressing/naming.rs"), ("logging", "logging/probe.rs")):
        source = str(root / rel / relative_source)
        ok = run(name + "-format", ["rustfmt", "--edition", "2024", "--check", source]) and ok
        compiled = run(name + "-compile", ["rustc", "--edition=2024", "-D", "warnings", "--test", source, "-o", str(out / (name + "-tests"))])
        ok = compiled and ok
        if compiled:
            ok = run(name + "-tests", [str(out / (name + "-tests")), "--nocapture", "--test-threads=1"]) and ok
    source = str(root / rel / "logging/probe.rs")
    compiled = run("logging-metrics-compile", ["rustc", "--edition=2024", "-A", "dead_code", source, "-o", str(out / "logging-metrics")])
    ok = compiled and ok
    if compiled:
        ok = run("logging-metrics", [str(out / "logging-metrics")]) and ok
    ok = run("tla", [sys.executable, str(root / rel / "models/check.py"), "--output-dir", str(out / "tla"), "--jar", str(out / "tla2tools.jar")]) and ok
    model_report = out / "tla/report.json"
    if model_report.exists():
        models = json.loads(model_report.read_text())
        report["models"] = {"report_sha256": digest(model_report.read_bytes()), "matched": models["matched"], "checks": [{"name": c["name"], "expect": c["expect"], "matched": c["matched"], "counts": c["counts"]} for c in models["checks"]]}
        ok = models["matched"] and ok
    report["frozen_inputs_unchanged"] = unchanged()
    report["matched"] = ok and report["frozen_inputs_unchanged"]
    save(out / "validation.json", report)
    return 0 if report["matched"] else 1


if __name__ == "__main__":
    sys.exit(main())
