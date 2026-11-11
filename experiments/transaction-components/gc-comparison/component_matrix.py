#!/usr/bin/env python3
"""Enumerate the requested composition ledger; no timing or qualification implied."""
import argparse
import hashlib
import itertools
import json
from pathlib import Path
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
CC = (
    "lockbased", "nowait-abort", "optimistic-validation", "strict-2pl",
    "timestamp-ordering", "wait-die", "wound-wait",
)
VISIBILITY = ("single-version", "mvcc")
ADDRESSING = ("table", "offset")
COLLECTORS = ("reference", "retained", "parallel")
MEDIA = ("file-nvme", "file-optane", "native-pmem")
LOGGING = ("original", "redo", "undo")


def plan():
    manifest = ROOT / "crates/wasmtime/Cargo.toml"
    driver_manifest = HERE / "Cargo.toml"
    runtime = tomllib.loads(manifest.read_text())
    driver = tomllib.loads(driver_manifest.read_text())
    expected_cc = {"transaction-cc-" + cc for cc in CC}
    assert expected_cc == {
        name for name in runtime["features"] if name.startswith("transaction-cc-")
    }, "runtime CC inventory changed; review matrix scope"
    assert {"cc-" + cc for cc in CC} == {
        name for name in driver["features"] if name.startswith("cc-")
    }, "driver cannot select the complete CC inventory"
    assert driver["dependencies"]["wasmtime"]["default-features"] is False
    profiles = []
    for cc, visibility, addressing in itertools.product(CC, VISIBILITY, ADDRESSING):
        features = ["cc-" + cc]
        if visibility == "mvcc":
            features.append("mvcc")
        if addressing == "offset":
            features.append("offsets")
        profiles.append({
            "id": f"{cc}-{visibility}-{addressing}",
            "cc": cc, "visibility": visibility, "addressing": addressing,
            "features": features,
            "cargo_arguments": ["--no-default-features", "--features", ",".join(features)],
        })
    cells = []
    for profile, collector, media, logging in itertools.product(
        profiles, COLLECTORS, MEDIA, LOGGING
    ):
        reasons = []
        if logging != "original":
            reasons.append("logging policy is standalone; no native Wasmtime integration")
        if media == "native-pmem":
            reasons.append("no checked public native-PMem/persistent-GC setup adapter")
        cells.append({
            "id": f"{profile['id']}-{collector}-{media}-{logging}",
            "profile": profile["id"], "collector": collector,
            "media": media, "logging": logging,
            "status": "unsupported" if reasons else "not-yet-qualified",
            "reasons": reasons,
        })
    runnable = [cell for cell in cells if not cell["reasons"]]
    workloads = [
        {"shape": shape, "nodes": nodes, "scheduling": scheduling, "mode": mode}
        for shape, sizes in (("alias", (4096, 32768)), ("distinct", (128, 4096)))
        for nodes in sizes
        for scheduling, modes in (("natural", ("quiescent", "mutating")), ("full", ("quiescent",)))
        for mode in modes
        if scheduling != "full" or nodes == sizes[-1]
    ]
    # Exactly the original measured recipe: 8 natural + 2 full cases per cell.
    assert len(profiles) == 28 and len(runnable) == 168 and len(workloads) == 10
    return {
        "schema_version": 1,
        "scope": "candidate configurations; not qualification or benchmark results",
        "inputs": {
            str(path.relative_to(ROOT)): hashlib.sha256(path.read_bytes()).hexdigest()
            for path in (manifest, driver_manifest, Path(__file__).resolve())
        },
        "profiles": profiles,
        "native_composition_cells": cells,
        "native_gc_workloads_per_cell": workloads,
        "measured_repetitions": 3,
        "native_gc_candidate_measured_trials": len(runnable) * len(workloads) * 3,
        "moving_offsets": {
            "status": "not-yet-qualified", "collector": "retained",
            "extra_feature": "wasmtime/transaction-gc-offset-moving",
            "candidate_component_media_cells": 28,
            "candidate_measured_trials": 840,
            "restrictions": [
                "Parallel is unavailable in offset-moving builds",
                "Reference does not move direct offsets",
            ],
        },
        "separate_suites": {
            "concurrency": {
                "driver": "scripts/transaction-cc-bench.py", "cc": list(CC),
                "visibility": list(VISIBILITY), "backends": ["vmemory", "file-backed"],
                "workloads": ["read-only", "disjoint-writes", "hot-key", "write-skew"],
                "workers": [1, 2, 4, 8, 16], "repetitions": 3,
                "status": "not-yet-run",
            },
            "logging": {
                "engine": "standalone policy-store", "policies": ["zero", "redo", "undo"],
                "media": ["file-nvme", "file-optane"], "status": "not-yet-run",
            },
            "offset_harness": {
                "addressing": list(ADDRESSING), "media": ["file-nvme", "file-optane"],
                "status": "not-yet-run",
            },
            "auxiliary_probes": {
                "combinations": list(itertools.product(
                    ("monotonic", "qualified"), ("sparse", "dense"), ("whole", "delta")
                )),
                "scope": "model probes; not native runtime or file-store format choices",
                "status": "not-yet-run",
            },
            "pmem": {
                "baseline_evidence": "pmem-results/metadata.json",
                "status": "baseline-passed; repeat relevant checks on final source",
            },
        },
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    result = plan()
    with args.output.open("x") as output:
        json.dump(result, output, indent=2)
        output.write("\n")
    print(f"28 nonmoving builds; 168 candidate cells; {result['native_gc_candidate_measured_trials']} trials; "
          "14 moving builds and 840 additional trials require separate qualification")
