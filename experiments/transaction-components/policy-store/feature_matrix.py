#!/usr/bin/env python3
"""Test specialized policies, source exclusion, and disabled-history refusal."""
import argparse
import csv
import io
import hashlib
import itertools
import json
import os
from pathlib import Path
import re
import shutil
import subprocess


def sha(data):
    return hashlib.sha256(data).hexdigest()


def save(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n")


def directory_hashes(path):
    return {str(p.relative_to(path)): sha(p.read_bytes()) for p in sorted(path.rglob("*")) if p.is_file()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, required=True)
    args = parser.parse_args()
    source = Path(__file__).resolve().parent
    out = args.output_dir.resolve()
    if source == out or source in out.parents:
        parser.error("output must be outside package sources")
    out.mkdir(parents=True, exist_ok=False)
    manifest = source / "Cargo.toml"
    lock_before = (source / "Cargo.lock").read_bytes()
    report = {"scope": "standalone experimental policy package", "commands": [], "profiles": [], "refusals": [], "history_checks": []}
    binaries = {}
    env = os.environ.copy()
    # Avoid the enclosing research checkout's patch overrides and user Cargo
    # configuration; this dependency-free package must build on its own.
    env["CARGO_HOME"] = str(out / "cargo-home")
    env["RUSTFLAGS"] = "-Dwarnings"
    failed = False

    def run(name, command, target=None, expected=0, needle=None):
        nonlocal failed
        local = env.copy()
        if target is not None:
            local["CARGO_TARGET_DIR"] = str(target)
        result = subprocess.run(command, cwd=out, env=local, capture_output=True, text=True, check=False)
        data = result.stdout + result.stderr
        (out / (name + ".log")).write_text(data)
        matched = result.returncode == expected and (needle is None or needle in data)
        entry = {"name": name, "command": command, "returncode": result.returncode, "expected": expected, "matched": matched, "log_sha256": sha(data.encode())}
        counts = re.findall(r"(\d+) passed; (\d+) failed; (\d+) ignored", data)
        if counts:
            entry["test_harnesses"] = [dict(zip(("passed", "failed", "ignored"), map(int, c))) for c in counts]
        report["commands"].append(entry)
        failed = failed or not matched
        save(out / "report.json", report)
        return result, entry

    run("cargo-version", ["cargo", "--version"])
    run("rustc-version", ["rustc", "-Vv"])
    profiles = [("default", None, "zero", None), ("comparison", "comparison", None, None)]
    for logging in ("zero", "redo", "undo"):
        features = f"logging-{logging},object-table-indexed"
        profiles.append((logging + "-indexed", features, logging, None))
    for naming, resolver, encoding in itertools.product(("monotonic", "qualified"), ("sparse", "dense"), ("whole", "delta")):
        features = f"logging-zero,object-table-indexed,probe-policies,naming-{naming},resolver-{resolver},encoding-{encoding}"
        profiles.append((f"probes-{naming}-{resolver}-{encoding}", features, "zero", (naming, resolver, encoding)))

    for name, features, logging, probes in profiles:
        target = out / "targets" / name
        cargo = ["cargo", "test", "--manifest-path", str(manifest), "--offline", "--locked"]
        if features is not None:
            cargo += ["--no-default-features", "--features", features]
        _, tested = run(name + "-tests", cargo + ["--", "--nocapture", "--test-threads=2"], target)
        build = cargo[:]
        build[1] = "build"
        built, entry = run(name + "-build", build + ["--release", "--message-format=json"], target)
        artifacts = []
        for line in built.stdout.splitlines():
            try:
                item = json.loads(line)
            except json.JSONDecodeError:
                continue
            if item.get("reason") == "compiler-artifact" and item.get("target", {}).get("name") == "policy-store" and item.get("executable"):
                artifacts.append(item["executable"])
        if not entry["matched"] or not artifacts:
            failed = True
            print("FAIL " + name, flush=True)
            continue
        binary = out / ("policy-store-" + name)
        shutil.copy2(artifacts[-1], binary)
        binaries[name] = binary
        deps = "\n".join(p.read_text() for p in target.rglob("*.d"))
        (out / (name + "-depinfo.txt")).write_text(deps)
        expected_logging = ("zero", "redo", "undo") if name == "comparison" else (logging,)
        isolation = {}
        for policy in ("zero", "redo", "undo"):
            key = f"engine/logging/{policy}.rs"
            isolation[key] = (key in deps) == (policy in expected_logging)
        isolation["finder/indexed.rs"] = "finder/indexed.rs" in deps
        isolation["finder/stream_selection.rs"] = "finder/stream_selection.rs" in deps
        isolation["finder/scan.rs"] = "finder/scan.rs" not in deps
        auxiliary = {"addressing/naming": ("monotonic", "qualified"), "addressing/resolver": ("sparse", "dense"), "logging/encoding": ("whole", "delta")}
        for n, (prefix, choices) in enumerate(auxiliary.items()):
            enabled = choices if name == "comparison" else ((probes[n],) if probes else ())
            for policy in choices:
                key = f"{prefix}/{policy}.rs"
                isolation[key] = (key in deps) == (policy in enabled)
        dep_ok = bool(deps) and all(isolation.values())
        failed = failed or not dep_ok
        listing, listed = run(name + "-policies", [str(binary), "policies"])
        expected_list = "logging=" + ",".join(expected_logging) + "; object-table=indexed"
        listed_ok = listed["matched"] and listing.stdout.strip() == expected_list
        failed = failed or not listed_ok
        run(name + "-smoke", [str(binary), "run", str(out / ("store-" + name))])
        row = {"name": name, "features": features, "test_harnesses": tested.get("test_harnesses", []), "dependency_isolation": isolation, "compiled_policy_sources": [key for key in isolation if key in deps], "depinfo_sha256": sha(deps.encode()), "matched": tested["matched"] and entry["matched"] and dep_ok and listed_ok, "binary_sha256": sha(binary.read_bytes())}
        report["profiles"].append(row)
        print(("PASS " if row["matched"] else "FAIL ") + name, flush=True)

    base = ["cargo", "check", "--manifest-path", str(manifest), "--offline", "--locked", "--no-default-features"]
    invalid = [
        ("none", None, "select a logging policy"),
        ("no-finder", "logging-zero", "select an object-finding policy"),
        ("no-logging", "object-table-indexed", "select a logging policy"),
        ("two-logging", "logging-zero,logging-redo,object-table-indexed", "select one policy per component"),
        ("removed-scan-feature", "logging-zero,object-table-scan", "does not contain this feature"),
        ("two-naming", "logging-zero,object-table-indexed,naming-monotonic,naming-qualified", "select one policy per component"),
        ("two-resolver", "logging-zero,object-table-indexed,resolver-sparse,resolver-dense", "select one policy per component"),
        ("two-encoding", "logging-zero,object-table-indexed,encoding-whole,encoding-delta", "select one policy per component"),
        ("missing-probes", "logging-zero,object-table-indexed,probe-policies", "select a naming policy"),
        ("missing-probe-marker", "logging-zero,object-table-indexed,naming-qualified", "auxiliary policy features require probe-policies"),
    ]
    for name, features, needle in invalid:
        command = base + (["--features", features] if features else [])
        _, entry = run("reject-" + name, command, out / "targets" / ("reject-" + name), expected=101, needle=needle)
        report["refusals"].append({"name": name, "matched": entry["matched"]})

    if "comparison" in binaries:
        all_binary = binaries["comparison"]
        for logging in ("zero", "redo", "undo"):
            run("sample-" + logging, [str(all_binary), "run", str(out / ("sample-" + logging)), "--logging", logging])
        run("sample-mixed", [str(all_binary), "demo", str(out / "sample-mixed")])
        for logging in ("zero", "redo", "undo"):
            name = logging + "-indexed"
            if name not in binaries:
                failed = True
                continue
            binary = binaries[name]
            for other in ("zero", "redo", "undo"):
                if other == logging:
                    result, same = run(name + "-same-history", [str(binary), "inspect", str(out / ("sample-" + other))])
                    failed = failed or not (same["matched"] and "values=[92, 208]" in result.stdout)
                else:
                    dest = out / f"disabled-history-{name}-{other}"
                    shutil.copytree(out / ("sample-" + other), dest)
                    with (dest / "journal.v3").open("ab") as stream:
                        stream.write(b"partial-tail")
                    before = directory_hashes(dest)
                    _, entry = run(name + "-foreign-" + other, [str(binary), "inspect", str(dest)], expected=1, needle="not compiled")
                    unchanged = before == directory_hashes(dest)
                    failed = failed or not unchanged
                    report["history_checks"].append({"profile": name, "history": other, "matched": entry["matched"] and unchanged, "files_unchanged": unchanged})
                    missing = out / f"uncompiled-option-{name}-{other}"
                    _, refused = run(name + "-uncompiled-option-" + other, [str(binary), "run", str(missing), "--logging", other], expected=1, needle="not compiled")
                    failed = failed or missing.exists()
                    report["refusals"].append({"name": name + "-logging-" + other, "matched": refused["matched"] and not missing.exists()})
            dest = out / ("disabled-mixed-" + name)
            shutil.copytree(out / "sample-mixed", dest)
            before = directory_hashes(dest)
            _, entry = run(name + "-mixed-history", [str(binary), "inspect", str(dest)], expected=1, needle="not compiled")
            unchanged = before == directory_hashes(dest)
            failed = failed or not unchanged
            report["history_checks"].append({"profile": name, "history": "mixed", "matched": entry["matched"] and unchanged, "files_unchanged": unchanged})

        compared, entry = run("logging-comparison", [str(all_binary), "compare", str(out / "logging-comparison"), "--transactions", "8", "--lookups", "100"])
        rows = list(csv.DictReader(io.StringIO(compared.stdout)))
        comparison_ok = (
            entry["matched"] and len(rows) == 9
            and {(row["logging"], row["phase"]) for row in rows} == set(itertools.product(("zero", "redo", "undo"), ("commit", "lookup", "abort")))
            and all(row["object_table"] == "indexed" and row["resident_entries"] == "2" for row in rows)
            and all(row["finder_candidates"] == "0" and row["scanned_records"] == "0" and row["direct_reads"] == "100" for row in rows if row["phase"] == "lookup")
            and all(row["value_log_bytes"] == "0" if row["logging"] == "zero" else int(row["value_log_bytes"]) > 0 for row in rows if row["phase"] in ("commit", "abort"))
        )
        failed = failed or not comparison_ok
        report["comparison"] = {"matched": comparison_ok, "rows": rows}

    # Removed selectors must fail before creating or mutating a store in every build.
    for name, binary in binaries.items():
        for command in ("run", "demo", "inspect"):
            for flag in ("--object-table", "--table"):
                for value in ("off", "on"):
                    label = f"{name}-removed-{command}-{flag[2:]}-{value}"
                    dest = out / ("store-" + name) if command == "inspect" else out / label
                    before = directory_hashes(dest) if dest.exists() else None
                    _, entry = run(label, [str(binary), command, str(dest), flag, value], expected=1, needle="unknown flag")
                    unchanged = (directory_hashes(dest) == before) if before is not None else not dest.exists()
                    failed = failed or not unchanged
                    report["refusals"].append({"name": label, "matched": entry["matched"] and unchanged})

    report["lock_unchanged"] = lock_before == (source / "Cargo.lock").read_bytes()
    report["matched"] = not failed and report["lock_unchanged"] and len(report["profiles"]) == len(profiles)
    save(out / "report.json", report)
    return 0 if report["matched"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
