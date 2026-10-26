#!/usr/bin/env python3
"""Run the opt-in GC test and reject absent, partial, or zero-test ledgers."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

TEST = "runtime::transaction::durable_gc_measurement_tests::durable_gc_measurements"
PREFIX = "WASMTIME_GC_MEASURE_"
REQUIRED_FEATURES = ["transaction", "cranelift", "wat", "gc-copying"]
CASES = {
    "unchanged_heap", "few_updates", "root_removal", "churn", "large_roots", "large_array"
}


def capture(command, cwd):
    result = subprocess.run(command, cwd=cwd, capture_output=True, check=True)
    return result.stdout


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


SETUP_PHASES = {
    "graph_generate", "module_compile", "temporary_storage_and_observer_setup",
    "store_construct", "storage_create", "instantiate", "seed", "expected_model",
    "verify_before_gc", "collect_wall", "verify_after_gc",
}
ROUND_PHASES = {
    "mutation_and_expected_model", "verify_before_gc", "collect_wall", "verify_after_gc",
    "store_drop", "store_construct", "storage_open", "after_open_observations",
    "instantiate", "verify_after_reopen",
}
SCENARIO_PHASES = {
    "setup", "setup_ledger_emit", "rounds", "round_ledger_and_final_observations",
    "final_store_drop", "final_observations", "temporary_storage_cleanup",
}
RUN_PHASES = {"header_and_settings", "engine_create", "cases_including_summary_emission"}


def validate_timing(timing, phases):
    if set(timing) != {"elapsed_ns", "phase_ns", "accounted_ns", "residual_ns"}:
        raise ValueError("invalid timing fields")
    components = timing["phase_ns"]
    if set(components) != phases:
        raise ValueError("invalid timing phase set")
    if any(type(v) is not int or v < 0 for v in [
            timing["elapsed_ns"], timing["accounted_ns"], timing["residual_ns"],
            *components.values()]):
        raise ValueError("invalid phase duration")
    if sum(components.values()) != timing["accounted_ns"] or timing["accounted_ns"] + timing["residual_ns"] != timing["elapsed_ns"]:
        raise ValueError("inconsistent disjoint phase accounting")


def validate_counts(row):
    stages = {"before_gc", "after_gc"}
    if row["record"] == "measurement":
        stages.add("after_reopen")
    counts = row["validation_counts"]
    if set(counts) != stages:
        raise ValueError("invalid validation stage set")
    length = row["array_length"]
    non_null = (row["expected_live_objects"] - 1 + length - row["size"]
                if row["record"] == "measurement" else length)
    for count in counts.values():
        if set(count) != {"slots_checked", "non_null_slots", "guest_calls"} or any(
                type(v) is not int or v < 0 for v in count.values()):
            raise ValueError("invalid validation counters")
        if count != {"slots_checked": length, "non_null_slots": non_null,
                     "guest_calls": length + non_null + 3}:
            raise ValueError("validation work count differs from workload")


def read_ledger(path, *, include_scenarios=False):
    with Path(path).open(encoding="utf-8") as source:
        records = [json.loads(line) for line in source if line.strip()]
    if not records or records[0].get("record") != "run" or records[0].get("schema") != 5:
        raise ValueError("missing supported schema-5 run header")
    if records[-1].get("record") != "complete":
        raise ValueError("ledger incomplete (a partial ledger is not a successful run)")
    allowed = {"run", "setup", "measurement", "complete", "scenario_complete"}
    if any(r.get("record") not in allowed for r in records):
        raise ValueError("unknown ledger record")
    if sum(r["record"] == "run" for r in records) != 1 or sum(r["record"] == "complete" for r in records) != 1:
        raise ValueError("multiple runs in one ledger")
    settings = records[0]["settings"]
    cases = settings.get("cases", sorted(CASES))
    if not cases or len(cases) != len(set(cases)) or not set(cases) <= CASES:
        raise ValueError("invalid case selection in ledger")
    wanted = {(case, size, round_) for case in cases for size in settings["sizes"]
              for round_ in range(settings["rounds"])}
    rows = [r for r in records if r["record"] == "measurement"]
    keys = [(r["case"], r["size"], r["round"]) for r in rows]
    if len(keys) != len(set(keys)) or set(keys) != wanted or len(rows) != records[-1]["measurement_rows"]:
        raise ValueError("missing or duplicate workload rows")
    setups = [(r["case"], r["size"]) for r in records if r["record"] == "setup"]
    if len(setups) != len(set(setups)) or set(setups) != {(case, size) for case in cases for size in settings["sizes"]}:
        raise ValueError("missing or duplicate setup rows")
    for row in [r for r in records if r["record"] in {"setup", "measurement"}]:
        validate_timing(row["timing"], SETUP_PHASES if row["record"] == "setup" else ROUND_PHASES)
        validate_counts(row)
        if row["timing"]["phase_ns"]["collect_wall"] < row["gc"]["elapsed_ns"]:
            raise ValueError("GC API time exceeds enclosing collection wall time")
        if row["record"] == "measurement" and row["timing"]["phase_ns"]["storage_open"] != row["reopen_elapsed_ns"]:
            raise ValueError("reopen timing differs from nested phase")
        calls = row["gc"]["calls"]
        if not calls or not calls[-1]["complete"] or any(c["complete"] for c in calls[:-1]):
            raise ValueError("invalid GC completion sequence")
        if row["gc"]["elapsed_ns"] != sum(call["elapsed_ns"] for call in calls):
            raise ValueError("GC API duration differs from summed invocation durations")
        if row["record"] == "measurement" and (
                set(row["semantic_checks"]) != {"before_gc", "after_gc", "after_reopen", "all_values", "self_identity", "root_aliases"}
                or any(value is not True for value in row["semantic_checks"].values())):
            raise ValueError("semantic validation failed")
        totals = row["gc"]["application_io"]["counters"]
        sums = dict.fromkeys(totals, 0)
        overflowed = False
        for call in calls:
            observed = call["application_io"]
            before, after, delta = observed["before"], observed["after"], observed["delta"]
            if set(before["counters"]) != set(totals) or set(after["counters"]) != set(totals) or set(delta) != set(totals):
                raise ValueError("inconsistent I/O counter sets")
            for name in totals:
                if not isinstance(delta[name], int) or delta[name] < 0 or delta[name] != after["counters"][name] - before["counters"][name]:
                    raise ValueError(f"inconsistent I/O delta {name}")
                sums[name] += delta[name]
            overflowed |= before["counter_overflowed"] or after["counter_overflowed"]
        if sums != totals or overflowed != row["gc"]["application_io"]["counter_overflowed"]:
            raise ValueError("inconsistent aggregate I/O counters/overflow status")
    scenarios = [r for r in records if r["record"] == "scenario_complete"]
    wanted_scenarios = {(case, size) for case in cases for size in settings["sizes"]}
    keys = [(r["case"], r["size"]) for r in scenarios]
    if len(keys) != len(set(keys)) or set(keys) != wanted_scenarios or len(scenarios) != records[-1]["scenario_summaries"]:
        raise ValueError("missing or duplicate whole-scenario summaries")
    for summary in scenarios:
        validate_timing(summary["timing"], SCENARIO_PHASES)
        members = [r for r in records if (r.get("case"), r.get("size")) == (summary["case"], summary["size"])]
        setup_time = next(r["timing"]["elapsed_ns"] for r in members if r["record"] == "setup")
        round_time = sum(r["timing"]["elapsed_ns"] for r in members if r["record"] == "measurement")
        if summary["timing"]["phase_ns"]["setup"] != setup_time or summary["timing"]["phase_ns"]["rounds"] != round_time:
            raise ValueError("scenario timing differs from child setup/round durations")
        if summary["rounds"] != settings["rounds"]:
            raise ValueError("scenario round count differs")
        observed = summary["application_io"]
        before, after, totals = observed["before"], observed["after"], observed["counters"]
        if not totals or set(before["counters"]) != set(totals) or set(after["counters"]) != set(totals):
            raise ValueError("inconsistent scenario I/O counter sets")
        for name, total in totals.items():
            if before["counters"][name] != 0 or not isinstance(total, int) or total < 0 or total != after["counters"][name] - before["counters"][name]:
                raise ValueError(f"inconsistent scenario I/O total {name}")
        if observed["counter_overflowed"] != (before["counter_overflowed"] or after["counter_overflowed"]):
            raise ValueError("inconsistent scenario overflow status")
        previous = before["counters"]
        closed = False
        for record in records:
            if (record.get("case"), record.get("size")) != (summary["case"], summary["size"]):
                continue
            if record["record"] == "scenario_complete":
                closed = True
                continue
            if closed:
                raise ValueError("scenario summary precedes its workload rows")
            if record["array_length"] != summary["array_length"] or record["persistent_root_slots"] != summary["persistent_root_slots"]:
                raise ValueError("scenario workload dimensions differ")
            for call in record["gc"]["calls"]:
                first = call["application_io"]["before"]["counters"]
                last = call["application_io"]["after"]["counters"]
                if set(first) != set(totals) or any(not previous[name] <= first[name] <= last[name] <= after["counters"][name] for name in totals):
                    raise ValueError("GC I/O snapshots are outside the continuous scenario")
                previous = last
    validate_timing(records[-1]["timing"], RUN_PHASES)
    if records[-1]["timing"]["phase_ns"]["cases_including_summary_emission"] < sum(r["timing"]["elapsed_ns"] for r in scenarios):
        raise ValueError("run case time excludes child scenario duration")
    result = (records[0], rows)
    return (*result, scenarios) if include_scenarios else result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ledger", type=Path, required=True, help="new JSONL file (never overwritten)")
    parser.add_argument("--worktree", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--features", action="append", default=[], help="additional Cargo features; repeatable")
    parser.add_argument("--no-default-features", action="store_true")
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--test-binary", type=Path, help="run a previously built libtest executable")
    parser.add_argument("--binary-source-commit", help="user-supplied build commit label; required with --test-binary")
    parser.add_argument("--storage-dir", type=Path, help="existing filesystem directory for temporary storage")
    parser.add_argument("--case", "--cases", action="append", dest="cases", help="selected case names, comma separated or repeated; combine one case with one --sizes value for a fresh process per cell")
    parser.add_argument("--dry-run", action="store_true", help="print command/environment as JSON without execution")
    for flag in ["sizes", "rounds", "seed", "updates", "array-factor", "log-blocks", "max-calls",
                 "slice-bytes", "slice-work", "slices-per-batch", "metadata-cache-bytes", "metadata-work", "max-slices"]:
        parser.add_argument("--" + flag, help="override " + PREFIX + flag.upper().replace("-", "_"))
    args = parser.parse_args()
    cwd = args.worktree.resolve(strict=True)
    ledger = args.ledger.resolve()
    if ledger.exists():
        parser.error("--ledger must not already exist")
    if not ledger.parent.is_dir():
        parser.error("--ledger parent directory must exist")
    if args.test_binary and (args.features or args.no_default_features or args.release):
        parser.error("Cargo build options cannot describe a prebuilt binary")
    if bool(args.test_binary) != bool(args.binary_source_commit):
        parser.error("--test-binary and --binary-source-commit must be provided together")
    features = REQUIRED_FEATURES + args.features
    if args.test_binary:
        binary = args.test_binary.resolve(strict=True)
        command = [str(binary)]
    else:
        command = ["cargo", "test", "-p", "wasmtime", "--lib", "--features", ",".join(features)]
        if args.no_default_features:
            command.append("--no-default-features")
        if args.release:
            command.append("--release")
        command.append("--")
    command += [TEST, "--ignored", "--exact", "--nocapture", "--test-threads=1"]
    overrides = {PREFIX + key.upper(): value for key, value in vars(args).items()
                 if key in {"sizes", "rounds", "seed", "updates", "array_factor", "log_blocks", "max_calls",
                            "slice_bytes", "slice_work", "slices_per_batch", "metadata_cache_bytes", "metadata_work", "max_slices"}
                 and value is not None}
    overrides[PREFIX + "LEDGER"] = str(ledger)
    if args.cases:
        selected = [case.strip() for entry in args.cases for case in entry.split(",")]
        if len(selected) != len(set(selected)) or not set(selected) <= CASES:
            parser.error("--case requires distinct supported case names: " + ", ".join(sorted(CASES)))
        overrides[PREFIX + "CASES"] = ",".join(selected)
    if args.storage_dir:
        storage_dir = args.storage_dir.resolve(strict=True)
        if not storage_dir.is_dir():
            parser.error("--storage-dir must be a directory")
        overrides[PREFIX + "STORAGE_DIR"] = str(storage_dir)
    if args.dry_run:
        print(json.dumps({"cwd": str(cwd), "argv": command, "environment_overrides": overrides}, indent=2))
        return
    provenance = {
        "argv": command, "cwd": str(cwd), "python": sys.version,
        "source_commit_at_execution": capture(["git", "rev-parse", "HEAD"], cwd).decode().strip(),
        "tracked_diff_sha256": hashlib.sha256(capture(["git", "diff", "--binary", "HEAD"], cwd)).hexdigest(),
        "source_status_at_execution": capture(["git", "status", "--porcelain=v1", "--untracked-files=normal"], cwd).decode(),
        "runner_sha256": sha256(Path(__file__)),
        "harness_sha256": sha256(cwd / "crates/wasmtime/src/runtime/transaction/durable_gc_measurement_tests.rs"),
        "requested_features": None if args.test_binary else features,
        "default_features_requested": None if args.test_binary else not args.no_default_features,
        "binary_source_commit_user_label": args.binary_source_commit,
        "binary_sha256": sha256(binary) if args.test_binary else None,
        "rustc_version_at_execution": capture(["rustc", "--version", "--verbose"], cwd).decode(),
        "cargo_version_at_execution": None if args.test_binary else capture(["cargo", "--version"], cwd).decode(),
        "build_environment": {name: os.environ.get(name) for name in [
            "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_TARGET", "RUSTUP_TOOLCHAIN",
            "CARGO_PROFILE_RELEASE_LTO", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS",
            "CARGO_PROFILE_DEV_OPT_LEVEL", "CARGO_PROFILE_TEST_OPT_LEVEL",
            "CARGO_NET_OFFLINE", "CARGO_BUILD_JOBS", "CARGO_TARGET_DIR",
        ]},
    }
    overrides[PREFIX + "PROVENANCE"] = json.dumps(provenance)
    environment = dict(os.environ)
    environment.update(overrides)
    subprocess.run(command, cwd=cwd, env=environment, check=True)
    header, rows = read_ledger(ledger)
    if header["runner_provenance"] != provenance:
        raise ValueError("ledger provenance does not match this invocation")
    print(f"Validated {len(rows)} measurements: {ledger}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"measurement runner: {error}")
