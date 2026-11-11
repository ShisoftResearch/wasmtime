# Final-source all-component campaign

These new entry points leave `remote_build.sh`, `remote_run.py` and their baseline
results frozen. They do not invoke SSH. All execution commands below are for the
parent/operator to run on the prepared server **after final GC qualification and
PMem debug qualification are green**. This implementation has only been checked
with local Python fixtures; no Cargo build or remote benchmark was executed.

`remote_all_components.py plan --output NEW.json` is a pure planning operation.
It consumes `component_matrix.py` and records:

| Suite | Executable contract | Planned coverage |
| --- | --- | --- |
| GC ordinary addressing | `wasmtime-gc-compare` JSON schema 1 | 28 builds, 168 candidate cells, 10 workloads × 3 repetitions = 5,040 measured trials |
| GC warmup | Same driver, separate case IDs | 336 unmeasured setup runs, completed before measured jobs |
| GC moving offsets | Same driver with `moving-offsets`, Retained only | 14 extra builds, 28 candidate cells, 10 workloads × 3 repetitions = 840 measured trials |
| GC moving warmup | Same moving driver, separate case IDs | 56 unmeasured setup runs, completed before measured jobs |
| CC contention | Prebuilt ignored Wasmtime libtest, request/output JSON files, schema 2 | 14 builds × 3 media choices × 4 workloads × 5 worker counts × 3 repetitions = 2,520 requested cells |
| Logging | Standalone comparison CLI and crash-test libtest | Six comparisons (nine rows each), 18 subsequent inspect/recovery processes, two crash qualifications |
| Offset/table | Standalone `relocate` example and lib/integration tests | Both addressing builds on both media; four examples and eight test-harness invocations |
| Auxiliary probes | Three test executables per specialized probe build | Eight naming/resolver/encoding combinations, 24 test-harness invocations |

This is **42 GC builds and 5,880 measured GC trials**, plus 392 GC warmups.
The 5,040 ordinary-addressing trials retain their original recipe and case IDs.
`gc-moving` and `gc-moving-warmup` use the 14 ordinary offset profiles with the
ID suffix `-moving`, `moving_offsets=true` and an added `moving-offsets` feature.
Only Retained runs those profiles. There are 56 explicit unsupported
`moving-gap` rows for Reference (no direct-offset movement) and Parallel
(unavailable in moving builds); these are not substituted with another policy.

The moving trials use the same independent graph, array, scalar, alias, cycle
and reopen oracles and matched application work. They also require the driver's
actual `moving_offsets` and `collector_supports_moving_objects` flags. Moving
capability is true for all table collectors and for Retained moving offsets,
and false for ordinary offset collectors. Retained's selected C can still run
synchronously and cause a long public call/admission closure. Those latencies
are measured and retained; no transaction-progress or low-latency condition
removes a valid synchronous moving result. The natural recipe still requests
interleaving, and commits not admitted during GC run afterward as matched work.

The CC runner uses the features and policy names from
`scripts/transaction-cc-bench.py` during build. It executes the resulting libtest
directly, with one requested cell per process so every case has its own raw
output and resumable identity. Its internal repetition is zero; the campaign's
`r1/r2/r3` identity distinguishes independent processes. Warmup is 100 ms and
measurement is 500 ms, matching that script's quick recipe. Tfunc controls are
disabled explicitly. This is the existing host contention workload, not a
many-mutator Wasm GC test. All CC cases, including 1/2/4/8-worker cases, use
affinity 0–15 and memory node 0. The server setup places physical CPUs 0–27 on
NUMA node 0, so its 16-worker cases fit this placement. They are planned for
execution. Only an actual availability problem (for example a CPU quota reported
by the driver) can produce an `unsupported` skip, with the raw reason retained;
a skip when the driver reports sufficient parallelism fails validation.
Successful CC records must carry the actual schema-2 CellMetrics: a requested
500 ms measurement, positive effective duration, finite nonnegative rates,
counter/throughput consistency, valid attempt identities, zero unexpected errors,
and a GC policy matching the driver header. Fairness, GC, version, percentile,
schedule and restore fields are required according to the schema. Empty metrics
fail validation. `anomalous_conflict=true` remains a passed measurement with an
explicit report flag; it is not grounds to discard a cell. Resume rechecks both
the metrics and positive libtest completion output.

