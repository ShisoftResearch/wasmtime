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
import math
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


ALL_WORKLOADS = sorted({w for ws in WORKLOADS.values() for w in ws})

# The selection axes and their defaults (the whole grid). The command line
# leaves an axis at None when it is not given, so a named plan can supply
# its own values and an explicit option narrows them.
SELECTION_DEFAULTS: dict[str, list[Any]] = {
    "visibility": list(VISIBILITY),
    "addressing": list(ADDRESSING),
    "logging": list(LOGGING),
    "cc": list(CC),
    "data_kinds": list(DATA_KINDS),
    "workloads": ALL_WORKLOADS,
    "read_ratios": list(DEFAULT_READ_RATIOS),
    "gc": ["off", "on"],
    "workers": list(DEFAULT_WORKERS),
}
DEFAULT_WARMUP_MS = 1000
DEFAULT_MEASURE_MS = 5000
DEFAULT_REPETITIONS = 5

# The default concurrency-control policy: the crate's default features
# select `transaction-cc-lockbased` (crates/wasmtime/Cargo.toml).
DEFAULT_CC = "lockbased"

# Named run plans. A part is one designed comparison: a selection (any axis
# it does not name keeps the whole-grid default) plus its run parameters.
# Cell ids of a plan run are prefixed with the part name, so a cell measured
# by two parts with different durations stays two cells.
PLAN_PARTS: dict[str, dict[str, Any]] = {
    "A": {
        "title": f"core: logging x addressing x visibility at the default CC ({DEFAULT_CC})",
        "cc": [DEFAULT_CC],
        "data_kinds": ["object", "linear-memory"],
        "workloads": ["disjoint-writes"],
        "read_ratios": [0, 95],
        "gc": ["off"],
        "workers": [1, 2, 4, 8, 16],
        "warmup_ms": 1000,
        "measure_ms": 5000,
        "repetitions": 5,
    },
    "B": {
        "title": "CC slice: 4 policies x logging x visibility, table addressing, contended object workloads",
        "addressing": ["table"],
        "data_kinds": ["object"],
        "workloads": ["hot-key", "bank", "write-skew"],
        "read_ratios": [0],
        "gc": ["off"],
        "workers": [1, 4, 16],
        "warmup_ms": 1000,
        "measure_ms": 5000,
        "repetitions": 5,
    },
    "C": {
        "title": "offset contention check: 4 policies x logging, single-version, offset addressing, hot key",
        "visibility": ["sv"],
        "addressing": ["offset"],
        "data_kinds": ["object"],
        "workloads": ["hot-key"],
        "read_ratios": [0],
        "gc": ["off"],
        "workers": [4, 16],
        "warmup_ms": 1000,
        "measure_ms": 5000,
        "repetitions": 5,
    },
    "D": {
        "title": f"GC slice: the core builds ({DEFAULT_CC}), object disjoint writes, 1 worker, GC on vs off",
        "cc": [DEFAULT_CC],
        "data_kinds": ["object"],
        "workloads": ["disjoint-writes"],
        "read_ratios": [0],
        "gc": ["off", "on"],
        "workers": [1],
        # About 40k commits/s at 1 worker and one GC per 4096 write commits
        # (smoke, 2026-11-28): 10 s gives tens of GC calls even for Zero's
        # slower GC-on cells (about 11k/s).
        "warmup_ms": 1000,
        "measure_ms": 10000,
        "repetitions": 5,
    },
}
PLANS: dict[str, tuple[str, ...]] = {
    # Approved 2026-11-28 for the real matrix (after the offset-gate and
    # MVCC redo-drain branches merge).
    "reduced": ("A", "B", "C", "D"),
    **{name: (name,) for name in PLAN_PARTS},
}


def plan_parts(names: Sequence[str]) -> list[str]:
    parts: list[str] = []
    for name in names:
        if name not in PLANS:
            raise SystemExit(f"unknown plan {name!r}; expected one of {sorted(PLANS)}")
        parts.extend(part for part in PLANS[name] if part not in parts)
    return parts


