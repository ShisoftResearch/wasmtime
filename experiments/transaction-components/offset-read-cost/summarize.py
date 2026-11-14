#!/usr/bin/env python3
"""Revalidate native stdout beside recursive receipts and summarize repetitions.

Usage: python3 summarize.py CAMPAIGN [--output-dir REPORT_DIR]
Writes observations.csv and summary.json. Invalid receipts are listed in summary
and cause exit 1; they never enter observations/groups. Group keys are receipt
kind, variant, and canonical full cohort JSON. Counts timings remain diagnostic.
No additive/subtracted component cost or endpoint attribution is inferred.
"""
from __future__ import annotations

import argparse
from collections import defaultdict
import csv
import json
import math
from pathlib import Path
import re
import statistics

from validate import (ValidationError, decode, eq, integer, obj, require,
                      validate_kernel, validate_native)

KINDS = {"timing", "counts", "stat", "profile", "kernel"}
PERF_NAMES = {
    "cycles": "cycles", "instructions": "instructions", "branches": "branches",
    "branch-misses": "branch_misses", "branchmisses": "branch_misses",
    "L1-dcache-loads": "L1_loads", "L1loads": "L1_loads",
    "L1-dcache-load-misses": "L1_misses", "L1misses": "L1_misses",
    "dTLB-loads": "dTLB_loads", "dTLBloads": "dTLB_loads",
    "dTLB-load-misses": "dTLB_misses", "dTLBmisses": "dTLB_misses",
}
PERF_METRICS = tuple(dict.fromkeys(PERF_NAMES.values()))
METRICS = ("elapsed_ns", "iterations", "gets", "calls", "ns_per_iteration", "ns_per_get",
           "kernel_elapsed_ns", "kernel_ns_per_iteration", *PERF_METRICS,
           "cycles_per_iteration", "cycles_per_get", "instructions_per_iteration")
CSV_FIELDS = ("receipt", "kind", "variant", "cohort_key", "counter_group", "profile_sampling", "repetition", "binary_sha256",
              "native_kind", "case", "addressing", "visibility", "phase", "temperature",
              "history", "parents", "observe", "build_verified", "timing_role",
              "iterations_per_call", *METRICS, "perf_multiplexed", "wat_fnv1a64",
              "mechanism_counts_json", "perf_stat_json")


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)


def finite(value):
    return type(value) in (int, float) and math.isfinite(value)


def _perf_value(value, label):
    if value is None or (isinstance(value, str) and value.startswith("<")):
        return None
    if isinstance(value, str):
        try:
            value = float(value)
        except ValueError as error:
            raise ValidationError(f"{label}: invalid perf value {value!r}") from error
    require(finite(value) and value >= 0, f"{label}: expected finite nonnegative counter")
    return value


def perf_metrics(receipt):
    """Use perf-reported counts without further scaling; flag multiplexing."""
    perf = receipt.get("perf_stat", {})
    require(isinstance(perf, dict), "perf_stat must be mapping")
    metrics, multiplexed = {}, False
    for event, sample in perf.items():
        require(isinstance(event, str) and isinstance(sample, dict), "invalid perf event record")
        require("value" in sample, f"perf event {event} missing value")
        value = _perf_value(sample["value"], event)
        running = sample.get("pcnt_running")
        if running is not None:
            running = _perf_value(running, f"{event}.pcnt_running")
            if running is not None:
                require(running <= 100.0001, f"invalid {event} running percentage")
                multiplexed |= running < 99.5
        name = PERF_NAMES.get(event.split(":", 1)[0])
        if name and value is not None:
            require(name not in metrics, f"multiple perf events normalize to {name}")
            metrics[name] = value
    driver = obj(receipt, "driver")
    for alias in (*PERF_METRICS, *PERF_NAMES):
        if alias in driver and driver[alias] is not None:
            value = _perf_value(driver[alias], f"driver.{alias}")
            name = PERF_NAMES.get(alias, alias)
            if name in metrics:
                require(math.isclose(metrics[name], value, rel_tol=1e-9, abs_tol=0.5),
                        f"driver {name} disagrees with perf_stat")
            else:
                metrics[name] = value
    return metrics, perf, multiplexed