Standalone Zero/Redo/Undo results never become native GC configurations. The
logging comparison has two fixed records and indexed finding only. Its commit,
lookup and abort CSV counters are preserved. Recovery uses the supported
`inspect` command and validates `[92, 208]`; its process wall time includes
startup, placement observation, opening, checking and printing. Internal recovery
latency is marked unavailable. Crash tests remain qualification, separate from
those timings.
Native DaxPmem/GC combinations, native Redo/Undo combinations and unavailable
moving-offset combinations retain explicit ledger rows. Native PMem checks
remain `not-yet-run` in this runner; an existing qualification attestation does
not fabricate a new benchmark result for them. Supported Retained moving-offset
cases are included in default execution and become passed/failed with evidence.
The eight probes qualify models; they are not runtime policy substitutions.

## Freeze and build

Prepare source trees with the relative layout required by the existing Cargo
patches: `src/` and its sibling `wasm-tools-transaction/`. Freeze the final
source only after concurrent edits finish. From the final source checkout:

```sh
gc_dir=experiments/transaction-components/gc-comparison
python3 "$gc_dir/all_components_build.py" freeze \
  --wasm-tools /absolute/wasm-tools-transaction \
  --output /absolute/final-source-freeze.json

bash "$gc_dir/remote_build_all.sh" \
  --wasm-tools /absolute/wasm-tools-transaction \
  --freeze /absolute/final-source-freeze.json \
  --workspace /absolute/NEW-all-components-build
```

Freeze requires real Git checkouts and records actual revisions, dirty status,
tracked/nonignored untracked file hashes, internal symlinks, package lockfiles
(including ignored lockfiles), and local Cargo configuration. It rejects
external symlinks. The freeze must live outside both source trees. A copied
source archive can subsequently be built against that freeze; preserve internal
symlinks and every inventoried file. The freeze operation does not package or
transfer the sources. The build workspace must be fresh and outside both trees.

The helper uses `--locked --no-default-features`, exactly one `cc-*` GC feature,
optional `mvcc`/`offsets`, and no moving-offset feature for the 28 ordinary GC
builds. It additionally synthesizes 14 offset builds across all CC/visibility
pairs with `moving-offsets`, for 42 GC executables in total. The forwarding
feature must select both `offsets` and `wasmtime/transaction-gc-offset-moving`.
It preserves every build failure and attempts the remaining profiles.
Each executable is copied before the next feature build can overwrite it.
`build.json` records complete commands, features, rustc verbose version and
executable hash, Cargo version, actual executable hashes, lock hashes, source
freeze hash, build logs and relevant environment. The enforced default
`RUSTFLAGS` is `-C target-cpu=native`; encoded Rust flags are removed. Standalone
packages build from outside the checkout with a separate Cargo home. Sources
are reverified after building. An incomplete build cannot be used; a finished
build containing failed profiles can be run so those unavailable executables
get failed trial rows rather than disappearing.

## Qualification gate and execution

Supply an operator-reviewed JSON attestation with this structure, using the
actual freeze and evidence hashes. Relative evidence paths resolve against the
attestation directory. Both evidence lists must be nonempty; hashes are checked.
This binds the gate to the final source, not the old baseline revision.

```json
{
  "source_freeze_sha256": "SHA256 of final-source-freeze.json",
  "final_gc": {
    "status": "passed",
    "evidence": [{"path": "final-gc-qualification.json", "sha256": "ACTUAL SHA256"}]
  },
  "pmem_debug": {
    "status": "passed",
    "evidence": [{"path": "final-pmem-debug.json", "sha256": "ACTUAL SHA256"}]
  }
}
```

```sh
python3 "$gc_dir/remote_all_components.py" run \
  --workspace /absolute/NEW-all-components-build \
  --output /absolute/NEW-all-components-results \
  --nvme-dir /absolute/owned-nvme-directory \
  --optane-dir /absolute/owned-optane-directory \
  --qualification /absolute/final-qualification.json
```