def add_selection(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--plan", type=_comma(), default=None, help=f"named run plan(s): {', '.join(sorted(PLANS))}")
    parser.add_argument("--visibility", type=_comma(allowed=VISIBILITY), default=None)
    parser.add_argument("--addressing", type=_comma(allowed=ADDRESSING), default=None)
    parser.add_argument("--logging", type=_comma(allowed=LOGGING), default=None)
    parser.add_argument("--cc", type=_comma(allowed=CC), default=None)
    parser.add_argument("--builds", type=_comma(), default=None, help="explicit build names")
    parser.add_argument("--data-kinds", type=_comma(allowed=DATA_KINDS), default=None)
    parser.add_argument("--workloads", type=_comma(allowed=ALL_WORKLOADS), default=None)
    parser.add_argument("--read-ratios", type=_comma(int), default=None)
    parser.add_argument("--gc", type=_comma(allowed=("off", "on")), default=None)
    parser.add_argument("--workers", type=_comma(int), default=None)


def effective_selection(args: argparse.Namespace, part: dict[str, Any] | None = None) -> argparse.Namespace:
    """The selection of one plan part (or of the whole grid without a plan),
    narrowed by every axis given explicitly on the command line."""
    values: dict[str, Any] = {}
    for axis, default in SELECTION_DEFAULTS.items():
        chosen = list(part[axis]) if part is not None and axis in part else list(default)
        explicit = getattr(args, axis, None)
        if explicit is not None:
            chosen = [value for value in chosen if value in explicit] if part is not None else list(explicit)
        values[axis] = chosen
    values["builds"] = getattr(args, "builds", None)
    return argparse.Namespace(**values)


def selected_cells(args: argparse.Namespace) -> list[dict[str, Any]]:
    """Every selected cell with its run parameters (`params`) and plan part.

    Without `--plan` this is the selection over the whole grid with the
    command-line run parameters. With a plan, each part contributes its
    cells and its own warmup, measurement and repetition count; explicit
    `--warmup-ms`/`--measure-ms` override the parts' (for a functional check
    of a plan at a tiny size)."""
    names = plan_parts(args.plan) if getattr(args, "plan", None) else [None]
    cells: list[dict[str, Any]] = []
    for name in names:
        part = PLAN_PARTS[name] if name else None

        def pick(key: str, fallback: int) -> int:
            explicit = getattr(args, key, None)
            if explicit is not None:
                return explicit
            return part.get(key, fallback) if part else fallback

        params = {
            "warmup_ms": pick("warmup_ms", DEFAULT_WARMUP_MS),
            "measure_ms": pick("measure_ms", DEFAULT_MEASURE_MS),
            # A part's total repetitions; None = as many as the run asks for.
            "repetitions": part.get("repetitions", DEFAULT_REPETITIONS) if part else None,
        }
        selection = effective_selection(args, part)
        for cell in cells_for(select_builds(selection), selection):
            cell["plan_part"] = name
            cell["params"] = params
            if name:
                cell["cell"] = f"{name}:{cell['cell']}"
            cells.append(cell)
    return cells


def selected_builds(cells: Sequence[dict[str, Any]]) -> list[str]:
    wanted = {cell["build"] for cell in cells}
    return [build for build in all_builds() if build in wanted]


# ---------------------------------------------------------------- plan


def command_plan(args: argparse.Namespace) -> int:
    cells = selected_cells(args)
    builds = selected_builds(cells)
    admitted = [cell for cell in cells if cell["not_admitted"] is None]
    if getattr(args, "plan", None):
        for name in plan_parts(args.plan):
            part_cells = [c for c in admitted if c["plan_part"] == name]
            params = part_cells[0]["params"] if part_cells else {}
            print(
                f"part {name}: {PLAN_PARTS[name]['title']}: {len({c['build'] for c in part_cells})} builds, "
                f"{len(part_cells)} admitted cells x {params.get('repetitions')} reps = "
                f"{len(part_cells) * (params.get('repetitions') or 0)} runs of "
                f"{params.get('warmup_ms')} + {params.get('measure_ms')} ms"
            )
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
    for build in selected_builds(selected_cells(args)):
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
        "warmup_ms": cell["params"]["warmup_ms"],
        "measure_ms": cell["params"]["measure_ms"],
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
    if "out of contiguous chunks" in message:
        # The cell's fixed log ran out of space (no GC in the window, or GC
        # too late for the scheme's log use): a capacity result, recorded
        # apart from other errors.
        return "log-exhausted"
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
        "plan_part": cell.get("plan_part"),
        "build_revision": build.get("revision"),
        "binary_md5": build.get("md5"),
        "backend": args.backend,
        "warmup_ms": cell["params"]["warmup_ms"],
        "measure_ms": cell["params"]["measure_ms"],
        # None = the driver's default log size (the size of a real run).
        "pmem_log_blocks": args.pmem_log_blocks,
        "gc_commit_interval": args.gc_commit_interval,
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
    timeout = args.cell_timeout or (3 * (cell["params"]["warmup_ms"] + cell["params"]["measure_ms"]) / 1000 + 120)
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
            # Commit-time image-log retirement over the window (Undo/Redo
            # builds; None without a home version store or counter).
            image_log_retirement={
                name: ((metrics.get("in_place") or {}).get("totals") or {}).get(name)
                for name in (
                    "image_log_blocks_retired",
                    "image_log_blocks_held_by_install_group",
                    "image_log_retirements_put_off_region_wide",
                )
            },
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
    cells = selected_cells(args)
    # Repetition indices this invocation runs; a plan part runs only the
    # indices below its own repetition count.
    repetitions = args.repetitions if args.repetitions is not None else max(
        (cell["params"]["repetitions"] or DEFAULT_REPETITIONS for cell in cells), default=DEFAULT_REPETITIONS
    )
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
                "plan": args.plan,
                "repetitions": repetitions,
                "rep_offset": args.rep_offset,
            })
            for cell in cells:
                if cell["not_admitted"]:
                    emit({
                        "record_type": "result",
                        **{k: cell[k] for k in ("cell", "build", "visibility", "addressing", "logging", "cc", "data_kind", "workload", "read_ratio", "gc", "workers")},
                        "plan_part": cell.get("plan_part"),
                        "rep": None,
                        "status": "not-admitted",
                        "invariant": "not-run",
                        "error": cell["not_admitted"],
                    })
            runnable = [cell for cell in cells if not cell["not_admitted"]]
            for rep in range(args.rep_offset, args.rep_offset + repetitions):
                # Rotated, seeded order per repetition: slow drift of the
                # machine then spreads over cells instead of biasing one.
                order = [
                    cell for cell in runnable
                    if cell["params"]["repetitions"] is None or rep < cell["params"]["repetitions"]
                ]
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


