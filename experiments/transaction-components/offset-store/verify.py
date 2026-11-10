#!/usr/bin/env python3
"""Check addressing builds, source exclusion, rewrite contracts and crash tests."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess


def sha(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", required=True, type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent
    out = args.output_dir.resolve()
    if out == root or root in out.parents:
        parser.error("use a fresh output directory outside the package")
    out.mkdir(parents=True, exist_ok=False)
    inputs = [root / "Cargo.toml", root / "Cargo.lock", Path(__file__), *sorted(root.rglob("*.rs"))]
    hashes = {str(p.relative_to(root)): sha(p.read_bytes()) for p in inputs}
    env = os.environ.copy()
    env.update(CARGO_HOME=str(out / "cargo-home"), CARGO_TARGET_DIR=str(out / "target"), RUSTFLAGS="-Dwarnings")
    report = {"inputs": hashes, "commands": [], "profiles": []}

    def save():
        (out / "report.json").write_text(json.dumps(report, indent=2) + "\n")

    def run(name, command, expected=0, needle=None):
        result = subprocess.run(command, cwd=out, env=env, text=True, capture_output=True)
        data = result.stdout + result.stderr
        (out / (name + ".log")).write_text(data)
        matched = result.returncode == expected and (needle is None or needle in data)
        entry = dict(name=name, command=command, returncode=result.returncode, expected=expected,
                     matched=matched, log_sha256=sha(data.encode()))
        counts = re.findall(r"(\d+) passed; (\d+) failed; (\d+) ignored", data)
        positive = [c for c in counts if int(c[0]) > 0]
        if positive:
            entry["tests"] = dict(zip(("passed", "failed", "ignored"), map(int, positive[-1])))
        report["commands"].append(entry)
        save()
        print(("PASS " if matched else "FAIL ") + name, flush=True)
        return result, entry

    run("cargo-version", ["cargo", "--version"])
    run("rustc-version", ["rustc", "-Vv"])
    common = ["--manifest-path", str(root / "Cargo.toml"), "--offline", "--locked"]
    libraries = {}
    for name, features in [("default", None), ("offset", "address-offset"),
                           ("table", "address-object-table"), ("comparison", "comparison"),
                           ("offset-small", "address-offset,small-test-extents"),
                           ("table-small", "address-object-table,small-test-extents"),
                           ("comparison-small", "comparison,small-test-extents")]:
        flags = [] if features is None else ["--no-default-features", "--features", features]
        _, tests = run(name + "-tests", ["cargo", "test", *common, *flags, "--", "--test-threads=4", "--nocapture"])
        built, entry = run(name + "-build", ["cargo", "build", *common, *flags, "--lib", "--message-format=json"])
        deps = ""
        for line in built.stdout.splitlines():
            try:
                item = json.loads(line)
            except json.JSONDecodeError:
                continue
            if item.get("reason") == "compiler-artifact" and item.get("target", {}).get("name") == "transaction_offset_store":
                for filename in item["filenames"]:
                    path = Path(filename)
                    if path.suffix == ".rmeta":
                        # Bind the hash-specific artifact, not Cargo's final
                        # library copy, which later feature builds overwrite.
                        libraries[name] = path
                    candidate = path.with_name(path.stem.removeprefix("lib") + ".d")
                    if candidate.is_file():
                        deps = candidate.read_text()
        (out / (name + "-depinfo.txt")).write_text(deps)
        checks = {"offset": ("src/addressing/offset.rs" in deps) == (name != "table" and name != "table-small"),
                  "object_table": ("src/addressing/object_table.rs" in deps) == (name not in ("default", "offset", "offset-small"))}
        passed = bool(deps) and entry["matched"] and tests["matched"] and tests.get("tests", {}).get("passed", 0) > 0 and all(checks.values())
        report["profiles"].append(dict(name=name, module_checks=checks, depinfo_sha256=sha(deps.encode()), tests=tests.get("tests"), matched=passed))
        save()
        if name in ("offset", "table"):
            run(name + "-example", ["cargo", "run", *common, *flags, "--example", "relocate", "--", str(out / (name + "-store"))])
    base = ["cargo", "check", *common, "--no-default-features"]
    run("reject-missing", base, 101, "select one addressing policy")
    run("reject-conflicting", [*base, "--features", "address-offset,address-object-table"], 101, "select one addressing policy")
    source = out / "rewrite_contract.rs"
    source.write_text("use transaction_offset_store::DirectReferenceRewriter; fn main() {}\n")
    def rustc(name, library):
        return ["rustc", "--edition=2024", "--emit=metadata", str(source), "--extern", "transaction_offset_store=" + str(library), "-L", "dependency=" + str(library.parent), "-o", str(out / (name + ".rmeta"))]
    run("table-has-no-rewrite-export", rustc("no-export", libraries["table"]), 1, "unresolved import")
    source.write_text("use transaction_offset_store::{DirectReferenceRewriter,ObjectTable}; fn require<T: DirectReferenceRewriter>() {} fn main(){require::<ObjectTable>();}\n")
    run("table-does-not-implement-rewriter", rustc("no-impl", libraries["comparison"]), 1, "is not satisfied")
    source.write_text("use transaction_offset_store::{DirectReferenceRewriter,CopyPlan}; fn require<T: DirectReferenceRewriter>() {} fn main(){require::<CopyPlan>();}\n")
    run("offset-plan-implements-rewriter", rustc("offset-impl", libraries["comparison"]))
    report["inputs_unchanged"] = all(sha((root / p).read_bytes()) == digest for p, digest in hashes.items())
    report["matched"] = report["inputs_unchanged"] and all(c["matched"] for c in report["commands"]) and all(p["matched"] for p in report["profiles"])
    save()
    return 0 if report["matched"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
