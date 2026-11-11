#!/usr/bin/env python3
"""Serialized native qualification; default invocation writes a plan, never Cargo.

All run output and Cargo targets must be outside the worktree/common repository.
Reference profiles and supported positive filters are read as data, not imported.
"""
from __future__ import annotations

import argparse
import ast
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
import tomllib

HERE = Path(__file__).resolve().parent
DEFAULT_ROOT = HERE.parents[3]
FULL_SUITES = {"all-table", "all-table-mvcc"}
# Add only the new selection tests, not the legacy table-only semantic fixtures.
HELPER_FILTERS = {
    "selected_closure": ["recovery::control::semantic::tests::selection::"],
    "nonobject_validation": ["recovery::nonobject_metadata::tests::staged_validation::"],
    "undo_pgc": ["recovery::undo_recovery::tests::", "recovery::manifests::tests::"],
    "ranged_metadata": [
        "recovery::committed_scan::certified_tests::ranged_tests::",
        "recovery::certificates::ranged::",
        "recovery::control::carriers::ranged::tests::",
        "recovery::control::inventory::cursor::tests::",
        "transaction::persist::gc_control::ranged::tests::",
        "selected_bootstrap_attempts_report_exact_physical_bytes_at_one",
    ],
    "retained_snapshot_layouts": [
        "recovery::retained::snapshot::tests::", "recovery::retained::layouts::tests::",
        "recovery::retained::stream::tests::", "recovery::retained::encoding::tests::",
    ],
    "capture_observations_tokens": [
        "append_policy::capture::read_observation_tests::",
        "append_policy::capture::preparation_tests::",
        "append_policy::capture_protocol_tests::",
    ],
    "control_finalization": [
        "transaction::persist::control_linear::tests::",
        "transaction::state::control_capture::tests::",
    ],
    "retained_closing": ["transaction::state::retained_closing::tests::"],
    "source_pins": [
        "preparation_observation_requires_the_same_retained_pin_that_blocks_retirement",
        "automatic_gc_pinned_source_defers_reclamation_then_completes",
    ],
}


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def utc() -> str:
    return datetime.now(timezone.utc).isoformat()


def git(root: Path, *args: str) -> bytes:
    return subprocess.check_output(["git", *args], cwd=root)


def matrix(root: Path):
    """Read the reference runner's pure assignments without executing its body."""
    reference = root / "experiments/transaction-components/concurrent-gc/reference-gc/verify.py"
    tree = ast.parse(reference.read_text(), filename=str(reference))
    default = tomllib.loads((root / "crates/wasmtime/Cargo.toml").read_text())["features"]["default"]
    values = {"DEFAULT": default}
    wanted = {"REF_ONLY", "PARALLEL_ONLY", "ALL", "PROFILES", "BASE", "REGRESSION"}
    allowed = (ast.Expression, ast.Constant, ast.Name, ast.Load, ast.Store, ast.List,
               ast.Tuple, ast.Dict, ast.BinOp, ast.Add, ast.ListComp, ast.comprehension,
               ast.Compare, ast.NotEq, ast.Eq, ast.In, ast.NotIn)
    for node in tree.body:
        if not isinstance(node, ast.Assign) or len(node.targets) != 1:
            continue
        target = node.targets[0]
        if not isinstance(target, ast.Name) or target.id not in wanted:
            continue
        expression = ast.Expression(node.value)
        if any(not isinstance(part, allowed) for part in ast.walk(expression)):
            raise ValueError(f"reference assignment {target.id} needs an explicit reader update")
        values[target.id] = eval(compile(expression, str(reference), "eval"), {"__builtins__": {}}, values)
    if not wanted <= values.keys():
        raise ValueError("reference profile/filter assignments missing")
    if not FULL_SUITES <= values["PROFILES"].keys():
        raise ValueError("reference TABLE profile names changed")
    return reference, values


def inputs(root: Path) -> dict[str, str | None]:
    """Git-visible Rust/Cargo and scoped oracle Python/JSONL, including deletions."""
    paths = git(root, "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--",
                ":(glob)**/*.rs", ":(glob)**/Cargo.toml", ":(glob)**/Cargo.lock", "Cargo.toml", "Cargo.lock",
                ":(glob)tests/transaction_gc_scan_oracle/**/*.py",
                ":(glob)tests/transaction_gc_scan_oracle/**/*.jsonl")
    names = sorted({os.fsdecode(p) for p in paths.split(b"\0") if p})
    return {name: sha((root / name).read_bytes()) if (root / name).is_file() else None for name in names}


def write_json(path: Path, value):
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value, indent=2) + "\n")
    temporary.replace(path)


def external(path: str, root: Path) -> Path:
    result = Path(path).expanduser().resolve()
    common = Path(os.fsdecode(git(root, "rev-parse", "--git-common-dir")).strip())
    common = (root / common).resolve() if not common.is_absolute() else common.resolve()
    forbidden = [root, common]
    if common.name == ".git":
        forbidden.append(common.parent)
    if any(result == p or result.is_relative_to(p) for p in forbidden):
        raise ValueError(f"output/target must be external to the repository: {result}")
    return result