# ---------------------------------------------------------------- best


def group_records(records: Iterable[dict[str, Any]]) -> dict[tuple, list[dict[str, Any]]]:
    """Result lines grouped by workload: (plan part, data kind, workload,
    read ratio, GC). The plan part keeps cells of different durations apart."""
    groups: dict[tuple, list[dict[str, Any]]] = {}
    for record in records:
        key = (record.get("plan_part"), record["data_kind"], record["workload"], record["read_ratio"], record["gc"])
        groups.setdefault(key, []).append(record)
    return groups


def group_label(key: tuple) -> str:
    part, data_kind, workload, ratio, gc = key
    ratio_label = "" if ratio is None else f", {ratio} % reads"
    prefix = f"part {part}: " if part else ""
    return f"{prefix}{data_kind} / {workload}{ratio_label} / GC {'on' if gc else 'off'}"


def _overlaps(a: tuple, b: tuple) -> bool:
    return a[0] <= b[1] and b[0] <= a[1]


def rank_with_ties(values: dict[str, dict[int, float]], higher_is_better: bool = True) -> list[dict[str, Any]]:
    """Rank combinations by the median over repetitions, with a 95 %
    bootstrap interval of each median. Two combinations are tied when their
    intervals overlap (a combination with one repetition has the point as
    its interval). Rows are best first; `ties` lists the ranks tied with it."""
    rows = []
    for build, reps in values.items():
        samples = list(reps.values())
        if not samples:
            continue
        median = statistics.median(samples)
        low, high = bootstrap_ci(samples)
        interval = (median, median) if low is None else (low, high)
        rows.append({"build": build, "median": median, "ci": (low, high), "interval": interval, "n": len(samples)})
    rows.sort(key=lambda row: (-row["median"] if higher_is_better else row["median"], row["build"]))
    for rank, row in enumerate(rows, start=1):
        row["rank"] = rank
    for row in rows:
        row["ties"] = [other["rank"] for other in rows if other is not row and _overlaps(row["interval"], other["interval"])]
    return rows


