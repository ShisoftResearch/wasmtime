#!/usr/bin/env python3
"""Qualify frozen Wasmtime source; Python 3.11+, no third-party dependencies.

Run only after the parent freezes source. Logs/manifests go to a NEW directory
outside all input checkouts. Documentation and reports do not affect the source
digest. This runs selected offset/moving cases, not full offset policy suites.
"""

import argparse
import functools
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import tomllib


DEFAULT_TARGET = Path.home() / ".cache/wasmtime-other-component-modules/target"
ENVIRONMENT_KEYS = {
    "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET", "CARGO_HOME", "CARGO_INCREMENTAL",
    "RUSTFLAGS", "RUSTDOCFLAGS", "RUSTC", "RUSTDOC", "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER", "RUSTUP_TOOLCHAIN", "RUSTUP_HOME",
    "CC", "CXX", "AR", "CFLAGS", "CPPFLAGS", "CXXFLAGS", "LDFLAGS",
}
SCOPE = (
    "Full default and table-MVCC library suites; selected supported offset and "
    "moving SV/MVCC library cases, native-file integrations, and compiler stack "
    "maps. Not full offset/moving library suites or all policy combinations. "
    "Input hashes are compared at row boundaries, not protected by a file lock."
)
# Embedded from offset qualification final-r4; no dependency on its /tmp report.
OFFSET_FILTERS = [
    "transaction_stack_roots::tests", "transaction_host_roots::tests",
    "direct_extern_roots::tests", "transaction::direct_address::tests",
    "transaction::direct_gc::tests", "persist::direct_address::tests",
    "persist::direct_append::tests", "persist::direct_graph::tests",
    "block_region::direct_append::tests", "append_policy::unsealed_recovery::tests",
    "transaction::components::tests", "libcalls::snapshot_tests",
    "transaction_compile_policy", "gc::enabled::rooting::tests",
    "mvcc_snapshot_aliases_keep_identity", "mvcc_snapshot_prepare_rejects_physical",
    "direct_extern_history_pins_bridge",
    "transaction_nested_tblock_reuses_outer_permissioned_local_without_reacquiring",
    "transaction_tblock_clears_permissioned_locals_on_successful_exits",
    "transaction_tblock_clears_permissioned_transaction_local_on_success",
    "transaction_tblock_permission_aliases_survive_without_authority",
    "transaction_tblock_permissioned_locals_restore_on_abort",
    "transaction_native_exception_payloads_are_not_gc_pointers",
    "durable_transaction_extern_ref_publishes_through_ttable",
    "plain_transaction_extern_ref_publication_requires_durable_identity",
    "transaction_tany_table_publishes_externalized_durable_extern",
    "pglobal_static_initializers_publish_transaction_handles_and_survive_reopen",
    "retained_store_reopen_inventory_includes_unrooted_post_e_publication",
    "transaction_boundary_ti31_result_roundtrips_without_gc",
]
MOVING_FILTERS = OFFSET_FILTERS + [
    "direct_move", "preparation_", "gc_control::tests", "moving_offset_gc",
    "direct_publication_",
    "direct_trace_rebind::tests", "durable_gc::paged::validation_tests",
]
SUMMARY = re.compile(
    r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;"
)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def save(path, value):
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")
    temporary.replace(path)


def captured(command, cwd):
    return subprocess.run(command, cwd=cwd, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, check=True).stdout


def rows(target):
    def row(name, features="", filters=(), package="wasmtime", integration=None):
        command = ["cargo", "test", "--offline", "--locked", "-j4",
                   "--target-dir", str(target), "-p", package]
        if features:
            command += ["--features", features]
        command += ["--test", integration] if integration else ["--lib"]
        command += ["--", "--test-threads=4", *filters]
        return {"name": name, "command": command}

    result = [row("default-full-library"),
              row("table-mvcc-full-library", "transaction-mvcc")]
    for prefix, features in [
        ("offset", "transaction-address-offset"),
        ("offset-mvcc", "transaction-address-offset,transaction-mvcc"),
    ]:
        result.append(row(prefix + "-qualified-library", features + ",call-hook", OFFSET_FILTERS))
    for prefix, features in [
        ("offset", "transaction-address-offset"),
        ("offset-mvcc", "transaction-address-offset,transaction-mvcc"),
    ]:
        result.append(row(prefix + "-native-file", features, integration="transaction_offset_refs"))
    result += [
        row("environ-native-stack-maps", "compile,transaction", ["stack_maps"], "wasmtime-environ"),
        row("environ-offset-stack-maps", "compile,transaction-address-offset", ["stack_maps"], "wasmtime-environ"),
        row("cranelift-offset-stack-maps", "host-arch,transaction-address-offset", ["stack_map_tests"], "wasmtime-internal-cranelift"),
    ]
    for prefix, features in [
        ("moving-sv", "transaction-gc-offset-moving"),
        ("moving-mvcc", "transaction-gc-offset-moving,transaction-mvcc"),
    ]:
        result.append(row(prefix + "-qualified-library", features + ",call-hook", MOVING_FILTERS))
        result.append(row(prefix + "-native-file", features, integration="transaction_offset_refs"))
    return result