def command(root: Path, target: Path, name: str, values, jobs: int, threads: int, full_suite: bool = True):
    options, features = values["PROFILES"][name]
    base = list(values["BASE"])
    regression = [] if name.startswith("reference-") else list(values["REGRESSION"])
    helpers = [item for group in HELPER_FILTERS.values() for item in group]
    filters = [] if full_suite or name in FULL_SUITES else list(dict.fromkeys(base + regression + helpers))
    cmd = ["cargo", "test", "--offline", "--locked", f"-j{jobs}", "--target-dir", str(target), "-p", "wasmtime", *options]
    if features:
        cmd += ["--features", ",".join(features)]
    cmd += ["--lib", "--", f"--test-threads={threads}", *filters]
    return {"profile": name, "scope": "full regular library suite" if not filters else "supported filtered library suite",
            "cargo_options": options, "features_added": features, "filters": filters, "command": cmd,
            "cwd": str(root), "status": "planned"}


def parsed_tests(text: str):
    tests = {}
    for name, status in re.findall(r"^test (\S+)(?: - should panic)? \.\.\. (ok|FAILED|ignored)(?:,.*)?$", text, re.M):
        tests[name] = status
    summaries = list(re.finditer(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;.*$", text, re.M))
    counts = dict(zip(("passed", "failed", "ignored"), map(int, summaries[-1].groups()))) if summaries else None
    if counts is not None:
        filtered = re.search(r"; (\d+) filtered out;", summaries[-1][0])
        counts["filtered_out"] = int(filtered[1]) if filtered else None
    failed = sorted({name for name, status in tests.items() if status == "FAILED"}
                    | set(re.findall(r"^---- (\S+) stdout ----$", text, re.M)))
    if summaries:
        # Crash tests print child libtest output inside the parent's diagnostics.
        # The last summary and its immediately preceding failure-name footer
        # describe the parent suite; child headers remain in the raw log.
        footer = re.search(r"^failures:[ \t]*\n((?:[ \t]+\S+[ \t]*\n)+)\s*\Z",
                           text[:summaries[-1].start()], re.M)
        names = re.findall(r"^[ \t]+(\S+)[ \t]*$", footer[1], re.M) if footer else []
        if counts["failed"] == 0:
            failed = []
        elif len(names) == counts["failed"] and len(set(names)) == len(names):
            failed = sorted(names)
    return tests, counts, failed


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT, help="source worktree, including a parent-managed baseline checkout")
    parser.add_argument("--output-dir", help="new external output directory; existing nonempty directories are refused")
    parser.add_argument("--target-dir", help="external Cargo target; parent must serialize all users")
    parser.add_argument("--profiles", nargs="+", help="reference profile names; default: all twelve")
    parser.add_argument("--list-profiles", action="store_true")
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--full-suite", dest="full_suite", action="store_true", default=True,
                       help="full regular --lib suite for every selected profile (default qualification)")
    scope.add_argument("--supported-filter-diagnostic", dest="full_suite", action="store_false",
                       help="historical supported-filter diagnostic only; cannot qualify a profile")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--execute", action="store_true", help="run Cargo serially; otherwise only write a plan")
    mode.add_argument("--plan-only", action="store_true", help="explicit spelling of the safe default; invokes no Cargo/rustc")
    parser.add_argument("--cargo-jobs", type=int, default=4)
    parser.add_argument("--test-threads", type=int, default=4)
    parser.add_argument("--baseline-failure-log", type=Path, help="read-only comparison ledger; known failures still fail qualification")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    reference, values = matrix(root)
    if args.list_profiles:
        for name in values["PROFILES"]:
            print(name, "full regular library suite (default)")
        return 0
    if not args.output_dir or not args.target_dir:
        parser.error("--output-dir and --target-dir are required")
    if args.cargo_jobs <= 0 or args.test_threads <= 0:
        parser.error("job and thread counts must be positive")
    names = args.profiles or list(values["PROFILES"])
    if len(set(names)) != len(names) or set(names) - values["PROFILES"].keys():
        parser.error("profiles must be unique names from --list-profiles")
    output, target = external(args.output_dir, root), external(args.target_dir, root)
    if output == target:
        parser.error("output and Cargo target directories must differ")
    if output.exists() and any(output.iterdir()):
        parser.error("output directory is not empty; choose a new directory to preserve prior evidence")
    output.mkdir(parents=True, exist_ok=True)
    logs = output / "logs"
    logs.mkdir()
    initial = inputs(root)
    write_json(output / "inputs.json", initial)
    runner_inputs = {str(p): sha(p.read_bytes()) for p in (Path(__file__).resolve(), reference)}
    cases = [command(root, target, name, values, args.cargo_jobs, args.test_threads, args.full_suite) for name in names]
    report = {"created_utc": utc(), "status": "planned", "mode": "execute" if args.execute else "plan-only",
              "scope": "Full regular --lib suites for every selected profile." if args.full_suite else "Historical supported-filter diagnostic; not final qualification.",
              "full_suite_qualification": args.full_suite,
              "root": str(root), "target_dir": str(target), "head": os.fsdecode(git(root, "rev-parse", "HEAD")).strip(),
              "input_scope": "All git-visible workspace Rust sources, Cargo.toml/Cargo.lock, and .py/.jsonl files under tests/transaction_gc_scan_oracle; deleted files are null. Includes both compiled-in adapter fixture sets and Python oracle dependencies, not unrelated JSON evidence or a complete dependency/toolchain manifest.",
              "inputs_file": "inputs.json", "inputs_manifest_sha256": sha((output / "inputs.json").read_bytes()),
              "runner_input_sha256": runner_inputs,
              "reference_base_filters": values["BASE"], "reference_regression_filters": values["REGRESSION"],
              "helper_filter_groups": HELPER_FILTERS, "cases": cases,
              "limits": ["Moving selected-C remains synchronous; no boundedness or latency GO.",
                         "Historical positive-filter diagnostics cannot qualify a profile or suppress the full-suite failure ledger.",
                         "Historical full-offset failures are preserved separately; no failed test is hidden or converted to a pass.",
                         "Tests ignored by libtest remain reported; unmatched helper filters can reflect compile-time capabilities and are recorded."]}
    baseline = None
    if args.baseline_failure_log:
        raw = args.baseline_failure_log.read_bytes()
        baseline = set(parsed_tests(raw.decode(errors="replace"))[2])
        report["baseline_failure_log"] = {"path": str(args.baseline_failure_log.resolve()), "sha256": sha(raw), "failed_names": sorted(baseline)}
    write_json(output / "report.json", report)
    if not args.execute:
        print(f"Planned {len(cases)} profiles: {output / 'report.json'}; no Cargo/rustc invoked.")
        return 0
    # No environment dump: record only compiler flags that alter the tested code.
    report["build_environment"] = {k: os.environ[k] for k in ("RUSTFLAGS", "RUSTDOCFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_TARGET") if k in os.environ}
    report["rustc"] = subprocess.check_output(["rustc", "--version", "--verbose"], cwd=root, text=True)
    report["cargo"] = subprocess.check_output(["cargo", "--version"], cwd=root, text=True)
    report["status"] = "running"
    failures = []
    with tempfile.TemporaryDirectory(prefix="temporary-", dir=output) as temporary:
        for case in cases:
            name = case["profile"]
            before = inputs(root)
            write_json(output / f"{name}.inputs.before.json", before)
            if before != initial or any(sha(Path(p).read_bytes()) != h for p, h in runner_inputs.items()):
                case.update(status="source-changed-before-run", source_unchanged=False)
                failures.append(name)
                break
            path = logs / f"{name}.log"
            case.update(status="running", started_utc=utc(), log=str(path), input_before=f"{name}.inputs.before.json")
            write_json(output / "report.json", report)
            print(name, "running", flush=True)
            started = time.monotonic()
            try:
                with path.open("w") as stream:
                    result = subprocess.run(case["command"], cwd=root, stdout=stream, stderr=subprocess.STDOUT,
                                            env=dict(os.environ, TMPDIR=temporary), check=False)
                code = result.returncode
            except (OSError, KeyboardInterrupt) as error:
                with path.open("a") as stream:
                    stream.write(f"\nrunner interruption: {type(error).__name__}: {error}\n")
                code = 130 if isinstance(error, KeyboardInterrupt) else 127
            after = inputs(root)
            write_json(output / f"{name}.inputs.after.json", after)
            raw = path.read_bytes()
            tests, counts, failed = parsed_tests(raw.decode(errors="replace"))
            observed = {group: {pattern: sum(pattern in name for name in tests) for pattern in patterns} for group, patterns in HELPER_FILTERS.items()}
            stable = before == after == initial and all(sha(Path(p).read_bytes()) == h for p, h in runner_inputs.items())
            good = (code == 0 and counts is not None and counts["failed"] == 0
                    and counts["passed"] > 0 and stable
                    and (not args.full_suite or counts["filtered_out"] == 0))
            case.update(status="passed" if good else "failed", exit_code=code, completed_utc=utc(), elapsed_seconds=time.monotonic() - started,
                        log_sha256=sha(raw), input_after=f"{name}.inputs.after.json", source_unchanged=stable,
                        counts=counts, failed_names=failed, test_statuses=tests, helper_filter_matches=observed)
            if baseline is not None:
                case["baseline_comparison"] = {"new_failed_in_executed_selection": sorted(set(failed) - baseline),
                    "common_failed": sorted(set(failed) & baseline),
                    "baseline_failed_not_executed": sorted(baseline - tests.keys()),
                    "note": "Known failures still fail this case; unexecuted baseline failures are not fixed or qualified."}
            if not good:
                failures.append(name)
            report["failed_profiles"] = failures
            write_json(output / "report.json", report)
            print(name, case["status"], counts, flush=True)
            if not stable or code == 130:
                break
    report["failed_profiles"] = failures
    report["status"] = "failed" if failures else ("passed" if args.full_suite else "diagnostic-passed")
    report["completed_utc"] = utc()
    write_json(output / "report.json", report)
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
