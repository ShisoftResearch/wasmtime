#!/usr/bin/env python3
"""Compare matching successful ledgers. File allocation is never labelled writes."""

import argparse
import json
import sys

from run import read_ledger


def difference(a, b):
    return {"baseline": a, "candidate": b,
            "delta": b - a if a is not None and b is not None else None,
            "ratio": b / a if a and b is not None else None}


def compare_io(old_io, new_io):
    if set(old_io.get("counters", {})) != set(new_io.get("counters", {})):
        raise ValueError("I/O observer counter sets differ")
    for observed in (old_io, new_io):
        if observed.get("counter_overflowed") or observed.get("counters", {}).get("mapping_registry_overflow_calls", 0):
            raise ValueError("I/O measurement overflow; compare only complete observer coverage")
    for field in ["write_classification", "dax_supported", "device_bytes_supported", "filesystem_operations_supported"]:
        if old_io.get(field) != new_io.get(field):
            raise ValueError(f"I/O observer support differs: {field}")
    return {"application_io_" + field: difference(old_io["counters"][field], new_io["counters"][field])
            for field in old_io.get("counters", {})}


def compare_timing(before, after):
    if set(before["phase_ns"]) != set(after["phase_ns"]):
        raise ValueError("timing phase sets differ")
    return {**{name: difference(before[name], after[name])
               for name in ("elapsed_ns", "accounted_ns", "residual_ns")},
            "phase_ns": {name: difference(before["phase_ns"][name], after["phase_ns"][name])
                         for name in before["phase_ns"]}}


def timing_records(path):
    # read_ledger has already validated the complete file before this extraction.
    with open(path, encoding="utf-8") as source:
        records = [json.loads(line) for line in source if line.strip()]
    return ({(r["case"], r["size"]): r for r in records if r["record"] == "setup"},
            records[-1]["timing"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline")
    parser.add_argument("candidate")
    args = parser.parse_args()
    baseline, old, old_scenarios = read_ledger(args.baseline, include_scenarios=True)
    candidate, new, new_scenarios = read_ledger(args.candidate, include_scenarios=True)
    for field in ["schema", "settings", "compiled_relevant_features", "debug_assertions", "os", "arch"]:
        if baseline[field] != candidate[field]:
            raise ValueError(f"incomparable {field}; use the same workload, build mode, and budgets")
    for field in ["harness_sha256", "cycle_workload_sha256", "build_environment"]:
        a = (baseline.get("runner_provenance") or {}).get(field)
        b = (candidate.get("runner_provenance") or {}).get(field)
        if a != b:
            raise ValueError(f"incomparable runner provenance: {field}")
    key = lambda row: (row["case"], row["size"], row["round"])
    new = {key(row): row for row in new}
    comparisons = []
    for before in old:
        after = new[key(before)]
        fields = ["array_length", "persistent_root_slots", "expected_live_objects", "changes"]
        if before["case"] == "cycle_graph":
            fields.append("cycle_model")
        for field in fields:
            if before[field] != after[field]:
                raise ValueError(f"workload differs at {key(before)}: {field}")
        if before["validation_counts"] != after["validation_counts"]:
            raise ValueError("validation work counts differ")
        metrics = {"timing": compare_timing(before["timing"], after["timing"])}
        for field in ["durable_metadata_bytes", "copied_bytes", "copied_objects", "retired_chunk_events",
                      "slices", "durable_batches", "elapsed_ns"]:
            metrics[field] = difference(before["gc"].get(field), after["gc"].get(field))
        metrics.update(compare_io(before["gc"].get("application_io", {}), after["gc"].get("application_io", {})))
        for metric, path in {
            "process_rss_after_gc_bytes": ("process_memory_after", "rss_bytes"),
            "process_cumulative_hwm_after_gc_bytes": ("process_memory_after", "hwm_bytes"),
            "resident_object_table_live_count_after_gc": ("store_objects_after", "resident_object_table_live_count"),
            "object_table_slot_length_after_gc": ("store_objects_after", "object_table_slot_length"),
        }.items():
            a = before["gc"]["calls"][-1].get(path[0], {}).get(path[1])
            b = after["gc"]["calls"][-1].get(path[0], {}).get(path[1])
            metrics[metric] = difference(a, b)
        for field in ["logical_bytes", "allocated_bytes"]:
            a = before["gc"]["storage_after"][field]
            b = after["gc"]["storage_after"][field]
            metrics["storage_after_" + field] = {"baseline": a, "candidate": b, "delta": b - a}
        comparisons.append({"case": before["case"], "size": before["size"], "round": before["round"], "metrics": metrics})
    scenario_comparisons = []
    new_scenarios = {(row["case"], row["size"]): row for row in new_scenarios}
    for before in old_scenarios:
        after = new_scenarios[(before["case"], before["size"])]
        metrics = compare_io(before["application_io"], after["application_io"])
        metrics["timing"] = compare_timing(before["timing"], after["timing"])
        for field in ["logical_bytes", "allocated_bytes"]:
            metrics["storage_after_" + field] = difference(before["storage_after"][field], after["storage_after"][field])
        scenario_comparisons.append({"case": before["case"], "size": before["size"], "metrics": metrics})
    old_setup, old_run = timing_records(args.baseline)
    new_setup, new_run = timing_records(args.candidate)
    setup_comparisons = []
    for key_, before in old_setup.items():
        after = new_setup[key_]
        if key_[0] == "cycle_graph" and before["cycle_model"] != after["cycle_model"]:
            raise ValueError("setup cycle model differs")
        if before["validation_counts"] != after["validation_counts"]:
            raise ValueError("setup validation work counts differ")
        setup_comparisons.append({"case": key_[0], "size": key_[1],
                                  "timing": compare_timing(before["timing"], after["timing"])})
    print(json.dumps({"schema": 5, "baseline_source_commit_at_execution": baseline["source_commit_at_execution"],
                      "candidate_source_commit_at_execution": candidate["source_commit_at_execution"],
                      "baseline_binary_source_commit_user_label": (baseline.get("runner_provenance") or {}).get("binary_source_commit_user_label"),
                      "candidate_binary_source_commit_user_label": (candidate.get("runner_provenance") or {}).get("binary_source_commit_user_label"),
                      "memory_scope": "whole process; HWM is cumulative since process start, not a GC component peak",
                      "io_scope": "observed FileBackedMapping application requests/operations only; no device or other-backend I/O",
                      "gc_io_scope": "GC-call deltas in a continuous scenario guard; locality predecessors may be outside each call",
                      "scenario_io_scope": "Store creation, seed, setup GC, mutations, validation, reopens, all GC calls and final Store drop",
                      "timing_scope": "sibling phases only; GC API time is nested in collect_wall; setup and round times are nested in scenario; final completion emission/process teardown excluded",
                      "run_timing": compare_timing(old_run, new_run), "setup_comparisons": setup_comparisons,
                      "comparisons": comparisons, "scenario_comparisons": scenario_comparisons}, indent=2))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError) as error:
        sys.exit(f"measurement comparison: {error}")