def rank_scaling(cells: dict[str, dict[int, dict[int, float]]], low_workers: int, high_workers: int) -> list[dict[str, Any]]:
    """Rank by the paired ratio of medians high/low workers (see paired_ratio_ci)."""
    rows = []
    for build, by_workers in cells.items():
        if low_workers in by_workers and high_workers in by_workers:
            point, (low, high) = paired_ratio_ci(by_workers[high_workers], by_workers[low_workers])
            if point is None:
                continue
            interval = (point, point) if low is None else (low, high)
            rows.append({"build": build, "median": point, "ci": (low, high), "interval": interval})
    rows.sort(key=lambda row: (-row["median"], row["build"]))
    for rank, row in enumerate(rows, start=1):
        row["rank"] = rank
    for row in rows:
        row["ties"] = [other["rank"] for other in rows if other is not row and _overlaps(row["interval"], other["interval"])]
    return rows


def overall_scores(workloads: dict[Any, dict[str, dict[int, float]]], resamples: int = 2000, seed: int = 13) -> dict[str, Any]:
    """The overall scoring rule.

    For each workload, a combination's throughput (median over repetitions)
    is divided by the best combination's on that workload; the score is the
    geometric mean of those ratios over the workloads. Only combinations
    measured on every workload are scored, and the best is taken among them.
    The interval comes from a bootstrap that resamples each workload's
    repetition indices (paired: one draw serves every combination of that
    workload) and recomputes medians, normalisation and mean. #1 is
    separated from #2 when the 95 % interval of score(#1)/score(#2) over the
    same resamples lies above 1."""
    if not workloads:
        return {"rows": [], "workloads": 0, "excluded": []}
    candidates = set.intersection(*(set(builds) for builds in workloads.values()))
    candidates = {b for b in candidates if all(workloads[w][b] for w in workloads)}
    excluded = sorted(set().union(*(set(builds) for builds in workloads.values())) - candidates)
    if not candidates:
        return {"rows": [], "workloads": len(workloads), "excluded": excluded}
    order = sorted(candidates)

    def score(draw) -> dict[str, float]:
        logs = {b: 0.0 for b in order}
        for w, builds in workloads.items():
            medians = {}
            for b in order:
                reps = builds[b]
                if draw is None:
                    values = list(reps.values())
                else:
                    values = [reps[r] for r in draw[w] if r in reps] or list(reps.values())
                medians[b] = statistics.median(values)
            best = max(medians.values())
            for b in order:
                # A combination that committed nothing scores 0 on that workload.
                logs[b] += math.log(medians[b] / best) if medians[b] > 0 and best > 0 else -math.inf
        return {b: math.exp(logs[b] / len(workloads)) for b in order}

    point = score(None)
    rng = random.Random(seed)
    union_reps = {w: sorted(set().union(*(set(builds[b]) for b in order))) for w, builds in workloads.items()}
    resampled = []
    if any(len(reps) > 1 for reps in union_reps.values()):
        for _ in range(resamples):
            draw = {w: [reps[rng.randrange(len(reps))] for _ in reps] for w, reps in union_reps.items()}
            resampled.append(score(draw))
    rows = []
    for b in order:
        if resampled:
            values = sorted(s[b] for s in resampled)
            ci = (values[int(0.025 * len(values))], values[int(0.975 * len(values)) - 1])
        else:
            ci = (None, None)
        rows.append({"build": b, "score": point[b], "ci": ci})
    rows.sort(key=lambda row: (-row["score"], row["build"]))
    for rank, row in enumerate(rows, start=1):
        row["rank"] = rank
    separation = None
    if len(rows) >= 2:
        first, second = rows[0]["build"], rows[1]["build"]
        ratio = point[first] / point[second] if point[second] > 0 else math.inf
        if resampled:
            ratios = sorted(s[first] / s[second] if s[second] > 0 else math.inf for s in resampled)
            ratio_ci = (ratios[int(0.025 * len(ratios))], ratios[int(0.975 * len(ratios)) - 1])
            top_share = sum(1 for s in resampled if max(s, key=lambda b: (s[b], b == first)) == first) / len(resampled)
        else:
            ratio_ci, top_share = (None, None), None
        separation = {
            "first": first,
            "second": second,
            "ratio": ratio,
            "ratio_ci": ratio_ci,
            "separated": ratio_ci[0] is not None and ratio_ci[0] > 1.0,
            "top_share": top_share,
        }
    return {"rows": rows, "workloads": len(workloads), "excluded": excluded, "separation": separation}