def normalize_receipt(receipt, raw, relative_path="receipt.json"):
    require(isinstance(receipt, dict), "receipt must be an object")
    eq(receipt.get("validated"), True, "receipt validated")
    eq(receipt.get("exit_code"), 0, "receipt exit_code")
    kind = receipt.get("kind")
    require(kind in KINDS, "unknown receipt kind")
    variant = receipt.get("variant")
    require(isinstance(variant, str), "missing variant")
    match = re.fullmatch(r"(offset|table)-(single|mvcc)(?:-[A-Za-z0-9_-]+)?", variant)
    require(match is not None, f"unrecognized variant {variant!r}")
    addressing, visibility = match.groups()
    cohort = obj(receipt, "cohort")
    case = cohort.get("kernel") if kind == "kernel" else cohort.get("case")
    if kind == "kernel" and case is None:
        case = cohort.get("case")
    require(isinstance(case, str), "missing cohort case/kernel")
    iterations = integer(cohort.get("iterations"), "cohort iterations", 1)
    calls = cohort.get("calls")
    if calls is not None:
        integer(calls, "cohort calls", 1)
    raw = decode(raw)
    args = obj(raw, "args")
    # Bind every actual CLI field supplied in the cohort, not just denominators.
    # Additional cohort labels stay part of grouping without being guessed as args.
    for key, expected in cohort.items():
        if key in args and not (kind == "kernel" and key == "case"):
            eq(args[key], expected, f"cohort.{key}")
    if kind == "kernel":
        normalized = validate_kernel(raw, case, iterations, calls)
        require(case != "direct_decode" or addressing == "offset", "direct_decode table receipt")
    else:
        normalized = validate_native(raw, addressing, visibility, case, iterations, calls)
        eq(normalized["observe"], kind == "counts", "receipt kind vs observation build")
    driver = obj(receipt, "driver")
    for name in ("case", "elapsed_ns", "iterations", "gets", "calls", "iterations_per_call",
                 "ns_per_iteration", "ns_per_get", "mechanism_counts"):
        require(name in driver, f"driver missing normalized {name}")
        eq(driver[name], normalized[name], f"receipt driver.{name}")
    repetition = integer(receipt.get("repetition"), "repetition")
    digest = receipt.get("binary_sha256")
    require(isinstance(digest, str) and re.fullmatch(r"[0-9a-fA-F]{64}", digest) is not None,
            "invalid/missing binary_sha256")
    command = receipt.get("command")
    require((isinstance(command, list) and bool(command) and all(isinstance(v, str) for v in command))
            or (isinstance(command, str) and bool(command)), "missing receipt command")
    metrics, perf, multiplexed = perf_metrics(receipt)
    row = {**normalized, **metrics, "native_kind": normalized["kind"], "kind": kind,
           "variant": variant, "cohort_key": canonical(cohort), "cohort": cohort,
           "counter_group": receipt.get("group") if kind == "stat" else None,
           "profile_sampling": receipt.get("sampling") if kind == "profile" else None,
           "receipt": relative_path, "repetition": repetition, "binary_sha256": digest.lower(),
           "perf_stat": perf, "perf_multiplexed": multiplexed,
           "mechanism_counts_json": canonical(normalized["mechanism_counts"]), "perf_stat_json": canonical(perf)}
    if kind == "counts":
        row["timing_role"] = "diagnostic; TLS counting enabled"
    elif kind in ("stat", "profile"):
        row["timing_role"] = "endpoint under perf; reported separately from timing runs"
    elif kind == "timing":
        row["timing_role"] = "primary endpoint timing"
    if "cycles" in metrics:
        row["cycles_per_iteration"] = metrics["cycles"] / row["iterations"]
        row["cycles_per_get"] = metrics["cycles"] / row["gets"] if row["gets"] else None
    if "instructions" in metrics:
        row["instructions_per_iteration"] = metrics["instructions"] / row["iterations"]
    return row


