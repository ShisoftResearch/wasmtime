#!/usr/bin/env python3
"""Strict validation of offset-read-cost-v1 stdout; standard library only.

API: validate_native(raw, expected_addressing, visibility, case, iterations,
                     calls=None) -> normalized dict. Raises ValidationError.
`raw` is a mapping or one JSON document (str/bytes). Missing evidence is an error.
Kernel output has no compiled build fields; validate_kernel explicitly reports
that limitation instead of claiming to validate its addressing/visibility.

CLI: python3 validate.py stdout.json --addressing offset --visibility single \
       --case scalar_precast --iterations 100000 [--calls 1000]
Self tests: python3 validate.py --self-test (no runtime/build invocation).
"""
from __future__ import annotations

import argparse
from copy import deepcopy
from functools import lru_cache
import json
from pathlib import Path
import re
from typing import Any

SCHEMA = "offset-read-cost-v1"
MASK = (1 << 64) - 1
ROOT = Path(__file__).resolve().parent
ADDRESSING = {"offset": "PersistentOffset", "PersistentOffset": "PersistentOffset",
              "table": "ObjectTable", "ObjectTable": "ObjectTable"}
VISIBILITY = {"single": "SingleVersion", "single-version": "SingleVersion",
              "single_version": "SingleVersion", "SingleVersion": "SingleVersion",
              "mvcc": "Mvcc", "Mvcc": "Mvcc"}
CASES = {"scalar_precast", "scalar_cast", "cold_transactions", "alias", "host_alias",
         "round_robin", "array_scalar", "array_large", "own_write", "volatile", "empty"}
KERNELS = {"raw_i64", "abi_decode", "decoded_projection", "table_decode", "direct_decode"}