def inventory(root):
    """Tracked and non-ignored untracked paths, including missing tracked files."""
    try:
        raw = captured(["git", "ls-files", "-z", "--cached", "--others",
                        "--exclude-standard"], root)
        return sorted({os.fsdecode(p) for p in raw.split(b"\0") if p})
    except subprocess.CalledProcessError:
        result = []
        for base, directories, files in os.walk(root):
            directories[:] = sorted(d for d in directories if d not in {
                ".git", "target", "__pycache__", ".venv",
            })
            result.extend(str((Path(base) / name).relative_to(root)) for name in files)
        return sorted(result)


def source_input(name):
    path = Path(name)
    if "reports" in path.parts:
        return False
    return (path.suffix == ".rs" or path.name in {
        "Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml",
    } or (path.parent.name == ".cargo" and path.name in {"config", "config.toml"}))


def file_record(path):
    if not path.exists():
        return {"missing": True, "symlink": os.readlink(path) if path.is_symlink() else None}
    record = {"sha256": sha(path.read_bytes())}
    if path.is_symlink():
        record["symlink"] = os.readlink(path)
    return record


def dependency_paths(value):
    if isinstance(value, dict):
        if isinstance(value.get("path"), str):
            yield value["path"]
        for child in value.values():
            yield from dependency_paths(child)
    elif isinstance(value, list):
        for child in value:
            yield from dependency_paths(child)


@functools.lru_cache(maxsize=None)
def project_root(path):
    try:
        return Path(os.fsdecode(captured(["git", "rev-parse", "--show-toplevel"], path)).strip()).resolve()
    except subprocess.CalledProcessError:
        return path.resolve()


def snapshot(repo, extra_roots):
    """Rediscover path patches on every check, so new/removed roots are detected."""
    pending = [repo, *extra_roots]
    roots = {}
    inputs = {}
    while pending:
        root = pending.pop().resolve()
        if str(root) in roots:
            continue
        names = inventory(root)
        roots[str(root)] = names
        for name in names:
            path = root / name
            if source_input(name):
                inputs[str(path)] = file_record(path)
            if path.name == "Cargo.toml" and source_input(name) and path.is_file():
                # Some checked-in Cargo fixtures intentionally contain invalid
                # TOML. Their bytes are frozen; they need no dependency traversal.
                try:
                    document = tomllib.loads(path.read_text())
                except tomllib.TOMLDecodeError:
                    continue
                for relative in dependency_paths(document):
                    candidate = (path.parent / relative).resolve()
                    if (candidate / "Cargo.toml").is_file():
                        discovered = project_root(candidate)
                        if str(discovered) not in roots:
                            pending.append(discovered)
    # Cargo inherits ancestor/home config; rustup can inherit ancestor toolchain
    # selection. Missing entries also detect additions during qualification.
    directories = {repo, *repo.parents}
    cargo_config_home = Path(os.environ.get("CARGO_HOME", str(Path.home() / ".cargo"))).resolve()
    configurations = {cargo_config_home / "config", cargo_config_home / "config.toml"}
    for directory in directories:
        configurations.update(directory / ".cargo" / name for name in ("config", "config.toml"))
        configurations.update(directory / name for name in ("rust-toolchain", "rust-toolchain.toml"))
    for path in configurations:
        inputs[str(path)] = file_record(path)
    inputs[str(Path(__file__).resolve())] = file_record(Path(__file__).resolve())
    encoded = json.dumps(inputs, sort_keys=True, separators=(",", ":")).encode()
    return {"inputs_sha256": sha(encoded), "inputs": inputs,
            "inventories": roots,
            "inventory_sha256": sha(json.dumps(roots, sort_keys=True).encode())}