Data directories must already exist, belong to the invoking uid, have no symlink
components, and occupy distinct mounted filesystems. NVMe ancestry is checked
with `lsblk`; Optane requires an XFS mount with `dax` or `dax=always`. Mounts,
block-device ancestry, affinity, CPU and NUMA inventory are saved. File writes
on DAX remain file-backed measurements, not native CLWB/SFENCE evidence.

All GC suites, including moving offsets and warmups, retain
`numactl --physcpubind=0-7 --membind=0` to match the
baseline. **Every CC case** uses `numactl --physcpubind=0-15 --membind=0`, across
all five worker counts, policies, visibility modes and media. Compare CC results
within that consistent placement; the different CPU allocation across GC and
CC suites must be disclosed in cross-suite reports. Logging, offset and probes
use CPUs 0–7/node 0. All jobs remain serialized.

The plan and campaign identity record placement by suite and by executable case.
A small Python launcher runs after `numactl`, saves its actual CPU affinity and
`numactl --show` output (including memory binding), then execs the exact driver.
Each process's `*.placement.json` is hashed alongside its raw streams. Missing
or mismatched CPU/memory placement fails the case and is rechecked on resume.
`coverage.json.suite_placements` records required placement and observed values
per suite. Observation happens before the native driver starts; its internal
measurement intervals are unchanged. Process wall time includes this launcher.

Advisory locks cover the build workspace, result directory and both data
directories. Use dedicated directories and avoid unrelated server workloads.
The deterministic shuffled order is frozen in `planned-cases.json`. Each
attempt gets a fresh owned store and TMPDIR under its selected medium. Volatile
cases place incidental temporary files on the designated NVMe directory.
No stores are deleted automatically; provision space and inspect retained
stores before manual cleanup. The GC driver's successful temporary stores are
removed by its existing TempDir lifecycle.

Repeated invocation resumes the same campaign and skips terminal passed or
unsupported cases. Failed/interrupted attempts are preserved and skipped unless
`--retry-failed` is specified, which creates a new attempt and store. Resume
rejects changed binaries, source, build manifest, runner, plan, gates, mounts or
raw evidence. All GC suites are selected by default. For GC-only execution use
`--suites gc-warmup,gc-moving-warmup,gc,gc-moving`; `cc,logging,offset,probes`
selects the other executable suites without removing any suite from coverage.
`--timeout` defaults to 900
seconds per process; timeout/interrupt kills its process group and retains raw
streams. GC success requires exact compiled Debug components, recipe/media
parameters, independent graph/scalar/alias/cycle/reopen oracles, marked bounds,
precision cleanup, matched transaction work, unavailable-window accounting and
nonnegative chunk-entry counters. The two moving/capability booleans are
mandatory for ordinary and moving results alike. Missing fields fail validation.

`attempts/CASE-ID/NNNNNN/` is the authoritative resumable ledger. It contains
commands, request files, byte-preserving stdout/stderr, timings, exit statuses,
hashes and terminal results. `coverage.json` is a regenerable checkpoint (every
25 completed cases and at invocation end), with every failure/gap retained.
An invocation's zero exit status means its selected executable cases are passed
or explicitly unsupported; inspect `coverage.json.complete` for whole-campaign
coverage. Remaining native PMem checks keep it false even after all admitted
ordinary and moving GC trials have passed.

```sh
python3 "$gc_dir/remote_all_components.py" status --output /absolute/NEW-all-components-results
(cd "$gc_dir" && python3 -B -m unittest -v test_remote_all_components)
bash -n "$gc_dir/remote_build_all.sh"
```

The Python harness exercises all GC oracle permutations, exact-feature build
recipes, all 840 moving trial oracles, moving flag/capability rejection,
synchronous moving residuals, component/chunk/schema rejection,
CC metric equations/rates/policy/anomaly validation, uniform CC placement at every worker
count, 16-worker acceptance, actual availability errors, observed CPU/NUMA
placement and resume verification, source/evidence hashes,
timeouts, retained failures, retries, interrupted attempts and resume tampering.
It uses fixture executables and mocked execution, never Cargo or remote media.