def describe(values):
    values = list(values)
    return {"n": len(values), "median": statistics.median(values), "min": min(values),
            "max": max(values), "range": max(values) - min(values)}


def aggregate(rows):
    grouped = defaultdict(list)
    for row in rows:
        grouped[(row["kind"], row["variant"], row["cohort_key"],
                 row.get("counter_group") or "", row.get("profile_sampling") or "")].append(row)
    result = []
    for (kind, variant, key, counter_group, profile_sampling), observations in sorted(grouped.items()):
        require(len({r["binary_sha256"] for r in observations}) == 1,
                f"different binaries in one cohort: {kind}/{variant}/{key}")
        repetitions = [r["repetition"] for r in observations]
        require(len(repetitions) == len(set(repetitions)), f"duplicate repetition: {kind}/{variant}/{key}")
        require(len({r.get("wat_fnv1a64") for r in observations}) == 1, "different fixtures in one cohort")
        metrics = {name: describe(r[name] for r in observations if finite(r.get(name)))
                   for name in METRICS if any(finite(r.get(name)) for r in observations)}
        events = sorted({name for r in observations for name in (r.get("mechanism_counts") or {})})
        counters = {name: describe(r["mechanism_counts"][name] for r in observations
                                  if name in (r.get("mechanism_counts") or {})) for name in events}
        result.append({"kind": kind, "variant": variant, "cohort_key": key,
                       "cohort": json.loads(key), "observations": len(observations),
                       "counter_group": counter_group or None, "profile_sampling": profile_sampling or None,
                       "binary_sha256": observations[0]["binary_sha256"],
                       "repetitions": sorted(repetitions), "timing_role": observations[0]["timing_role"],
                       "metrics": metrics, "mechanism_counts": counters,
                       "perf_multiplexed_observations": sum(r["perf_multiplexed"] for r in observations)})
    return result


def collect(root):
    root = root.resolve()
    receipts = sorted(root.rglob("receipt.json"))
    errors, rows = [], []
    for path in receipts:
        relative = path.relative_to(root).as_posix()
        try:
            receipt = decode(path.read_bytes())
            stdout = path.parent / "stdout.json"
            rows.append(normalize_receipt(receipt, stdout.read_bytes(), relative))
        except (ValidationError, OSError, TypeError, KeyError, ValueError) as error:
            errors.append({"receipt": relative, "error": str(error)})
    completion = root / "completion.json"
    complete = False
    if completion.exists():
        try:
            manifest = decode(completion.read_bytes())
            cases = manifest.get("cases")
            require(isinstance(cases, list) and all(isinstance(p, str) for p in cases), "completion cases must be paths")
            require(len(set(cases)) == len(cases), "duplicate completion cases")
            listed = set()
            for folder in cases:
                p = Path(folder)
                require(not p.is_absolute() and ".." not in p.parts, "completion path escapes campaign")
                listed.add((p / "receipt.json").as_posix())
            discovered = {p.relative_to(root).as_posix() for p in receipts}
            eq(discovered, listed, "completion cases vs recursive receipts")
            complete = not errors
        except (ValidationError, OSError, ValueError) as error:
            errors.append({"receipt": "completion.json", "error": str(error)})
    if not receipts:
        errors.append({"receipt": None, "error": "no receipts found"})
    try:
        groups = aggregate(rows)
    except ValidationError as error:
        errors.append({"receipt": None, "error": str(error)})
        # Do not publish any group aggregates if duplicate/binary provenance fails.
        groups = []
        complete = False
    summary = {"schema": "offset-read-cost-summary-v1", "ok": not errors,
               "campaign_complete": complete, "completion_present": completion.exists(),
               "receipts_discovered": len(receipts), "observations_validated": len(rows),
               "groups": groups, "errors": errors,
               "interpretation": ["group medians and ranges are descriptive, not confidence intervals",
                                  "counts-run elapsed times are diagnostics, not primary timing",
                                  "perf-reported values are not further rescaled; check multiplex flag and raw availability",
                                  "kernel throughput and endpoint timings are separate; no additive costs inferred",
                                  "empty and kernel cases have zero gets and null ns_per_get",
                                  "campaign_complete requires completion.json and exact receipt coverage"]}
    return rows, summary