def _cells_by_build(group: Sequence[dict[str, Any]], field: str = "commits_per_s") -> dict[str, dict[int, dict[int, float]]]:
    cells: dict[str, dict[int, dict[int, float]]] = {}
    for record in group:
        value = record.get(field)
        if value is not None:
            cells.setdefault(record["build"], {}).setdefault(record["workers"], {})[record["rep"]] = value
    return cells


def _ties(row: dict[str, Any]) -> str:
    return "tied with " + ", ".join(f"#{rank}" for rank in row["ties"]) if row["ties"] else "separated"


def best_section(records: Sequence[dict[str, Any]]) -> list[str]:
    """Rankings per workload and the overall pick (scoring rule in
    `overall_scores`). Combinations with any failed run (status other than
    ok / not-admitted) on a workload are left out of that workload's ranks
    and out of the overall pick of its scope."""
    out: list[str] = []
    failed_by_group: dict[tuple, set[str]] = {}
    for key, group in group_records(records).items():
        failed_by_group[key] = {r["build"] for r in group if r["status"] not in ("ok", "not-admitted")}
    ok_groups = group_records(r for r in records if r["status"] == "ok")
    if not ok_groups:
        return out
    out.append("## Best combination\n")
    out.append(
        "Throughput is the median over repetitions with a 95 % bootstrap interval; two "
        "combinations are tied when their intervals overlap. A combination with a failed run "
        "on a workload is left out of that workload's ranks and of the overall pick.\n"
    )
    for key, group in sorted(ok_groups.items(), key=lambda item: tuple(str(x) for x in item[0])):
        failed = failed_by_group.get(key, set())
        cells = {b: c for b, c in _cells_by_build(group).items() if b not in failed}
        if not cells:
            continue
        workers = sorted({w for c in cells.values() for w in c})
        top = 16 if 16 in workers else workers[-1]
        out.append(f"### {group_label(key)}\n")
        if failed:
            out.append(f"Left out (failed runs): {', '.join(sorted(failed))}.\n")
        rows = rank_with_ties({b: c[top] for b, c in cells.items() if top in c})
        out.append(f"By {top}-worker throughput:\n")
        out.append("| rank | build | commits/s | ties |\n|---|---|---|---|")
        for row in rows:
            out.append(f"| {row['rank']} | {row['build']} | {_fmt_ci(row['median'], row['ci'], _fmt_rate)} | {_ties(row)} |")
        out.append("")
        if 1 in workers:
            latency = {b: c[1] for b, c in _cells_by_build([r for r in group if r["build"] not in failed], "p50_ns").items() if 1 in c}
            rows = rank_with_ties(latency, higher_is_better=False)
            if rows:
                out.append("By 1-worker p50 latency (lower is better):\n")
                out.append("| rank | build | p50 µs | ties |\n|---|---|---|---|")
                for row in rows:
                    out.append(f"| {row['rank']} | {row['build']} | {_fmt_ci(row['median'], row['ci'], lambda v: f'{v / 1e3:.2f}')} | {_ties(row)} |")
                out.append("")
            if top != 1:
                rows = rank_scaling(cells, 1, top)
                if rows:
                    out.append(f"By scaling 1 -> {top} workers (paired ratio of medians):\n")
                    out.append(f"| rank | build | x{top}/1 | ties |\n|---|---|---|---|")
                    for row in rows:
                        out.append(f"| {row['rank']} | {row['build']} | {_fmt_ci(row['median'], row['ci'], lambda v: f'{v:.2f}')} | {_ties(row)} |")
                    out.append("")
    # Overall pick: one scope per plan part (each part is one designed
    # comparison), GC-off workloads only.
    scopes: dict[Any, list[tuple]] = {}
    for key in ok_groups:
        if not key[4]:
            scopes.setdefault(key[0], []).append(key)
    for part, keys in sorted(scopes.items(), key=lambda item: str(item[0])):
        failed = set().union(*(failed_by_group.get(k, set()) for k in keys))
        workloads = {}
        for k in sorted(keys, key=lambda k: tuple(str(x) for x in k)):
            cells = {b: c for b, c in _cells_by_build(ok_groups[k]).items() if b not in failed}
            workers = sorted({w for c in cells.values() for w in c})
            if not workers:
                continue
            top = 16 if 16 in workers else workers[-1]
            workloads[group_label(k)] = {b: c[top] for b, c in cells.items() if top in c}
        result = overall_scores(workloads)
        if not result["rows"]:
            continue
        scope = f"part {part}" if part else "all results"
        out.append(f"### Overall pick ({scope}, GC off)\n")
        out.append(
            "Scoring rule: on each workload, a combination's 16-worker throughput (the largest "
            "worker count when 16 was not run) is divided by the best combination's; the score is "
            f"the geometric mean of those ratios over the {result['workloads']} workloads of this scope "
            "(1.0 = best everywhere). Interval: paired bootstrap over repetitions.\n"
        )
        if result["excluded"]:
            out.append(f"Not scored (missing a workload or with a failed run): {', '.join(result['excluded'])}.\n")
        if failed:
            out.append(f"Failed runs in this scope: {', '.join(sorted(failed))}.\n")
        out.append("| rank | build | score |\n|---|---|---|")
        for row in result["rows"][:5]:
            out.append(f"| {row['rank']} | {row['build']} | {_fmt_ci(row['score'], row['ci'], lambda v: f'{v:.3f}')} |")
        out.append("")
        separation = result["separation"]
        if separation:
            verdict = "is" if separation["separated"] else "is **not**"
            share = "" if separation["top_share"] is None else f"; #1 scores highest in {100 * separation['top_share']:.0f} % of resamples"
            out.append(
                f"#1 ({separation['first']}) {verdict} statistically separated from #2 ({separation['second']}): "
                f"score ratio {_fmt_ci(separation['ratio'], separation['ratio_ci'], lambda v: f'{v:.3f}')}{share}.\n"
            )
        out.append(
            "Caveats: (1) GC-off cells exclude Zero's deferred cost, the collection of superseded "
            "out-of-place versions; it is measured in the GC slice (part D: 1 worker, GC on vs off, "
            "table below). (2) Object cells with GC on and more than one worker are not admitted "
            "(durable persistent GC requires exactly one attached Store), so no multi-worker "
            "cell includes GC.\n"
        )
    out.extend(gc_section(ok_groups))
    return out