def delta(initial, current):
    before, after = initial["inputs"], current["inputs"]
    return [name for name in sorted(before.keys() | after.keys())
            if before.get(name) != after.get(name)]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, help="new directory outside input checkouts")
    parser.add_argument("--target-dir", type=Path, default=DEFAULT_TARGET)
    parser.add_argument("--external-input-root", action="append", type=Path, default=[],
                        help="additional source tree to hash (path patches are discovered automatically)")
    parser.add_argument("--list", action="store_true", help="print embedded rows without running commands")
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[4]
    matrix = rows(args.target_dir.resolve())
    if args.list:
        print(json.dumps({"scope": SCOPE, "rows": matrix}, indent=2))
        return 0
    if args.output_dir is None:
        parser.error("--output-dir is required")
    out = args.output_dir.resolve()
    if args.output_dir.exists() or args.output_dir.is_symlink():
        parser.error("--output-dir must be new")
    initial = snapshot(repo, args.external_input_root)
    protected = [Path(root) for root in initial["inventories"]]
    common = Path(os.fsdecode(captured(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"], repo)).strip())
    if common.name == ".git":
        protected.append(common.parent.resolve())
    if any(out == root or root in out.parents for root in protected):
        parser.error("--output-dir must be outside input checkouts")
    out.mkdir(parents=True, exist_ok=False)
    manifests = out / "manifests"
    manifests.mkdir()
    save(manifests / "initial.json", initial)
    (out / "qualify.py").write_bytes(Path(__file__).read_bytes())
    report = {
        "scope": SCOPE, "repo": str(repo),
        "base_commit": os.fsdecode(captured(["git", "rev-parse", "HEAD"], repo)).strip(),
        "inputs_sha256": initial["inputs_sha256"], "initial_manifest": "manifests/initial.json",
        "source_input_scope": "tracked/non-ignored untracked Rust, Cargo manifests/locks, toolchain/config, runner; includes discovered external path-dependency repositories; excludes Markdown/reports",
        "target_dir": str(args.target_dir.resolve()), "rows": [], "qualified": False,
        "environment": {key: value for key, value in sorted(os.environ.items())
                        if key in ENVIRONMENT_KEYS},
    }
    for name, command in [("rustc", ["rustc", "-vV"]), ("cargo", ["cargo", "--version"])]:
        try:
            version = subprocess.run(command, cwd=repo, capture_output=True, text=True, check=False)
            report[name] = {"returncode": version.returncode, "output": version.stdout + version.stderr}
        except OSError as failure:
            report[name] = {"returncode": None, "output": str(failure)}
    save(out / "report.json", report)
    for index, row in enumerate(matrix, 1):
        stem = f"{index:02}-{row['name']}"
        before = snapshot(repo, args.external_input_root)
        save(manifests / (stem + ".before.json"), before)
        log = out / (stem + ".log")
        start = time.monotonic()
        code = None
        error = None
        print(f"RUN {index}/{len(matrix)} {row['name']}", flush=True)
        with log.open("wb") as output:
            try:
                code = subprocess.run(row["command"], cwd=repo, stdout=output,
                                      stderr=subprocess.STDOUT, check=False).returncode
            except OSError as failure:
                error = str(failure)
                output.write((error + "\n").encode())
        after = snapshot(repo, args.external_input_root)
        save(manifests / (stem + ".after.json"), after)
        data = log.read_bytes()
        summaries = [tuple(map(int, values)) for values in SUMMARY.findall(data.decode(errors="replace"))]
        passed, failed, ignored = summaries[-1] if summaries else (0, 0, 0)
        unchanged = before["inputs_sha256"] == after["inputs_sha256"] == initial["inputs_sha256"]
        result = {**row, "returncode": code, "error": error,
                  "seconds": round(time.monotonic() - start, 3),
                  "log": log.name, "log_sha256": sha(data),
                  "passed": passed, "failed": failed, "ignored": ignored,
                  "summary_count": len(summaries), "tests_run": passed + failed,
                  "before_manifest": "manifests/" + stem + ".before.json",
                  "after_manifest": "manifests/" + stem + ".after.json",
                  "inputs_before_sha256": before["inputs_sha256"],
                  "inputs_after_sha256": after["inputs_sha256"],
                  "inputs_unchanged": unchanged,
                  "changed_inputs_before": delta(initial, before),
                  "changed_inputs_after": delta(initial, after),
                  "qualified": code == 0 and passed > 0 and failed == 0 and bool(summaries) and unchanged}
        report["rows"].append(result)
        save(out / "report.json", report)
        print(f"{'PASS' if result['qualified'] else 'FAIL'} {row['name']}: exit={code} passed={passed} failed={failed} ignored={ignored} frozen={unchanged}", flush=True)
    report["inputs_unchanged"] = all(row["inputs_unchanged"] for row in report["rows"])
    report["qualified"] = (len(report["rows"]) == len(matrix)
                           and all(row["qualified"] for row in report["rows"])
                           and all(report[name]["returncode"] == 0 for name in ("rustc", "cargo")))
    save(out / "report.json", report)
    return 0 if report["qualified"] else 1


if __name__ == "__main__":
    sys.exit(main())