class ValidationError(ValueError):
    """Native evidence is missing, inconsistent, or fails an oracle."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValidationError(message)


def integer(value: Any, label: str, minimum: int = 0, maximum: int = MASK) -> int:
    require(type(value) is int and minimum <= value <= maximum,
            f"{label}: expected integer in [{minimum}, {maximum}], got {value!r}")
    return value


def eq(actual: Any, expected: Any, label: str) -> None:
    require(type(actual) is type(expected) and actual == expected,
            f"{label}: {actual!r} != {expected!r}")


def _pairs(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f"duplicate JSON key {key}")
        result[key] = value
    return result


def decode(raw):
    if isinstance(raw, (str, bytes)):
        try:
            raw = json.loads(raw, object_pairs_hook=_pairs,
                             parse_constant=lambda x: (_ for _ in ()).throw(ValidationError(f"nonfinite {x}")))
        except (json.JSONDecodeError, UnicodeDecodeError) as error:
            raise ValidationError(f"invalid native JSON: {error}") from error
    require(isinstance(raw, dict), "native stdout must be one JSON object")
    return raw


def obj(parent, key):
    value = parent.get(key)
    require(isinstance(value, dict), f"missing/non-object {key}")
    return value


def signed(value):
    value &= MASK
    return value if value < 1 << 63 else value - (1 << 64)


@lru_cache(maxsize=256)
def checksum(case, iterations, value, parents):
    total = 0
    for i in range(iterations):
        v = value
        if case == "round_robin":
            v += 993 + i % parents
        elif case == "array_scalar":
            v += i % parents
        total = (((total << 7) | (total >> 57)) + v + i) & MASK
    return signed(total)


@lru_cache(maxsize=1)
def _wat():
    source = (ROOT / "fixtures/read.wat").read_bytes()
    text = re.sub(r";;[^\n]*", "", source.decode())
    tokens = re.findall(r'\(|\)|"[^"\\]*(?:\\.[^"\\]*)*"|[^\s()]+', text)
    stack, top = [], []
    for token in tokens:
        if token == "(":
            node = []
            (stack[-1] if stack else top).append(node)
            stack.append(node)
        elif token == ")":
            require(bool(stack), "fixture has unmatched closing parenthesis")
            stack.pop()
        else:
            require(bool(stack), "fixture has token outside module")
            stack[-1].append(token)
    require(not stack and len(top) == 1 and top[0][0] == "module", "invalid fixture parentheses")
    exports = {x[1][1].strip('"'): x for x in top[0][1:]
               if isinstance(x, list) and x[0] == "tfunc"
               and isinstance(x[1], list) and x[1][0] == "export"}
    h = 0xcbf29ce484222325
    for b in source:
        h = ((h ^ b) * 0x100000001b3) & MASK
    return exports, f"{h:016x}", len(source)


def operation_contract(case, iterations):
    """Derive executed explicit ops from the actual frozen WAT, not cast helpers."""
    require(case in CASES, f"unknown case {case}")
    counts = dict.fromkeys(("tstruct_get_scalar", "tstruct_get_reference", "tarray_get_scalar",
                            "tarray_get_reference", "tref_cast_read", "tref_cast_write",
                            "tglobal_get", "global_get", "tstruct_set", "tarray_len"), 0)

    def visit(node, scale=1):
        if not isinstance(node, list) or not node:
            return
        op = node[0]
        if op == "loop":
            require(node[1] == "$read", "unexpected loop in focused fixture")
            scale *= iterations
        key = None
        if op == "tstruct.get":
            key = "tstruct_get_reference" if node[1:3] == ["$Parent", "0"] else "tstruct_get_scalar"
        elif op == "tarray.get":
            key = "tarray_get_reference" if node[1] == "$Parents" else "tarray_get_scalar"
        else:
            key = {"tref.cast_read": "tref_cast_read", "tref.cast_write": "tref_cast_write",
                   "tglobal.get": "tglobal_get", "global.get": "global_get",
                   "tstruct.set": "tstruct_set", "tarray.len": "tarray_len"}.get(op)
        if key:
            counts[key] += scale
        for child in node[1:]:
            visit(child, scale)

    visit(_wat()[0][case])
    counts["StructGet"] = counts["tstruct_get_scalar"] + counts["tstruct_get_reference"]
    counts["ArrayGet"] = counts["tarray_get_scalar"] + counts["tarray_get_reference"]
    counts["ArrayLen"] = counts["tarray_len"]
    counts["all_gets"] = counts["StructGet"] + counts["ArrayGet"]
    return counts


def _measurement(raw, iterations, calls, kernel=False):
    a, read = obj(raw, "args"), obj(raw, "read")
    integer(iterations, "requested iterations", 1, 1_000_000_000 if kernel else 10_000_000)
    eq(a.get("iterations"), iterations, "args.iterations")
    actual = integer(read.get("kernel_calls" if kernel else "transaction_calls"), "measured calls", 1)
    if calls is not None:
        integer(calls, "requested calls", 1)
        eq(actual, calls, "measured calls")
    fixed = a.get("calls")
    if fixed is not None:
        eq(integer(fixed, "args.calls", 1), actual, "fixed call count")
        eq(a.get("duration_ms"), None, "duration with fixed calls")
    else:
        duration = integer(a.get("duration_ms"), "duration_ms", 1)
        batch = integer(a.get("batch_calls"), "batch_calls", 1)
        require(actual % batch == 0, "duration calls must be whole batches")
        require(integer(read.get("read_elapsed_ns"), "elapsed_ns", 1) >= duration * 1_000_000,
                "duration run ended before requested interval")
    eq(read.get("iterations_per_kernel_call" if kernel else "iterations_per_transaction"), iterations, "iterations per call")
    total = integer(read.get("total_iterations"), "total_iterations", 1)
    eq(total, iterations * actual, "iteration denominator")
    eq(read.get("checksum_mismatches"), 0, "checksum_mismatches")
    return a, read, actual, total, integer(read.get("read_elapsed_ns"), "elapsed_ns", 1)


def _counter_map(raw):
    require(isinstance(raw, list), "mechanism_counts must be event/count pairs")
    result = {}
    for pair in raw:
        require(isinstance(pair, list) and len(pair) == 2 and isinstance(pair[0], str), "invalid counter pair")
        name, value = pair
        require(name not in result, f"duplicate counter {name}")
        result[name] = integer(value, f"counter {name}")
    return result


def validate_native(raw, expected_addressing, visibility, case, iterations, calls=None):
    """Validate native Wasm output and return denominator-safe normalized data."""
    raw = decode(raw)
    eq(raw.get("ok"), True, "ok")
    eq(raw.get("schema"), SCHEMA, "schema")
    eq(raw.get("kind"), "wasm", "kind")
    require(expected_addressing in ADDRESSING, "unknown expected addressing")
    require(visibility in VISIBILITY, "unknown expected visibility")
    address, visible = ADDRESSING[expected_addressing], VISIBILITY[visibility]
    require(case in CASES, "unknown expected case")
    a, read, actual, total, elapsed = _measurement(raw, iterations, calls)
    eq(a.get("case"), case, "case")
    eq(a.get("kernel"), None, "Wasm kernel arg")
    parents = integer(a.get("parents"), "parents", 1, 16384)
    history = integer(a.get("history"), "history")
    require(history in (0, 1, 8, 64), "invalid history")
    require(a.get("phase") in ("fresh", "recover"), "invalid phase")
    require(a.get("temperature") in ("first", "warm"), "invalid temperature")
    require(type(a.get("host_old_alias")) is bool, "missing host_old_alias")
    require(not a["host_old_alias"] or a["phase"] == "fresh", "host alias across recovery")
    require(case != "host_alias" or a["host_old_alias"], "host_alias missing old root")
    require(case != "round_robin" or parents > 8, "round_robin <=8 receivers")
    require(case != "cold_transactions" or (iterations == 1 and a["temperature"] == "first"), "invalid cold transaction case")
    build = obj(raw, "build")
    eq(build.get("addressing"), address, "build.addressing")
    eq(build.get("mvcc"), visible == "Mvcc", "build.mvcc")
    require(type(build.get("observe")) is bool, "build.observe missing/nonboolean")
    eq(build.get("debug_assertions"), False, "release build debug_assertions")
    eq(build.get("persistent_collector"), "RetainedGraph", "collector")
    eq(build.get("automatic_gc"), False, "automatic GC")
    compiled = build.get("compiled_components")
    require(isinstance(compiled, str), "missing compiled_components")
    match = re.fullmatch(r"TransactionBuildComponents\s*\{\s*concurrency_control:\s*(\w+),\s*visibility:\s*(\w+),\s*addressing:\s*(\w+)\s*\}", compiled)
    require(match is not None, "unrecognized compiled_components")
    eq(list(match.groups()), ["LockBased", visible, address], "compiled components")
    eq(raw.get("old_host_alias_validated"), a["host_old_alias"], "host alias oracle")
    value = 7 + history
    expected = checksum(case, iterations, value, parents)
    eq(read.get("expected_checksum_per_call"), expected, "independent per-call checksum")
    aggregate = signed(expected * actual)
    eq(read.get("aggregate_checksum_wrapping_i64"), aggregate, "observed checksum")
    eq(read.get("expected_aggregate_checksum_wrapping_i64"), aggregate, "expected aggregate checksum")
    per = operation_contract(case, iterations)
    operations = obj(raw, "operation_counts")
    require("error" not in operations, "operation count error")
    for key, expected_map in (("per_transaction", per), ("total", {k: v * actual for k, v in per.items()})):
        reported = obj(operations, key)
        eq(set(reported), set(expected_map), f"{key} keys")
        for name, expected_count in expected_map.items():
            eq(reported[name], expected_count, f"{key}.{name}")
    counters = None
    if build["observe"]:
        counters = _counter_map(read.get("mechanism_counts"))
        for name, operation in (("StructGet", "StructGet"), ("ArrayGet", "ArrayGet"),
                                ("ArrayLen", "ArrayLen"), ("CastRead", "tref_cast_read"),
                                ("CastWrite", "tref_cast_write")):
            eq(counters.get(name), per[operation] * actual, f"counter {name} vs WAT")
    else:
        eq(read.get("mechanism_counts"), None, "bare binary counters")
    validation = obj(raw, "validation")
    for name in ("ok", "all_fields_and_aliases_checked"):
        eq(validation.get(name), True, f"validation.{name}")
    eq(validation.get("automatic_gc_enabled"), False, "validation GC")
    for name in ("gc_maintenance_calls", "gc_completed_cycles"):
        eq(validation.get(name), 0, f"validation.{name}")
    sums = {"array_scalar_checksum": parents * value + parents * (parents - 1) // 2,
            "parent_scalar_checksum": parents * (value + 993) + parents * (parents - 1) // 2}
    for name, expected_sum in sums.items():
        eq(validation.get(name), expected_sum, f"validation.{name}")
        eq(validation.get("expected_" + name), expected_sum, f"validation.expected_{name}")
    fixture = obj(raw, "fixture")
    for key, expected_value in {"wat_fnv1a64": _wat()[1], "wat_bytes": _wat()[2], "initial_value": 7,
                                "expected_current_value": value, "committed_setup_updates": history,
                                "persistent_root_slots": 4, "nonnull_persistent_roots": 3 + (case == "array_large"),
                                "persistent_objects": parents + 3 + (case == "array_large")}.items():
        eq(fixture.get(key), expected_value, f"fixture.{key}")
    eq(fixture.get("old_snapshot"), None, "unexpected old snapshot")
    if case == "array_large":
        large = obj(raw, "large_array")
        elements = integer(a.get("large_elements"), "large_elements", 1, 1_000_000)
        block = integer(a.get("allocator_block_bytes"), "allocator_block_bytes", 1)
        for name, expected_value in {"elements": elements, "scalar_i64_bytes": elements * 8,
                                     "encoded_value_slot_bytes": 20, "encoded_payload_bytes": elements * 20,
                                     "encoded_payload_excludes_record_headers": True,
                                     "caller_allocator_block_bytes": block,
                                     "payload_blocks_ceil": (elements * 20 + block - 1) // block,
                                     "read_index": 0, "read_casts_per_transaction": 1}.items():
            eq(large.get(name), expected_value, f"large_array.{name}")
        oracle = obj(large, "validation")
        for name, expected_value in {"ok": True, "length": elements,
                                     "first_and_last_values_checked": True, "last_value": value}.items():
            eq(oracle.get(name), expected_value, f"large_array.validation.{name}")
    else:
        eq(raw.get("large_array"), None, "unexpected large_array")
    warm_calls = integer(a.get("warmup_calls"), "warmup_calls") if a["temperature"] == "warm" else 0
    require(a["temperature"] != "warm" or warm_calls > 0, "warm requires warmup")
    eq(raw.get("own_write_commits_in_measurement"), actual if case == "own_write" else 0, "own writes")
    eq(raw.get("own_write_commits_in_warmup"), warm_calls if case == "own_write" else 0, "warmup writes")
    setup = obj(raw, "setup")
    for name in ("engine_ns", "module_compile_ns", "volatile_seed_ns", "native_oracle_ns", "total_before_gate_ns"):
        integer(setup.get(name), f"setup.{name}")
    for name in ("gate_wait_ns", "validation_post_ns"):
        integer(raw.get(name), name)
    temperature = obj(raw, "temperature")
    eq(temperature.get("mode"), a["temperature"], "temperature.mode")
    eq(temperature.get("os_cache_evicted"), False, "cache definition")
    gets = per["all_gets"] * actual
    return {"schema": "offset-read-cost-normalized-v1", "kind": "wasm", "case": case,
            "addressing": "offset" if address == "PersistentOffset" else "table",
            "visibility": "mvcc" if visible == "Mvcc" else "single", "observe": build["observe"],
            "history": history, "parents": parents, "phase": a["phase"], "temperature": a["temperature"],
            "calls": actual, "iterations_per_call": iterations, "iterations": total, "gets": gets,
            "elapsed_ns": elapsed, "ns_per_iteration": elapsed / total,
            "ns_per_get": elapsed / gets if gets else None, "mechanism_counts": counters,
            "operation_counts": operations["total"], "wat_fnv1a64": fixture["wat_fnv1a64"],
            "build_verified": True, "timing_role": "diagnostic" if build["observe"] else "primary"}


def validate_kernel(raw, case, iterations, calls=None):
    raw = decode(raw)
    eq(raw.get("ok"), True, "ok")
    eq(raw.get("schema"), SCHEMA, "schema")
    eq(raw.get("kind"), "component_kernel", "kind")
    require(case in KERNELS, f"unknown kernel {case}")
    eq(raw.get("kernel"), case, "kernel")
    a, read, actual, total, elapsed = _measurement(raw, iterations, calls, kernel=True)
    eq(a.get("kernel"), case, "args.kernel")
    eq(raw.get("storage_or_wasm_setup"), False, "kernel storage setup")
    eq(raw.get("oracle"), "component_kernel internal native oracle", "kernel oracle")
    eq(read.get("mechanism_counts"), None, "kernel counter contamination")
    eq(read.get("expected_checksum_per_call"), None, "kernel expected checksum schema")
    eq(read.get("expected_aggregate_checksum_wrapping_i64"), None, "kernel expected aggregate schema")
    blocks, tail = divmod(iterations, 64)
    expected = blocks * (64 * 7 + 63 * 64 // 2) + tail * 7 + tail * (tail - 1) // 2
    aggregate = (expected * actual) & MASK
    eq(raw.get("kernel_checksum_wrapping_u64"), aggregate, "native kernel checksum")
    eq(read.get("aggregate_checksum_wrapping_i64"), signed(aggregate), "kernel outer checksum")
    inner = integer(raw.get("kernel_elapsed_ns_sum"), "kernel_elapsed_ns_sum")
    require(inner <= elapsed, "kernel batch timers exceed outer elapsed")
    return {"schema": "offset-read-cost-normalized-v1", "kind": "component_kernel", "case": case,
            "calls": actual, "iterations_per_call": iterations, "iterations": total, "gets": 0,
            "elapsed_ns": elapsed, "kernel_elapsed_ns": inner, "ns_per_iteration": elapsed / total,
            "kernel_ns_per_iteration": inner / total, "ns_per_get": None, "mechanism_counts": None,
            "observe": False, "build_verified": False,
            "build_verification_limitation": "kernel native JSON contains no compiled component flags",
            "timing_role": "standalone kernel throughput; not additive endpoint cost"}


def self_test():
    """Synthetic positive and corruption cases, entirely in memory."""
    for case in sorted(CASES):
        n, history, parents, calls = (1 if case == "cold_transactions" else 5), 8, 16, 3
        value, per = 7 + history, operation_contract(case, n)
        expected = checksum(case, n, value, parents)
        row = {"ok": True, "schema": SCHEMA, "kind": "wasm",
               "args": {"case": case, "kernel": None, "iterations": n, "calls": calls, "duration_ms": None,
                        "parents": parents, "history": history, "phase": "fresh", "temperature": "first",
                        "host_old_alias": case == "host_alias", "large_elements": 262144,
                        "allocator_block_bytes": 524288},
               "build": {"addressing": "PersistentOffset", "mvcc": False, "observe": True,
                         "debug_assertions": False, "persistent_collector": "RetainedGraph", "automatic_gc": False,
                         "compiled_components": "TransactionBuildComponents { concurrency_control: LockBased, visibility: SingleVersion, addressing: PersistentOffset }"},
               "read": {"transaction_calls": calls, "iterations_per_transaction": n, "total_iterations": n * calls,
                        "read_elapsed_ns": 1000, "checksum_mismatches": 0, "expected_checksum_per_call": expected,
                        "aggregate_checksum_wrapping_i64": signed(expected * calls),
                        "expected_aggregate_checksum_wrapping_i64": signed(expected * calls),
                        "mechanism_counts": [[event, per[key] * calls] for event, key in
                                             (("StructGet", "StructGet"), ("ArrayGet", "ArrayGet"), ("ArrayLen", "ArrayLen"),
                                              ("CastRead", "tref_cast_read"), ("CastWrite", "tref_cast_write"))]},
               "operation_counts": {"per_transaction": per, "total": {k: v * calls for k, v in per.items()}},
               "validation": {"ok": True, "all_fields_and_aliases_checked": True, "automatic_gc_enabled": False,
                              "gc_maintenance_calls": 0, "gc_completed_cycles": 0},
               "fixture": {"wat_fnv1a64": _wat()[1], "wat_bytes": _wat()[2], "initial_value": 7,
                           "expected_current_value": value, "committed_setup_updates": history,
                           "persistent_root_slots": 4, "nonnull_persistent_roots": 3 + (case == "array_large"),
                           "persistent_objects": parents + 3 + (case == "array_large"), "old_snapshot": None},
               "old_host_alias_validated": case == "host_alias", "large_array": None,
               "own_write_commits_in_measurement": calls if case == "own_write" else 0,
               "own_write_commits_in_warmup": 0, "gate_wait_ns": 0, "validation_post_ns": 1,
               "setup": dict.fromkeys(("engine_ns", "module_compile_ns", "volatile_seed_ns", "native_oracle_ns", "total_before_gate_ns"), 1),
               "temperature": {"mode": "first", "os_cache_evicted": False}}
        for name, value_sum in (("array_scalar_checksum", parents * value + parents * (parents - 1) // 2),
                                ("parent_scalar_checksum", parents * (value + 993) + parents * (parents - 1) // 2)):
            row["validation"][name] = row["validation"]["expected_" + name] = value_sum
        if case == "array_large":
            row["large_array"] = {"elements": 262144, "scalar_i64_bytes": 262144 * 8,
                                  "encoded_value_slot_bytes": 20, "encoded_payload_bytes": 262144 * 20,
                                  "encoded_payload_excludes_record_headers": True, "caller_allocator_block_bytes": 524288,
                                  "payload_blocks_ceil": 10, "read_index": 0, "read_casts_per_transaction": 1,
                                  "validation": {"ok": True, "length": 262144, "first_and_last_values_checked": True, "last_value": value}}
        normalized = validate_native(row, "offset", "single", case, n, calls)
        require(normalized["gets"] == per["all_gets"] * calls, "self test denominator")
        for path, bad_value in ((["ok"], False), (["build", "mvcc"], True),
                                (["build", "compiled_components"], "bogus"),
                                (["validation", "gc_maintenance_calls"], 1),
                                (["read", "checksum_mismatches"], 1),
                                (["read", "total_iterations"], 0),
                                (["operation_counts", "total", "all_gets"], -1),
                                (["read", "aggregate_checksum_wrapping_i64"], 123)):
            corrupt = deepcopy(row)
            target = corrupt
            for key in path[:-1]:
                target = target[key]
            target[path[-1]] = bad_value
            try:
                validate_native(corrupt, "offset", "single", case, n, calls)
            except ValidationError:
                pass
            else:
                raise ValidationError(f"negative test accepted {case} {path}")
        corrupt = deepcopy(row)
        corrupt["read"]["mechanism_counts"][0][1] += 1
        try:
            validate_native(corrupt, "offset", "single", case, n, calls)
        except ValidationError:
            pass
        else:
            raise ValidationError("incorrect TLS event accepted")
    return {"ok": True, "positive_cases": len(CASES), "negative_cases": len(CASES) * 9}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stdout", nargs="?", type=Path)
    parser.add_argument("--addressing", choices=sorted(ADDRESSING))
    parser.add_argument("--visibility", choices=sorted(VISIBILITY))
    parser.add_argument("--case")
    parser.add_argument("--iterations", type=int)
    parser.add_argument("--calls", type=int)
    parser.add_argument("--kernel", action="store_true")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    try:
        if args.self_test:
            result = self_test()
        else:
            require(args.stdout is not None and args.case is not None and args.iterations is not None,
                    "stdout, --case, --iterations required")
            raw = args.stdout.read_bytes()
            if args.kernel:
                result = validate_kernel(raw, args.case, args.iterations, args.calls)
            else:
                result = validate_native(raw, args.addressing, args.visibility, args.case, args.iterations, args.calls)
        print(json.dumps(result, sort_keys=True, allow_nan=False))
    except (ValidationError, OSError) as error:
        print(json.dumps({"ok": False, "error": str(error)}))
        raise SystemExit(1)


if __name__ == "__main__":
    main()