def gc_section(ok_groups: dict[tuple, list[dict[str, Any]]]) -> list[str]:
    """GC on vs off, paired by repetition, for every workload measured both ways."""
    out: list[str] = []
    for key, on in sorted(ok_groups.items(), key=lambda item: tuple(str(x) for x in item[0])):
        if not key[4]:
            continue
        off = ok_groups.get((*key[:4], False))
        if not off:
            continue
        on_cells, off_cells = _cells_by_build(on), _cells_by_build(off)
        out.append(f"### GC cost: {group_label(key[:4] + (True,))} vs off\n")
        out.append("| build | workers | GC off commits/s | GC on commits/s | on/off | GC calls | GC total ms | max pause ms |\n|---|---|---|---|---|---|---|---|")
        for build in sorted(on_cells):
            for w in sorted(on_cells[build]):
                if w not in off_cells.get(build, {}):
                    continue
                point, interval = paired_ratio_ci(on_cells[build][w], off_cells[build][w])
                runs = [r for r in on if r["build"] == build and r["workers"] == w]
                calls = statistics.median(r.get("gc_calls") or 0 for r in runs)
                total = statistics.median((r.get("gc_total_ns") or 0) for r in runs) / 1e6
                pause = statistics.median((r.get("gc_max_pause_ns") or 0) for r in runs) / 1e6
                out.append(
                    f"| {build} | {w} | {_fmt_rate(statistics.median(off_cells[build][w].values()))} | "
                    f"{_fmt_rate(statistics.median(on_cells[build][w].values()))} | "
                    f"{_fmt_ci(point, interval, lambda v: f'{v:.2f}')} | {calls:.0f} | {total:.1f} | {pause:.2f} |"
                )
        out.append("")
    return out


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
    groups = group_records(ok)
    for key, group in sorted(groups.items(), key=lambda item: tuple(str(x) for x in item[0])):
        part, data_kind, workload, ratio, gc = key
        workers = sorted({r["workers"] for r in group})
        out.append(f"## {group_label(key)}\n")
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
    out.extend(best_section(records))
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


