#!/usr/bin/env python3
"""Qualify the real Wasmtime CC/visibility/admission module selections."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess


def digest(data):
    return hashlib.sha256(data).hexdigest()


def save(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--target-dir", type=Path, required=True)
    parser.add_argument("--jobs", type=int, default=4)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    out = args.output_dir.resolve()
    target = args.target_dir.resolve()
    if out == root or root in out.parents or args.jobs < 1:
        parser.error("use an external output directory and positive job count")
    out.mkdir(parents=True, exist_ok=False)
    spec = importlib.util.spec_from_file_location("cc_bench_module_selection", root / "scripts/transaction-cc-bench.py")
    bench = importlib.util.module_from_spec(spec)
    # dataclasses expects the module to be registered while the benchmark imports.
    import sys
    sys.path.insert(0, str(root))
    sys.modules[spec.name] = bench
    spec.loader.exec_module(bench)
    tx = root / "crates/wasmtime/src/runtime/transaction"
    inputs = [root / "Cargo.toml", root / "Cargo.lock", root / "crates/wasmtime/Cargo.toml", Path(__file__), root / "scripts/transaction-cc-bench.py", tx / "visibility.rs", tx / "state.rs", tx / "mod.rs", tx / "config.rs"]
    for directory in ("visibility", "concurrency", "mvcc"):
        inputs.extend(sorted((tx / directory).rglob("*.rs")))
    inputs.extend(sorted((tx / "state").glob("gc_admission*.rs")))
    hashes = {str(p.relative_to(root)): digest(p.read_bytes()) for p in inputs}
    lock = (root / "Cargo.lock").read_bytes()
    (out / "Cargo.lock.used").write_bytes(lock)
    report = {"scope": "real Wasmtime transaction components", "baseline_commit": subprocess.run(["git", "rev-parse", "HEAD"], cwd=root, capture_output=True, text=True, check=True).stdout.strip(), "inputs": hashes, "commands": [], "profiles": []}
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target)
    def run(name, command, expected=0, needle=None):
        result = subprocess.run(command, cwd=root, env=env, capture_output=True, text=True, check=False)
        text = result.stdout + result.stderr
        (out / (name + ".log")).write_text(text)
        matched = result.returncode == expected and (needle is None or needle in text)
        counts = re.findall(r"(\d+) passed; (\d+) failed; (\d+) ignored", text)
        entry = {"name": name, "command": command, "returncode": result.returncode, "expected": expected, "matched": matched, "log_sha256": digest(text.encode())}
        if counts:
            entry["tests"] = dict(zip(("passed", "failed", "ignored"), map(int, counts[-1])))
            entry["matched"] = matched and int(counts[-1][0]) > 0 and int(counts[-1][1]) == 0
        report["commands"].append(entry)
        save(out / "report.json", report)
        print(("PASS " if entry["matched"] else "FAIL ") + name, flush=True)
        return result, entry

    run("cargo-version", ["cargo", "--version"])
    run("rustc-version", ["rustc", "-Vv"])
    common = ["-p", "wasmtime", "--offline", "--locked", "-j", str(args.jobs)]
    for name, extra in (("default-full", []), ("mvcc-full", ["--features", "transaction-mvcc"])):
        run(name, ["cargo", "test", *common, "--lib", *extra, "--", "--test-threads=4"])

    cc_files = {"lockbased": "lock_based", "no-wait": "no_wait_abort", "optimistic": "optimistic_validation", "strict-2pl": "strict_2pl", "timestamp": "timestamp_ordering", "wait-die": "wait_die", "wound-wait": "wound_wait"}
    single_visibility = "runtime/transaction/visibility/single_version.rs"
    candidates = ["runtime/transaction/visibility/mvcc.rs", "runtime/transaction/mvcc/visibility.rs"]
    mvcc_visibility = next((p for p in candidates if (root / "crates/wasmtime/src" / p).is_file()), None)
    if mvcc_visibility is None:
        raise RuntimeError("MVCC visibility module not found")
    for policy, cc_feature in bench.BASE_POLICIES.items():
        for mvcc in (False, True):
            name = policy + ("-mvcc" if mvcc else "-single")
            features = [*bench.BASE_FEATURES, cc_feature] + (["transaction-mvcc"] if mvcc else [])
            flags = ["--no-default-features", "--features", ",".join(features)]
            built, build_entry = run(name + "-build", ["cargo", "build", *common, "--lib", *flags, "--message-format=json"])
            depfiles = []
            for line in built.stdout.splitlines():
                try:
                    item = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if item.get("reason") == "compiler-artifact" and item.get("target", {}).get("name") == "wasmtime" and "lib" in item.get("target", {}).get("kind", []):
                    for filename in item["filenames"]:
                        path = Path(filename)
                        stem = path.stem.removeprefix("lib")
                        candidate = path.with_name(stem + ".d")
                        if candidate.is_file() and candidate not in depfiles:
                            depfiles.append(candidate)
            deps = "\n".join(p.read_text() for p in depfiles)
            (out / (name + "-depinfo.txt")).write_text(deps)
            checks = {}
            for other, source in cc_files.items():
                key = "runtime/transaction/concurrency/" + source + ".rs"
                checks[key] = (key in deps) == (other == policy)
            checks[single_visibility] = (single_visibility in deps) == (not mvcc)
            checks[mvcc_visibility] = (mvcc_visibility in deps) == mvcc
            for mode in ("single_version", "mvcc"):
                key = "runtime/transaction/state/gc_admission_" + mode + ".rs"
                checks[key] = (key in deps) == (mode == ("mvcc" if mvcc else "single_version"))
            _, tests = run(name + "-transaction-tests", ["cargo", "test", *common, "--lib", *flags, "runtime::transaction::", "--", "--test-threads=4"])
            matched = build_entry["matched"] and tests["matched"] and bool(deps) and all(checks.values())
            report["profiles"].append({"name": name, "features": features, "matched": matched, "module_checks": checks, "depinfo_sha256": digest(deps.encode()), "tests": tests.get("tests")})
            save(out / "report.json", report)
            print(("PASS " if matched else "FAIL ") + name + " module selection", flush=True)
    base = ["cargo", "check", *common, "--lib", "--no-default-features", "--features"]
    run("reject-no-cc", [*base, ",".join([*bench.BASE_FEATURES, "transaction"])], expected=101, needle="transaction requires one transaction concurrency-control feature")
    run("reject-two-cc", [*base, ",".join([*bench.BASE_FEATURES, "transaction-cc-lockbased", "transaction-cc-strict-2pl"])], expected=101, needle="select exactly one transaction concurrency-control feature")
    report["inputs_unchanged"] = all(digest((root / p).read_bytes()) == h for p, h in hashes.items())
    report["lock_unchanged"] = lock == (root / "Cargo.lock").read_bytes()
    report["matched"] = report["inputs_unchanged"] and report["lock_unchanged"] and all(c["matched"] for c in report["commands"]) and len(report["profiles"]) == 14 and all(p["matched"] for p in report["profiles"])
    save(out / "report.json", report)
    return 0 if report["matched"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
