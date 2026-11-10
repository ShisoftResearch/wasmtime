#!/usr/bin/env python3
"""Freeze and run the standalone component probes and finite TLA+ checks."""
import argparse
import csv
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib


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
        names = [rel / "verify.py", rel / "README.md", Path("crates/wasmtime/src/runtime/transaction/ids.rs"), Path("rustfmt.toml"), rel / "policy-store/Cargo.toml", rel / "policy-store/Cargo.lock", rel / "policy-store/feature_matrix.py"]
        names.extend(rel / "policy-store" / name for name in ("README.md", "finder-notes.md", "engine-notes.md"))
        for directory in ("addressing", "logging", "policy-store"):
            names.extend(p.relative_to(root) for p in sorted((root / rel / directory).rglob("*.rs")))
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
    def run(name, command, expected=0, needle=None):
        result = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False)
        data = result.stdout + result.stderr
        (out / (name + ".log")).write_text(data)
        matched = result.returncode == expected and (needle is None or needle in data)
        entry = {"name": name, "command": command, "returncode": result.returncode, "expected": expected, "matched": matched, "log_sha256": digest(data.encode())}
        counts = re.findall(r"(\d+) passed; (\d+) failed; (\d+) ignored", data)
        if counts:
            entry["tests"] = dict(zip(("passed", "failed", "ignored"), map(int, counts[-1])))
        report["commands"].append(entry)
        save(out / "validation.json", report)
        print(("PASS " if matched else "FAIL ") + name, flush=True)
        return matched

    ok = run("rustc-version", ["rustc", "-Vv"])
    ok = run("java-version", ["java", "-version"]) and ok
    manifest = tomllib.loads((root / rel / "policy-store/Cargo.toml").read_text())
    feature_names = list(manifest["features"])
    feature_flags = ["--check-cfg", "cfg(test)", "--check-cfg", "cfg(feature, values(" + ",".join(json.dumps(n) for n in feature_names) + "))"]
    for name in feature_names:
        feature_flags += ["--cfg", 'feature="' + name + '"']
    for name, relative_source in (("addressing", "addressing/probe.rs"), ("naming", "addressing/naming.rs"), ("logging", "logging/probe.rs")):
        source = str(root / rel / relative_source)
        ok = run(name + "-format", ["rustfmt", "--edition", "2024", "--check", source]) and ok
        compiled = run(name + "-compile", ["rustc", "--edition=2024", *feature_flags, "-D", "warnings", "--test", source, "-o", str(out / (name + "-tests"))])
        ok = compiled and ok
        if compiled:
            ok = run(name + "-tests", [str(out / (name + "-tests")), "--nocapture", "--test-threads=1"]) and ok
    source = str(root / rel / "logging/probe.rs")
    compiled = run("logging-metrics-compile", ["rustc", "--edition=2024", *feature_flags, "-A", "dead_code", source, "-o", str(out / "logging-metrics")])
    ok = compiled and ok
    if compiled:
        ok = run("logging-metrics", [str(out / "logging-metrics")]) and ok
    source = str(root / rel / "policy-store/main.rs")
    ok = run("policy-store-format", ["rustfmt", "--edition", "2024", "--check", source]) and ok
    compiled = run("policy-store-test-compile", ["rustc", "--edition=2024", *feature_flags, "-D", "warnings", "--test", source, "-o", str(out / "policy-store-tests")])
    ok = compiled and ok
    if compiled:
        ok = run("policy-store-tests", [str(out / "policy-store-tests"), "--nocapture", "--test-threads=2"]) and ok
        text = (out / "policy-store-tests.log").read_text()
        samples = re.findall(r"RECOVERY,(zero|redo|undo),(indexed),(\d+),(true|false),(\d+),(\d+),(\d+),(\d+)", text)
        report["recovery_samples"] = [{"logging": s[0], "object_table": s[1], "commit_crash_step": int(s[2]), "accepted": s[3] == "true", "repair_bytes": int(s[4]), "syncs": int(s[5]), "read_bytes": int(s[6]), "repair_steps": int(s[7])} for s in samples]
        counts = re.findall(r"commit process exits=(\d+); recovery process exits=(\d+)", text)
        if counts:
            report["integrated_crash_exits"] = dict(zip(("commit", "recovery"), map(int, counts[-1])))
        ok = (
            bool(counts)
            and len(samples) == int(counts[-1][0])
            and {sample[0] for sample in samples} == {"zero", "redo", "undo"}
            and ok
        )
    compiled = run("policy-store-cli-compile", ["rustc", "--edition=2024", *feature_flags, "-O", "-D", "warnings", source, "-o", str(out / "policy-store")])
    ok = compiled and ok
    if compiled:
        ok = run("policy-list", [str(out / "policy-store"), "policies"], needle="logging=zero,redo,undo; object-table=indexed") and ok
        for logging in ("zero", "redo", "undo"):
            fixed = "run-" + logging + "-indexed"
            ran = run(fixed, [str(out / "policy-store"), "run", str(out / fixed), "--logging", logging, "--transactions", "8"], needle=f"logging={logging} object-table=indexed resident-entries=2 values=[92, 208]")
            ok = ran and ok
            ok = run("inspect-" + logging + "-indexed", [str(out / "policy-store"), "inspect", str(out / fixed)], needle="object-table=indexed resident-entries=2 values=[92, 208]") and ok
            name = "demo-" + logging + "-indexed"
            ok = run(name, [str(out / "policy-store"), "demo", str(out / name), "--logging", logging], needle="compiled-policy recovery values=[92, 208]; retained E unchanged; object-table=indexed") and ok
        report["removed_selector_checks"] = []
        for flag in ("--table", "--object-table"):
            for value in ("off", "on"):
                name = "reject-" + flag[2:] + "-" + value
                dest = out / name
                refused = run(name, [str(out / "policy-store"), "run", str(dest), flag, value], expected=1, needle="unknown flag")
                matched = refused and not dest.exists()
                report["removed_selector_checks"].append({"flag": flag, "value": value, "matched": matched, "store_created": dest.exists()})
                ok = matched and ok
        compared = run("policy-comparison", [str(out / "policy-store"), "compare", str(out / "policy-comparison"), "--transactions", "8", "--lookups", "100"])
        ok = compared and ok
        if compared:
            rows = list(csv.DictReader((out / "policy-comparison.log").read_text().splitlines()))
            report["comparison"] = rows
            matrix = {(r["phase"], r["logging"], r["object_table"]) for r in rows}
            expected = {(phase, logging, "indexed") for phase in ("commit", "lookup", "abort") for logging in ("zero", "redo", "undo")}
            ok = matrix == expected and len(rows) == len(expected) and ok
            for row in rows:
                ok = int(row["resident_entries"]) == 2 and ok
                if row["phase"] == "lookup":
                    ok = (int(row["finder_candidates"]) == 0 and int(row["scanned_records"]) == 0 and int(row["direct_reads"]) == 100) and ok
                if row["phase"] in ("commit", "abort"):
                    ok = (int(row["value_log_bytes"]) == 0 if row["logging"] == "zero" else int(row["value_log_bytes"]) > 0) and ok
    ok = run("feature-matrix", [sys.executable, str(root / rel / "policy-store/feature_matrix.py"), "--output-dir", str(out / "features")]) and ok
    matrix_report = out / "features/report.json"
    if matrix_report.exists():
        matrix = json.loads(matrix_report.read_text())
        report["feature_matrix"] = {"report_sha256": digest(matrix_report.read_bytes()), "matched": matrix["matched"], "profiles": len(matrix["profiles"]), "refusals": len(matrix["refusals"]), "history_checks": len(matrix["history_checks"])}
        ok = matrix["matched"] and ok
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
