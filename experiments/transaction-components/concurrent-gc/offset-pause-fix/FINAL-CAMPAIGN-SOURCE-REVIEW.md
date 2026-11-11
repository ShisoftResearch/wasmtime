# Final campaign orchestration: source review

2026-11-11. Source review plus local Python fixture execution only. No Cargo,
native benchmark, SSH or server commands were run. No implementation edits.

## Scope and accounting

In-memory enumeration confirms 56 distinct build jobs and 7,940 distinct
executable campaign cases: 5,040 GC measurements, 336 GC warmups, 2,520 CC cells,
8 standalone logging cases, 12 standalone offset/table cases and 24 probe tests.
The ledger also retains 588 native composition gaps, 84 moving-mode rows and
8 separate PMem rows. The unavailable and unrun rows are not promoted to passes.
Native GC covers 28 feature builds, 84 collector/policy combinations and two
file media. Standalone redo/undo and naming/resolver probes remain separate.

Every CC case, including all worker counts, uses CPUs 0–15 with memory node 0.
GC, warmups and the other executable suites use CPUs 0–7 with node 0. The launcher
records actual affinity and memory policy before exec; result validation and
resume verification require that evidence. Different suite placements are
disclosed in the documentation.

## Source and artifact binding

The build freeze includes dirty tracked and nonignored untracked sources,
explicit package lockfiles and Cargo configuration, rejects external symlinks,
and binds both Wasmtime and its wasm-tools patch tree. Builds use locked explicit
features and copy each executable before subsequent profiles overwrite targets.
Failed builds remain visible. Source inventories and existing recorded Cargo
configuration are checked again after building.

Execution requires the finished build manifest, matching freeze and parent-owned
qualification evidence hashes. Each executable is selected by exact job/target
and verified against its recorded binary hash. GC reports actual compiled
components and its workload/media parameters. This is a source-bound
qualification attestation, not a parser that independently proves every supplied
qualification log passed; the parent remains responsible for its contents.

## Storage, result and cleanup behavior

Storage directories must be existing, uid-owned, absolute and nonsymlinked.
The two media must have different device IDs. NVMe ancestry and XFS DAX mount
options are checked and captured. These checks distinguish the requested file
paths and DAX mount configuration; file-on-DAX is not native CLWB/SFENCE evidence.
The known server's Optane identity remains part of hardware qualification.

Each attempt gets a fresh store/TMPDIR under its designated medium. Volatile
tests use NVMe only for incidental temporary files. Advisory locks serialize
the campaign workspace, results and both media directories. The orchestrator
does not delete stores or reset arbitrary directories. The GC driver's own
TempDir lifecycle still removes its successful temporary stores.

Raw output, executable identity, placement, exit status and timeout evidence are
retained. Retries create new attempts/stores; failed/interrupted attempts survive.
Resume revalidates raw hashes and result contracts for selected terminal cases.
Coverage is a derived checkpoint; its whole-campaign completion remains false
while independent PMem or retained-moving cases are unrun. A zero invocation
exit status applies only to its selected suites. The status command summarizes
saved results; the execution resume path performs the integrity revalidation.

GC validation checks independent graph/scalar/alias/cycle/reopen results,
transaction counts, marked-object bounds, precision cleanup and closed-window
accounting. Standalone logging validates its fixed operation recipe and all three
reopens. Offset/table validation distinguishes rewritten offsets from stable
IDs and verifies the example's recovery counters.

## Finding to resolve before final source freeze

`validate_cc` currently accepts a schema-2 `cell` with `metrics={}`. The existing
fixtures explicitly exercise that acceptance. Component/spec/completion checks
are useful, but a measurementless row should not pass campaign validation.

Sent to the parent: require the actual CellMetrics shape, requested measurement
time, positive effective time, finite nonnegative rates, integer counters and
the existing AttemptCounts relationships; require zero unexpected errors and
consistent driver/metric GC policy. Preserve `anomalous_conflict` as a reported
diagnostic rather than inventing a new rejection policy. Also run the libtest
stdout validator again when resuming a CC result, matching initial validation.
Implementation belongs to the campaign worker; this review changed no runner.

## Executed local checks

`python3 -B -m unittest -q test_remote_all_components`: **13 tests passed**.
The harness mocks native build/execution and media discovery; its intentionally
failed fixtures are expected. `bash -n remote_build_all.sh`: passed. Pure Python
enumeration confirmed case counts, unique IDs and every suite placement above.
These are orchestration checks, not evidence that any native configuration or
hardware measurement passed. The companion JSON freezes the reviewed version;
the CC finding still requires follow-up review after its fix.