def write_outputs(output, rows, summary):
    output.mkdir(parents=True, exist_ok=True)
    with (output / "observations.csv").open("w", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=CSV_FIELDS, extrasaction="ignore", lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    (output / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True, allow_nan=False) + "\n")


def self_test():
    """Exercise zero denominators and grouping without touching disk."""
    base = {"kind": "timing", "variant": "offset-single-bare", "cohort_key": '{"case":"empty"}',
            "binary_sha256": "a" * 64, "timing_role": "primary endpoint timing",
            "wat_fnv1a64": "abc", "perf_multiplexed": False, "mechanism_counts": None,
            "iterations": 30, "gets": 0, "ns_per_get": None, "calls": 3}
    rows = [{**base, "repetition": r, "elapsed_ns": elapsed, "ns_per_iteration": elapsed / 30}
            for r, elapsed in enumerate((300, 600, 900), 1)]
    groups = aggregate(rows)
    eq(groups[0]["metrics"]["elapsed_ns"], {"n": 3, "median": 600, "min": 300, "max": 900, "range": 600}, "median test")
    require("ns_per_get" not in groups[0]["metrics"], "zero-get division")
    eq(len(aggregate(rows + [{**rows[0], "kind": "counts", "timing_role": "diagnostic"}])), 2, "counts separation")
    eq(len(aggregate([{**rows[0], "kind": "profile", "profile_sampling": mode}
                      for mode in ("flat", "stack")])), 2, "sampling-mode separation")
    eq(len(aggregate([{**rows[0], "kind": "stat", "counter_group": group}
                      for group in ("core", "memory")])), 2, "counter-group separation")
    for corrupt in ({**rows[0], "binary_sha256": "b" * 64}, rows[0]):
        try:
            aggregate(rows + [corrupt])
        except ValidationError:
            pass
        else:
            raise ValidationError("duplicate/mixed binary accepted")
    metrics, _, multiplexed = perf_metrics({"driver": {"cycles": 1000}, "perf_stat": {
        "cycles:u": {"value": 1000, "unit": "", "runtime": 1, "pcnt_running": 80},
        "instructions:u": {"value": "<not supported>", "unit": "", "runtime": 0, "pcnt_running": None}}})
    eq(metrics, {"cycles": 1000}, "perf values")
    eq(multiplexed, True, "multiplex flag")
    return {"ok": True, "checks": ["median/range", "zero gets", "counts separation", "sampling-mode separation", "counter-group separation", "binary mismatch", "duplicate", "unsupported perf event", "multiplex flag"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("campaign", nargs="?", type=Path)
    parser.add_argument("--output-dir", type=Path)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        print(json.dumps(self_test(), sort_keys=True))
        return
    require(args.campaign is not None and args.campaign.is_dir(), "campaign directory required")
    rows, summary = collect(args.campaign)
    output = args.output_dir or args.campaign / "summary"
    write_outputs(output, rows, summary)
    print(json.dumps({"ok": summary["ok"], "campaign_complete": summary["campaign_complete"],
                      "observations": len(rows), "groups": len(summary["groups"]),
                      "errors": summary["errors"], "output_dir": str(output)}, sort_keys=True))
    if not summary["ok"]:
        raise SystemExit(1)


if __name__ == "__main__":
    try:
        main()
    except (ValidationError, OSError) as error:
        print(json.dumps({"ok": False, "error": str(error)}))
        raise SystemExit(1)
