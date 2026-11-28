#!/usr/bin/env python3
"""Build and run the transaction comparison matrix (thesis phase 3).

Axes: logging {zero, undo, redo} x addressing {table, offset} x visibility
{sv, mvcc} x concurrency control {lockbased, optimistic, timestamp,
wound-wait}; each combination is one release test build, built once and
reused for every cell. A cell adds data kind {linear-memory, object},
workload, read ratio (object cells), GC {off, on} and a worker count; it runs
`repetitions` times, each run in its own driver process, so a cell that fails
or hangs is recorded and the run goes on.

Subcommands (see docs/shisoft/2026-11-28-comparison-matrix-harness.md):

  plan    print the builds, the cells and the not-admitted list
  build   cargo-build every selected combination, copy its test binary
  run     run the selected cells, append one JSON line per (cell, rep)
  report  summarize a results file: markdown tables with bootstrap CIs
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import itertools
import json
import os
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from typing import Any, Iterable, Sequence

REPOSITORY_ROOT = Path(__file__).resolve().parents[1]

# BASE_FEATURES and the CC feature names stay defined once, in the CC bench.
_SPEC = importlib.util.spec_from_file_location(
    "transaction_cc_bench_for_matrix", Path(__file__).with_name("transaction-cc-bench.py")
)
_cc_bench = importlib.util.module_from_spec(_SPEC)
sys.modules[_SPEC.name] = _cc_bench
_SPEC.loader.exec_module(_cc_bench)
BASE_FEATURES: tuple[str, ...] = tuple(_cc_bench.BASE_FEATURES)

LOGGING = {"zero": [], "undo": ["transaction-logging-undo"], "redo": ["transaction-logging-redo"]}
ADDRESSING = {"table": [], "offset": ["transaction-address-offset"]}
VISIBILITY = {"sv": [], "mvcc": ["transaction-mvcc"]}
CC = {
    name: _cc_bench.BASE_POLICIES[name]
    for name in ("lockbased", "optimistic", "timestamp", "wound-wait")
}
STORAGE_FEATURE = "transaction-storage-optane"

DATA_KINDS = ("linear-memory", "object")
WORKLOADS = {
    "linear-memory": ("read-only", "disjoint-writes", "hot-key", "write-skew"),
    "object": ("disjoint-writes", "hot-key", "bank", "write-skew"),
}
DEFAULT_READ_RATIOS = (0, 50, 95)
DEFAULT_WORKERS = (1, 2, 4, 8, 16)

# What each workload's run checks; the driver fails the cell (an error that
# starts with "invariant violated") on any violation.
INVARIANTS = {
    ("linear-memory", "read-only"): "every read returns the seeded value; dataset unchanged",
    ("linear-memory", "disjoint-writes"): "each worker's counter = its committed increments",
    ("linear-memory", "hot-key"): "counter delta = committed increments (no lost update)",
    ("linear-memory", "write-skew"): "no committed read or final state of a pair is (0,0); one restore per schedule",
    ("object", "disjoint-writes"): "no torn read; per-worker monotonic reads; final object w = worker w's increments",
    ("object", "hot-key"): "no torn read; monotonic reads; final hot object = all increments (no lost update)",
    ("object", "bank"): "no torn read; every committed audit and the final state conserve the bank total",
    ("object", "write-skew"): "no committed read and no final state of a pair is (0,0)",
}

# Admission rules the harness knows before running (the driver applies the
# same ones and reports a skipped cell if they are ever bypassed).
NOT_ADMITTED_RULES = (
    (
        lambda cell: cell["data_kind"] == "object" and cell["gc"] and cell["workers"] > 1,
        "a durable persistent GC call requires exactly one attached Store "
        "(begin_gc_with_policy, region_runtime.rs); every object worker is a Store",
    ),
)


def build_name(visibility: str, addressing: str, logging: str, cc: str) -> str:
    return f"{visibility}-{addressing}-{logging}-{cc}"


def parse_build_name(name: str) -> dict[str, str]:
    visibility, addressing, logging, cc = name.split("-", 3)
    if visibility not in VISIBILITY or addressing not in ADDRESSING or logging not in LOGGING or cc not in CC:
        raise ValueError(f"unknown build {name!r}")
    return {"visibility": visibility, "addressing": addressing, "logging": logging, "cc": cc}


def features_for(name: str) -> list[str]:
    """The exact feature closure of one build (with --no-default-features)."""
    axes = parse_build_name(name)
    features = [
        *BASE_FEATURES,
        CC[axes["cc"]],
        *VISIBILITY[axes["visibility"]],
        *ADDRESSING[axes["addressing"]],
        *LOGGING[axes["logging"]],
        STORAGE_FEATURE,
    ]
    assert len([f for f in features if f.startswith("transaction-cc-")]) == 1
    return features


def all_builds() -> list[str]:
    return [
        build_name(v, a, l, c)
        for v, a, l, c in itertools.product(VISIBILITY, ADDRESSING, LOGGING, CC)
    ]


def select_builds(args: argparse.Namespace) -> list[str]:
    chosen = []
    for name in all_builds():
        axes = parse_build_name(name)
        if all(axes[axis] in getattr(args, axis) for axis in ("visibility", "addressing", "logging", "cc")):
            chosen.append(name)
    if args.builds:
        unknown = sorted(set(args.builds) - set(all_builds()))
        if unknown:
            raise SystemExit(f"unknown builds: {unknown}")
        chosen = [name for name in chosen if name in args.builds]
    return chosen


def cells_for(builds: Sequence[str], args: argparse.Namespace) -> list[dict[str, Any]]:
    cells = []
    for build in builds:
        for data_kind in args.data_kinds:
            for workload in WORKLOADS[data_kind]:
                if workload not in args.workloads:
                    continue
                ratios = args.read_ratios if data_kind == "object" else [None]
                for read_ratio, gc, workers in itertools.product(ratios, args.gc, args.workers):
                    cell = {
                        "build": build,
                        **parse_build_name(build),
                        "data_kind": data_kind,
                        "workload": workload,
                        "read_ratio": read_ratio,
                        "gc": gc == "on",
                        "workers": workers,
                    }
                    cell["cell"] = cell_id(cell)
                    cell["not_admitted"] = next(
                        (reason for rule, reason in NOT_ADMITTED_RULES if rule(cell)), None
                    )
                    cells.append(cell)
    return cells


def cell_id(cell: dict[str, Any]) -> str:
    ratio = "" if cell["read_ratio"] is None else f"/r{cell['read_ratio']}"
    gc = "gc-on" if cell["gc"] else "gc-off"
    return f"{cell['build']}/{cell['data_kind']}/{cell['workload']}{ratio}/{gc}/w{cell['workers']}"


def _comma(kind=str, allowed: Iterable[Any] | None = None):
    allowed = None if allowed is None else tuple(allowed)

    def parse(value: str):
        items = [kind(item) for item in value.split(",") if item]
        if not items:
            raise argparse.ArgumentTypeError("empty list")
        if allowed is not None:
            bad = [item for item in items if item not in allowed]
            if bad:
                raise argparse.ArgumentTypeError(f"unknown {bad}; expected {allowed}")
        return items

    return parse


def add_selection(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--visibility", type=_comma(allowed=VISIBILITY), default=list(VISIBILITY))
    parser.add_argument("--addressing", type=_comma(allowed=ADDRESSING), default=list(ADDRESSING))
    parser.add_argument("--logging", type=_comma(allowed=LOGGING), default=list(LOGGING))
    parser.add_argument("--cc", type=_comma(allowed=CC), default=list(CC))
    parser.add_argument("--builds", type=_comma(), default=None, help="explicit build names")
    parser.add_argument("--data-kinds", type=_comma(allowed=DATA_KINDS), default=list(DATA_KINDS))
    parser.add_argument(
        "--workloads",
        type=_comma(allowed=sorted({w for ws in WORKLOADS.values() for w in ws})),
        default=sorted({w for ws in WORKLOADS.values() for w in ws}),
    )
    parser.add_argument("--read-ratios", type=_comma(int), default=list(DEFAULT_READ_RATIOS))
    parser.add_argument("--gc", type=_comma(allowed=("off", "on")), default=["off", "on"])
    parser.add_argument("--workers", type=_comma(int), default=list(DEFAULT_WORKERS))


# ---------------------------------------------------------------- plan


def command_plan(args: argparse.Namespace) -> int:
    builds = select_builds(args)
    cells = cells_for(builds, args)
    admitted = [cell for cell in cells if cell["not_admitted"] is None]
    print(f"builds: {len(builds)}")
    for build in builds:
        print(f"  {build}: --features {','.join(features_for(build)[len(BASE_FEATURES):])}")
    print(f"cells: {len(cells)} ({len(admitted)} admitted, {len(cells) - len(admitted)} not admitted)")
    reasons: dict[str, int] = {}
    for cell in cells:
        if cell["not_admitted"]:
            reasons[cell["not_admitted"]] = reasons.get(cell["not_admitted"], 0) + 1
    for reason, count in reasons.items():
        print(f"  not admitted ({count}): {reason}")
    if args.list:
        for cell in cells:
            print(("  NA " if cell["not_admitted"] else "     ") + cell["cell"])
    return 0


# ---------------------------------------------------------------- build


def _md5(path: Path) -> str:
    digest = hashlib.md5()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _git_revision(tree: Path) -> str:
    stamp = tree / "MATRIX_REVISION"
    if stamp.exists():
        return stamp.read_text().strip()
    try:
        return subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=tree, check=True, capture_output=True, text=True
        ).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def command_build(args: argparse.Namespace) -> int:
    bin_dir = args.bin_dir.resolve()
    bin_dir.mkdir(parents=True, exist_ok=True)
    manifest_path = bin_dir / "builds.json"
    manifest = json.loads(manifest_path.read_text()) if manifest_path.exists() else {}
    revision = _git_revision(args.tree)
    failed = []
    for build in select_builds(args):
        target = bin_dir / f"mx-{build}"
        if target.exists() and not args.rebuild and manifest.get(build, {}).get("revision") == revision:
            print(f"{build}: up to date", flush=True)
            continue
        command = [
            *args.build_prefix.split(),
            "cargo", "test", "--release", "-j", str(args.jobs), "-p", "wasmtime", "--lib",
            "--no-default-features", "--features", ",".join(features_for(build)),
            "--no-run", "--message-format", "json",
        ]
        started = time.time()
        log = bin_dir / f"build-{build}.log"
        with log.open("w") as stderr:
            completed = subprocess.run(
                command, cwd=args.tree, env={**os.environ, "CARGO_TARGET_DIR": str(args.target_dir)},
                stdout=subprocess.PIPE, stderr=stderr, text=True,
            )
        executable = None
        for line in completed.stdout.splitlines():
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            if (
                message.get("reason") == "compiler-artifact"
                and message.get("executable")
                and message["target"]["name"] == "wasmtime"
            ):
                executable = message["executable"]
        elapsed = time.time() - started
        if completed.returncode != 0 or executable is None:
            print(f"{build}: BUILD FAILED rc={completed.returncode} ({elapsed:.0f}s), see {log}", flush=True)
            manifest[build] = {"revision": revision, "status": "build-failed", "log": str(log)}
            failed.append(build)
        else:
            shutil.copy2(executable, target)
            # The per-build test binary is the largest artifact; the shared
            # dependency artifacts stay for the next build and go with the
            # target dir at the end (`--clean-target`).
            os.unlink(executable)
            manifest[build] = {
                "revision": revision,
                "status": "ok",
                "md5": _md5(target),
                "features": features_for(build),
                "build_seconds": round(elapsed, 1),
            }
            print(f"{build}: ok ({elapsed:.0f}s) md5 {manifest[build]['md5']}", flush=True)
        manifest_path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    if args.clean_target:
        shutil.rmtree(args.target_dir, ignore_errors=True)
    return 1 if failed else 0


# ---------------------------------------------------------------- run


def request_for(cell: dict[str, Any], args: argparse.Namespace, policy: str) -> dict[str, Any]:
    return {
        "schema_version": 3,
        "expected_policy": policy,
        "warmup_ms": args.warmup_ms,
        "measure_ms": args.measure_ms,
        "repetitions": 1,
        "backends": [args.backend],
        "workloads": [cell["workload"]],
        "workers": [cell["workers"]],
        "seed": args.seed,
        "gc_commit_interval": args.gc_commit_interval,
        "include_tfunc_control": False,
        "data_kinds": [cell["data_kind"]],
        "read_ratios": [cell["read_ratio"] if cell["read_ratio"] is not None else 0],
        "gc": cell["gc"],
    }


def driver_policy(cell: dict[str, Any]) -> str:
    return ("mvcc-" if cell["visibility"] == "mvcc" else "") + cell["cc"]


def _loadavg() -> float | None:
    try:
        return float(Path("/proc/loadavg").read_text().split()[0])
    except OSError:
        return None


def classify_failure(message: str) -> str:
    if "invariant violated" in message:
        return "invariant-failed"
    if "watchdog" in message:
        return "timeout"
    if "not admitted" in message:
        return "not-admitted"
    return "error"


def run_one(cell: dict[str, Any], rep: int, args: argparse.Namespace, manifest: dict[str, Any], scratch: Path) -> dict[str, Any]:
    build = manifest.get(cell["build"], {})
    binary = args.bin_dir / f"mx-{cell['build']}"
    result: dict[str, Any] = {
        "record_type": "result",
        **{key: cell[key] for key in ("cell", "build", "visibility", "addressing", "logging", "cc", "data_kind", "workload", "read_ratio", "gc", "workers")},
        "rep": rep,
        "build_revision": build.get("revision"),
        "binary_md5": build.get("md5"),
        "backend": args.backend,
        "warmup_ms": args.warmup_ms,
        "measure_ms": args.measure_ms,
        "invariant_checks": INVARIANTS[(cell["data_kind"], cell["workload"])],
        "loadavg_before": _loadavg(),
    }
    if build.get("status") != "ok" or not binary.exists():
        result.update(status="build-missing", invariant="not-run", error=f"no binary for {cell['build']} ({build.get('status', 'not built')})")
        return result
    request = scratch / f"request-{os.getpid()}.json"
    output = scratch / f"output-{os.getpid()}.jsonl"
    output.unlink(missing_ok=True)
    request.write_text(json.dumps(request_for(cell, args, driver_policy(cell))))
    environment = {
        **os.environ,
        "WASMTIME_TRANSACTION_BENCH_REQUEST": str(request),
        "WASMTIME_TRANSACTION_BENCH_OUTPUT": str(output),
    }
    if args.pmem_dir:
        environment["WASMTIME_TRANSACTION_BENCH_PMEM_DIR"] = str(args.pmem_dir)
    if args.pmem_log_blocks:
        environment["WASMTIME_TRANSACTION_BENCH_PMEM_LOG_BLOCKS"] = str(args.pmem_log_blocks)
    command = [*args.exec_prefix.split(), str(binary), "transaction_cc_benchmark_driver", "--ignored", "--nocapture", "--test-threads=1"]
    timeout = args.cell_timeout or (3 * (args.warmup_ms + args.measure_ms) / 1000 + 120)
    started = time.time()
    stderr_tail = ""
    try:
        completed = subprocess.run(command, env=environment, capture_output=True, text=True, timeout=timeout)
        returncode: int | None = completed.returncode
        stderr_tail = (completed.stdout + completed.stderr)[-3000:]
    except subprocess.TimeoutExpired as expired:
        returncode = None
        stderr_tail = str(expired.stdout or "")[-3000:]
    result["wall_seconds"] = round(time.time() - started, 2)
    records = []
    if output.exists():
        for line in output.read_text().splitlines():
            try:
                records.append(json.loads(line))
            except json.JSONDecodeError:
                pass
    cell_record = next((r for r in records if r.get("record_type") == "cell"), None)
    skipped = next((r for r in records if r.get("record_type") == "skipped_cell"), None)
    failure = next((r for r in records if r.get("record_type") == "failure"), None)
    if returncode is None:
        result.update(status="timeout", invariant="not-run", error=f"driver process exceeded {timeout:.0f}s and was killed")
    elif cell_record is not None and returncode == 0:
        metrics = cell_record["metrics"]
        counts = metrics["counts"]
        result.update(
            status="ok",
            invariant="pass",
            commits_per_s=metrics["committed_operations_per_second"],
            attempts_per_s=metrics["attempts_per_second"],
            p50_ns=metrics["p50_ns"],
            p95_ns=metrics["p95_ns"],
            p99_ns=metrics["p99_ns"],
            committed=counts["committed_operations"],
            aborts=counts["conflict_aborts"],
            abort_rate=(counts["conflict_aborts"] / counts["attempts"]) if counts["attempts"] else 0.0,
            effective_elapsed_ns=metrics["effective_elapsed_ns"],
            gc_calls=metrics["gc"]["barriers"],
            gc_total_ns=metrics["gc"]["total_ns"],
            gc_max_pause_ns=metrics["gc"]["max_pause_ns"],
            gc_policy_mode=metrics["gc"]["policy_mode"],
            versions=metrics["versions"],
            fairness=metrics["fairness"],
            anomalous_conflict=metrics["anomalous_conflict"],
            compiled_spec={k: cell_record["spec"][k] for k in ("policy", "visibility_mode", "concurrency_control", "logging_scheme", "addressing")},
        )
        # The binary must be the build the cell names.
        expected = (cell["logging"], cell["addressing"], "mvcc" if cell["visibility"] == "mvcc" else "single-version", cell["cc"])
        actual = (
            result["compiled_spec"]["logging_scheme"].lower(),
            result["compiled_spec"]["addressing"],
            result["compiled_spec"]["visibility_mode"],
            result["compiled_spec"]["concurrency_control"],
        )
        if expected != actual:
            result.update(status="error", invariant="not-run", error=f"binary reports {actual}, cell expects {expected}")
    elif skipped is not None:
        result.update(status="not-admitted", invariant="not-run", error=skipped.get("reason"))
    else:
        message = failure.get("message") if failure else f"driver exited {returncode} without a cell record: {stderr_tail}"
        status = classify_failure(message)
        result.update(
            status=status,
            invariant="fail" if status == "invariant-failed" else "not-run",
            error=message,
            failure_phase=failure.get("phase") if failure else None,
        )
    if result["status"] != "ok":
        result["output_tail"] = stderr_tail
    return result


def command_run(args: argparse.Namespace) -> int:
    args.bin_dir = args.bin_dir.resolve()
    manifest_path = args.bin_dir / "builds.json"
    manifest = json.loads(manifest_path.read_text()) if manifest_path.exists() else {}
    cells = cells_for(select_builds(args), args)
    args.results.parent.mkdir(parents=True, exist_ok=True)
    if args.pmem_dir:
        args.pmem_dir.mkdir(parents=True, exist_ok=True)
    scratch = Path(tempfile.mkdtemp(prefix="mx-run-"))
    failures = 0
    try:
        with args.results.open("a") as results:
            def emit(record: dict[str, Any]) -> None:
                results.write(json.dumps(record, sort_keys=True) + "\n")
                results.flush()
                os.fsync(results.fileno())

            emit({
                "record_type": "run_start",
                "time": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
                "argv": sys.argv,
                "host": os.uname().nodename,
                "cells": len(cells),
                "repetitions": args.repetitions,
                "rep_offset": args.rep_offset,
            })
            for cell in cells:
                if cell["not_admitted"]:
                    emit({
                        "record_type": "result",
                        **{k: cell[k] for k in ("cell", "build", "visibility", "addressing", "logging", "cc", "data_kind", "workload", "read_ratio", "gc", "workers")},
                        "rep": None,
                        "status": "not-admitted",
                        "invariant": "not-run",
                        "error": cell["not_admitted"],
                    })
            runnable = [cell for cell in cells if not cell["not_admitted"]]
            for rep in range(args.rep_offset, args.rep_offset + args.repetitions):
                # Rotated, seeded order per repetition: slow drift of the
                # machine then spreads over cells instead of biasing one.
                order = list(runnable)
                random.Random(args.seed + rep).shuffle(order)
                for index, cell in enumerate(order):
                    record = run_one(cell, rep, args, manifest, scratch)
                    emit(record)
                    if record["status"] != "ok":
                        failures += 1
                    print(
                        f"[rep {rep} {index + 1}/{len(order)}] {cell['cell']}: {record['status']}"
                        + (f" {record['commits_per_s']:.0f}/s" if record["status"] == "ok" else f" {str(record.get('error'))[:200]}"),
                        flush=True,
                    )
            emit({"record_type": "run_end", "time": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "failures": failures})
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
        if args.pmem_dir and args.remove_pmem_dir:
            shutil.rmtree(args.pmem_dir, ignore_errors=True)
    return 1 if failures else 0


# ---------------------------------------------------------------- report


def bootstrap_ci(samples: Sequence[float], statistic=statistics.median, resamples: int = 4000, seed: int = 7) -> tuple[float | None, float | None]:
    """Percentile bootstrap 95 % interval of `statistic` over `samples`."""
    if len(samples) < 2:
        return (None, None)
    rng = random.Random(seed)
    values = sorted(
        statistic([samples[rng.randrange(len(samples))] for _ in samples]) for _ in range(resamples)
    )
    return (values[int(0.025 * resamples)], values[int(0.975 * resamples) - 1])


def paired_ratio_ci(numerator: dict[int, float], denominator: dict[int, float], resamples: int = 4000, seed: int = 11):
    """Ratio of medians over the repetitions both cells share, with a paired
    bootstrap: one resample draws repetition indices and takes both cells'
    values of those repetitions, so drift common to a repetition cancels."""
    reps = sorted(set(numerator) & set(denominator))
    if not reps:
        return None, (None, None)
    point = statistics.median(numerator[r] for r in reps) / statistics.median(denominator[r] for r in reps)
    if len(reps) < 2:
        return point, (None, None)
    rng = random.Random(seed)
    values = []
    for _ in range(resamples):
        drawn = [reps[rng.randrange(len(reps))] for _ in reps]
        denom = statistics.median(denominator[r] for r in drawn)
        if denom > 0:
            values.append(statistics.median(numerator[r] for r in drawn) / denom)
    values.sort()
    if not values:
        return point, (None, None)
    return point, (values[int(0.025 * len(values))], values[max(int(0.975 * len(values)) - 1, 0)])


def _fmt_rate(value: float | None) -> str:
    if value is None:
        return "-"
    if value >= 1e6:
        return f"{value / 1e6:.2f}M"
    if value >= 1e3:
        return f"{value / 1e3:.1f}k"
    return f"{value:.0f}"


def _fmt_ci(point, interval, fmt) -> str:
    if point is None:
        return "-"
    low, high = interval
    if low is None:
        return fmt(point)
    return f"{fmt(point)} [{fmt(low)}, {fmt(high)}]"


def command_report(args: argparse.Namespace) -> int:
    records = []
    for path in args.results:
        for line in Path(path).read_text().splitlines():
            if line.strip():
                record = json.loads(line)
                if record.get("record_type") == "result":
                    records.append(record)
    out: list[str] = []
    statuses: dict[str, int] = {}
    for record in records:
        statuses[record["status"]] = statuses.get(record["status"], 0) + 1
    out.append("# Comparison matrix results\n")
    out.append(f"Results: {', '.join(str(p) for p in args.results)}; {len(records)} result lines.\n")
    out.append("| status | lines |\n|---|---|")
    for status, count in sorted(statuses.items()):
        out.append(f"| {status} | {count} |")
    out.append("")
    revisions = sorted({(r.get("build"), r.get("build_revision"), r.get("binary_md5")) for r in records if r.get("binary_md5")})
    bad = [r for r in records if r["status"] not in ("ok", "not-admitted")]
    if bad:
        out.append("## Cells that did not pass\n")
        out.append("| cell | rep | status | invariant | error |\n|---|---|---|---|---|")
        for record in bad:
            error = str(record.get("error", "")).replace("|", "\\|").replace("\n", " ")[:300]
            out.append(f"| {record['cell']} | {record['rep']} | {record['status']} | {record.get('invariant')} | {error} |")
        out.append("")
    not_admitted = sorted({(r["cell"], r.get("error")) for r in records if r["status"] == "not-admitted"})
    if not_admitted:
        reasons: dict[str, int] = {}
        for _, reason in not_admitted:
            reasons[reason] = reasons.get(reason, 0) + 1
        out.append("## Not admitted\n")
        for reason, count in reasons.items():
            out.append(f"- {count} cells: {reason}")
        out.append("")

    ok = [r for r in records if r["status"] == "ok"]
    groups: dict[tuple, list[dict[str, Any]]] = {}
    for record in ok:
        key = (record["data_kind"], record["workload"], record["read_ratio"], record["gc"])
        groups.setdefault(key, []).append(record)
    for (data_kind, workload, ratio, gc), group in sorted(groups.items(), key=lambda item: tuple(str(x) for x in item[0])):
        workers = sorted({r["workers"] for r in group})
        ratio_label = "" if ratio is None else f", {ratio} % reads"
        out.append(f"## {data_kind} / {workload}{ratio_label} / GC {'on' if gc else 'off'}\n")
        out.append(f"Checks: {INVARIANTS[(data_kind, workload)]}.\n")
        by_build: dict[str, dict[int, dict[int, dict[str, Any]]]] = {}
        for record in group:
            by_build.setdefault(record["build"], {}).setdefault(record["workers"], {})[record["rep"]] = record
        header = "| build | " + " | ".join(f"{w} w commits/s" for w in workers) + " | " + " | ".join(f"x{w}/1" for w in workers if w != 1) + " | aborts % | p50 / p99 µs (max w) |"
        out.append(header)
        out.append("|" + "---|" * (header.count("|") - 1))
        for build in sorted(by_build):
            cells = by_build[build]
            row = [build]
            for w in workers:
                reps = cells.get(w, {})
                values = [r["commits_per_s"] for r in reps.values()]
                if values:
                    row.append(_fmt_ci(statistics.median(values), bootstrap_ci(values), _fmt_rate))
                else:
                    row.append("-")
            for w in workers:
                if w == 1:
                    continue
                if 1 in cells and w in cells:
                    point, interval = paired_ratio_ci(
                        {rep: r["commits_per_s"] for rep, r in cells[w].items()},
                        {rep: r["commits_per_s"] for rep, r in cells[1].items()},
                    )
                    row.append(_fmt_ci(point, interval, lambda v: f"{v:.2f}"))
                else:
                    row.append("-")
            all_reps = [r for reps in cells.values() for r in reps.values()]
            attempts = sum(r["committed"] + r["aborts"] for r in all_reps)
            row.append(f"{100 * sum(r['aborts'] for r in all_reps) / attempts:.1f}" if attempts else "-")
            top = cells[max(cells)]
            p50 = statistics.median(r["p50_ns"] for r in top.values() if r["p50_ns"] is not None) / 1e3 if any(r["p50_ns"] for r in top.values()) else None
            p99 = statistics.median(r["p99_ns"] for r in top.values() if r["p99_ns"] is not None) / 1e3 if any(r["p99_ns"] for r in top.values()) else None
            row.append(f"{p50:.1f} / {p99:.1f}" if p50 is not None and p99 is not None else "-")
            out.append("| " + " | ".join(row) + " |")
        out.append("")
        # Paired scheme comparison: Undo and Redo against Zero, same cell
        # otherwise.
        comparisons = []
        for build in sorted(by_build):
            axes = parse_build_name(build)
            if axes["logging"] == "zero":
                continue
            zero = build_name(axes["visibility"], axes["addressing"], "zero", axes["cc"])
            if zero not in by_build:
                continue
            for w in workers:
                if w in by_build[build] and w in by_build[zero]:
                    point, interval = paired_ratio_ci(
                        {rep: r["commits_per_s"] for rep, r in by_build[build][w].items()},
                        {rep: r["commits_per_s"] for rep, r in by_build[zero][w].items()},
                    )
                    comparisons.append((build, w, point, interval))
        if comparisons:
            out.append("Throughput relative to Zero (same visibility, addressing, CC; paired by repetition):\n")
            out.append("| build | workers | vs Zero |\n|---|---|---|")
            for build, w, point, interval in comparisons:
                out.append(f"| {build} | {w} | {_fmt_ci(point, interval, lambda v: f'{v:.2f}x')} |")
            out.append("")
    if revisions:
        out.append("## Binaries\n")
        out.append("| build | revision | md5 |\n|---|---|---|")
        for build, revision, md5 in revisions:
            out.append(f"| {build} | {str(revision)[:12]} | {md5} |")
        out.append("")
    walls = [r["wall_seconds"] for r in records if "wall_seconds" in r]
    if walls:
        out.append(f"Driver process wall time per run: mean {statistics.mean(walls):.2f} s, median {statistics.median(walls):.2f} s, max {max(walls):.2f} s over {len(walls)} runs.\n")
    text = "\n".join(out) + "\n"
    if args.output:
        args.output.write_text(text)
    else:
        sys.stdout.write(text)
    return 0


def command_estimate(args: argparse.Namespace) -> int:
    """Wall-time estimate of a selection from measured per-run wall times."""
    walls = []
    for path in args.results:
        for line in Path(path).read_text().splitlines():
            record = json.loads(line)
            if record.get("record_type") == "result" and "wall_seconds" in record:
                walls.append(record["wall_seconds"] - (record["warmup_ms"] + record["measure_ms"]) / 1000)
    overhead = statistics.median(walls) if walls else 3.0
    cells = [c for c in cells_for(select_builds(args), args) if not c["not_admitted"]]
    per_run = overhead + (args.warmup_ms + args.measure_ms) / 1000
    total = per_run * len(cells) * args.repetitions
    print(f"{len(cells)} admitted cells x {args.repetitions} reps x {per_run:.1f} s "
          f"(measured setup overhead {overhead:.1f} s + {args.warmup_ms + args.measure_ms} ms) = {total / 3600:.1f} h")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)

    plan = sub.add_parser("plan")
    add_selection(plan)
    plan.add_argument("--list", action="store_true")
    plan.set_defaults(run=command_plan)

    build = sub.add_parser("build")
    add_selection(build)
    build.add_argument("--tree", type=Path, default=REPOSITORY_ROOT)
    build.add_argument("--target-dir", type=Path, required=True)
    build.add_argument("--bin-dir", type=Path, required=True)
    build.add_argument("--jobs", type=int, default=24)
    build.add_argument("--build-prefix", default="numactl --cpunodebind=1 --membind=1 nice -n 10")
    build.add_argument("--rebuild", action="store_true")
    build.add_argument("--clean-target", action="store_true", help="remove the target dir after the last build")
    build.set_defaults(run=command_build)

    run = sub.add_parser("run")
    add_selection(run)
    run.add_argument("--bin-dir", type=Path, required=True)
    run.add_argument("--results", type=Path, required=True)
    run.add_argument("--backend", default="optane-pmem", choices=("optane-pmem", "file-backed"))
    run.add_argument("--pmem-dir", type=Path)
    run.add_argument("--remove-pmem-dir", action="store_true")
    run.add_argument("--pmem-log-blocks", type=int)
    run.add_argument("--warmup-ms", type=int, default=1000)
    run.add_argument("--measure-ms", type=int, default=5000)
    run.add_argument("--repetitions", type=int, default=5)
    run.add_argument("--rep-offset", type=int, default=0, help="first repetition index (to split reps over batches)")
    run.add_argument("--seed", type=lambda v: int(v, 0), default=0x5EED5EEDD15CA11E)
    run.add_argument("--gc-commit-interval", type=int, default=4096)
    run.add_argument("--cell-timeout", type=float)
    run.add_argument("--exec-prefix", default="numactl --cpunodebind=0 --membind=0")
    run.set_defaults(run=command_run)

    report = sub.add_parser("report")
    report.add_argument("results", type=Path, nargs="+")
    report.add_argument("--output", type=Path)
    report.set_defaults(run=command_report)

    estimate = sub.add_parser("estimate")
    add_selection(estimate)
    estimate.add_argument("results", type=Path, nargs="+")
    estimate.add_argument("--warmup-ms", type=int, default=1000)
    estimate.add_argument("--measure-ms", type=int, default=5000)
    estimate.add_argument("--repetitions", type=int, default=5)
    estimate.set_defaults(run=command_estimate)

    args = parser.parse_args(argv)
    return args.run(args)


if __name__ == "__main__":
    raise SystemExit(main())