def overhead_model(paths: Sequence[Path]):
    """Per-run setup overhead (driver wall time minus warmup and measurement:
    process start, fsdax log creation, compile, seeding, final checks),
    measured from `ok` runs at the default log size. Returns a lookup from a
    cell to its median overhead, keyed by (data kind, visibility, workers)
    with coarser fallbacks, and the number of samples it is built from."""
    samples: dict[tuple, list[float]] = {}
    for path in paths:
        for line in Path(path).read_text().splitlines():
            if not line.strip():
                continue
            record = json.loads(line)
            if record.get("record_type") != "result" or record.get("status") != "ok" or "wall_seconds" not in record:
                continue
            if record.get("pmem_log_blocks") is not None:
                continue  # a smoke-sized log is cheaper to create than a real one
            overhead = record["wall_seconds"] - (record["warmup_ms"] + record["measure_ms"]) / 1000
            for key in (
                (record["data_kind"], record["visibility"], record["workers"]),
                (record["data_kind"], record["workers"]),
                (record["data_kind"],),
                (),
            ):
                samples.setdefault(key, []).append(overhead)
    medians = {key: statistics.median(values) for key, values in samples.items()}

    def lookup(cell: dict[str, Any]) -> float:
        for key in (
            (cell["data_kind"], cell["visibility"], cell["workers"]),
            (cell["data_kind"], cell["workers"]),
            (cell["data_kind"],),
            (),
        ):
            if key in medians:
                return medians[key]
        return 3.0

    return lookup, len(samples.get((), []))


def command_estimate(args: argparse.Namespace) -> int:
    """Wall-time estimate of a selection or plan from measured per-run overheads."""
    overhead, samples = overhead_model(args.results)
    cells = [c for c in selected_cells(args) if not c["not_admitted"]]
    print(f"overhead model: {samples} measured runs (median overhead {overhead({'data_kind': None, 'visibility': None, 'workers': None}):.2f} s per run)")
    total = 0.0
    total_runs = 0
    for part in dict.fromkeys(c["plan_part"] for c in cells):
        part_cells = [c for c in cells if c["plan_part"] == part]
        seconds = 0.0
        runs = 0
        for cell in part_cells:
            reps = args.repetitions or cell["params"]["repetitions"] or DEFAULT_REPETITIONS
            per_run = overhead(cell) + (cell["params"]["warmup_ms"] + cell["params"]["measure_ms"]) / 1000
            seconds += reps * per_run
            runs += reps
        total += seconds
        total_runs += runs
        label = f"part {part}" if part else "selection"
        print(
            f"{label}: {len(part_cells)} admitted cells, {runs} runs, "
            f"{seconds / max(runs, 1):.1f} s per run = {seconds / 3600:.2f} h"
        )
    print(f"total: {total_runs} runs = {total / 3600:.2f} h (at least {math.ceil(total / 1800)} batches of 30 min)")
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
    run.add_argument("--warmup-ms", type=int, default=None, help=f"default {DEFAULT_WARMUP_MS}, or the plan part's")
    run.add_argument("--measure-ms", type=int, default=None, help=f"default {DEFAULT_MEASURE_MS}, or the plan part's")
    run.add_argument(
        "--repetitions", type=int, default=None,
        help=f"repetition indices to run from --rep-offset (default {DEFAULT_REPETITIONS}, or the plan's largest part count)",
    )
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
    estimate.add_argument("--warmup-ms", type=int, default=None)
    estimate.add_argument("--measure-ms", type=int, default=None)
    estimate.add_argument("--repetitions", type=int, default=None, help="override every part's repetition count")
    estimate.set_defaults(run=command_estimate)

    args = parser.parse_args(argv)
    return args.run(args)


if __name__ == "__main__":
    raise SystemExit(main())
