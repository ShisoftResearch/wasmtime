# Persistent GC milestone 1 measurements

This sidecar drives the **existing public Store API** and config/report, adds
test-only mapping I/O and internal object-table observations, and uses the existing
`serde_json` and `tempfile` dev-dependencies. It changes no collector, storage
format, or Cargo manifest. It is an ignored measurement
test, not a performance assertion in the normal suite. Python scripts require
Python 3.11+ and use subprocess argument arrays with no shell evaluation.

## Parent module hook

After preserving the baseline, add precisely this beside the existing integration
test declaration in `crates/wasmtime/src/runtime/transaction/mod.rs`:

```rust
#[cfg(all(test, feature = "cranelift", feature = "gc", feature = "wat", unix))]
mod durable_gc_measurement_tests;
```

The enclosing transaction module is already feature gated. The exact test name is
`runtime::transaction::durable_gc_measurement_tests::durable_gc_measurements`.
The sidecar deliberately does not install that hook itself.

## Run the saved baseline, then the candidate

From the worktree root, with a new output filename each time:

```sh
python3 tests/transaction_gc_measurements/run.py --ledger /tmp/gc-baseline.jsonl
python3 tests/transaction_gc_measurements/run.py --ledger /tmp/gc-baseline-mvcc.jsonl --features transaction-mvcc
```

After the parent's next implementation, run the same command and settings with
`--ledger /tmp/gc-candidate.jsonl`, then compare:

```sh
python3 tests/transaction_gc_measurements/compare.py /tmp/gc-baseline.jsonl /tmp/gc-candidate.jsonl
```

The runner invokes the equivalent argument array for:

```sh
cargo test -p wasmtime --lib --features transaction,cranelift,wat,gc-copying -- runtime::transaction::durable_gc_measurement_tests::durable_gc_measurements --ignored --exact --nocapture --test-threads=1
```

`--release` selects release builds. Keep build flags, toolchain, environment,
filesystem, machine, and storage capacity consistent across runs. `--dry-run`
prints the command and environment overrides as JSON without running it. An
unwired module may yield a successful zero-test libtest exit; the runner rejects
that outcome because there is no complete matching ledger.

Select a subset with repeated `--case` flags or a comma-separated list. To run
one workload/size cell in a fresh process, invoke the runner with one case and
one size, using a different output path for each invocation:

```sh
python3 tests/transaction_gc_measurements/run.py --ledger /tmp/gc-unchanged-32.jsonl --case unchanged_heap --sizes 32
python3 tests/transaction_gc_measurements/run.py --ledger /tmp/gc-churn-128.jsonl --case churn --sizes 128
```

Selection retains the canonical case order and original PRNG case indices, so a
selected cell has the same seed/mutation schedule as in an all-case run. Each
invocation uses one test process; selecting several cases/sizes shares that
process and its cumulative memory high-water mark. Single-cell runs still include
engine/module compilation, setup, validation, and earlier rounds in the process high-water mark.

A saved libtest binary can also be run without recompilation:

```sh
python3 tests/transaction_gc_measurements/run.py --ledger /tmp/gc-saved.jsonl --test-binary /absolute/path/to/wasmtime-test-binary --binary-source-commit SAVED_BASELINE_COMMIT
```

That commit is explicitly a **user-supplied build label**. Execution-time HEAD
and tool versions do not prove which source/toolchain built a saved executable.
The runner records its binary hash and the harness records its compiled relevant
features. Keep the executable and its original build command/commit together.

## Workloads and semantics

One entry point runs seven cases at each default size **32 and 128**, with one
separately recorded setup collection followed by three measured rounds. Every
case gets fresh storage and one seed transaction. The original six cases have
`size` distinct self-linked nodes, one persistent reference array, and an anchor
alias to node zero. Node zero survives all rounds in those six cases. The appended
`cycle_graph` case uses a separate module described below; the original module,
case indices 0..5 and SplitMix64 schedules remain unchanged. All values, null slots, self identities,
array length, and persistent root aliases are checked before/after each measured
collection and after closing and reopening the Store. Reopen time covers only
`open_transaction_storage`; instantiation/validation are outside that timer.

| Case | Change before each measured collection |
| --- | --- |
| `unchanged_heap` | None; repeat collection of the same live graph |
| `few_updates` | Update two distinct seeded indices by default, preserving identities |
| `root_removal` | Clear successive disjoint groups of array references; by the last round only node zero remains |
| `churn` | Replace every node except zero; stable live count, accumulating allocation history |
| `large_roots` | No mutation; add `size` actual persistent globals aliasing the array's nodes |
| `large_array` | No mutation; array length is `size * 16`, with extra slots aliasing node zero |
| `cycle_graph` | N-node directed ring: intact aliases, retain through alias only when rounds >= 3, then drop the whole ring |

The original non-large-array cases have array length `size`; `cycle_graph` has
`array_length = 0` and no persistent reference array. Persistent root slots number
two normally, or `size + 2` for large roots. Removed/replaced nodes contain self
cycles, so dropping an array edge exercises reachability. Read-only guest
validation and reopening happen outside the GC timer but may affect caches and
backend state; keep this protocol identical in comparisons. No host object
references are retained by the harness. A completed row is emitted only after
reopen checks pass. The PRNG is SplitMix64 with fixed wrapping arithmetic; initial
values use the low 32 seed bits XOR the index, and each mutation is in the ledger.

**Sparse numeric IDs are unsupported** through the current public API: it
neither selects nor exposes durable numeric IDs. The header records that status
explicitly. Churn exercises allocation history but does not assert ID sparsity.
This remains a milestone-1 qualification gap; a future private-backend fixture
must supply and validate genuinely sparse numeric identities.

## Scale and budgets

All environment variables have prefix `WASMTIME_GC_MEASURE_`. Runner flags such
as `--array-factor` override the corresponding variable `ARRAY_FACTOR`.
Unspecified flags inherit the environment; the effective settings are recorded.

| Variable | Default | Meaning |
| --- | --- | --- |
| `SIZES` | `32,128` | Comma-separated distinct node counts, each >= 2 |
| `CASES` | All seven cases | Comma-separated distinct case names; runner `--case`/`--cases` may repeat |
| `ROUNDS` | `3` | Measured collections per case after setup |
| `SEED` | `1` | Unsigned 64-bit deterministic workload seed |
| `UPDATES` | `2` | Few-update count, capped at `size - 1` |
| `ARRAY_FACTOR` | `16` | Large-array length multiplier |
| `LOG_BLOCKS` | `256` | Initial log capacity in 512 KiB blocks; current API does not grow it |
| `SLICE_BYTES`, `SLICE_WORK` | API defaults | Per-slice budgets |
| `SLICES_PER_BATCH` | API default | Scan slices per durable batch |
| `METADATA_CACHE_BYTES` | Unset: `None` | No default dirty-buffer RAM cap; an explicit byte value selects an experimental limit. JSON records `null` when unset. |
| `METADATA_WORK` | API default | Graph-work limit between durable metadata publications; unchanged by the RAM setting. |
| `MAX_SLICES` | `0` | Per-invocation slice limit; zero means unlimited |
| `MAX_CALLS` | `100000` | Fail if a collection needs more invocations |
| `STORAGE_DIR` | OS temporary directory | Existing parent for per-case temporary storage |
| `LEDGER` | Required for direct test execution | New JSONL output path |

For example, scale node counts, array length, and log capacity together:

```sh
python3 tests/transaction_gc_measurements/run.py --ledger /tmp/gc-large.jsonl --sizes 1024,4096 --array-factor 64 --log-blocks 2048 --max-slices 64 --release
```

These are opt-in sizes, not promised capacity/performance bounds. Huge generated
root modules can hit engine limits or compile slowly; fixed-capacity logs can
exhaust. Storage is temporary and removed when each case finishes or unwinds.
Use `--storage-dir` to select the filesystem being measured. There is no
cache-flushing/device-reset protocol, and timing is descriptive and noisy.

## Ledger and measurement limits

Schema 5 JSONL has a `run` header, one `setup` row per selected case/size, `measurement`
rows keyed by case/size/zero-based round, one `scenario_complete` row per selected
case/size after all rounds and final Store closure, and a final `complete` sentinel. A
partial ledger is failure evidence, never a successful benchmark. Files are
created exclusively and never appended to or overwritten.
The default seven-case run requires exactly **42 measurement rows and 14 scenario summaries**.
Explicitly selecting the original six cases retains 36 rows and 12 summaries.
For a subset, required counts are cases × sizes × rounds and cases × sizes,
respectively. The validator checks summary keys/counts, per-call deltas and
aggregates, and that all GC snapshots progress monotonically within their
scenario's before/after counters. Comparisons require schema 5 and the same
effective configuration; historical schema readers are not retained.

The header records seed, effective workload/GC config, execution-time commit and
dirty status, relevant compiled features (including MVCC and CC policy), debug
assertions, OS/architecture, and binary path. The runner adds exact argv, requested
features/default-feature choice, execution-time tool versions, tracked diff hash,
harness/runner and separate cycle-module hashes, selected build environment overrides, and optional
saved-binary hash/build label. Full compiled
feature enumeration is unavailable and explicitly null. Untracked source file
contents other than the harness, cycle module and runner are not covered by the
recorded source hashes.
Build environment provenance includes `CARGO_NET_OFFLINE`, `CARGO_BUILD_JOBS`,
and `CARGO_TARGET_DIR`, as well as the recorded Rust flags/profile overrides.

Every collection records each public API report and the sum of invocation times,
slices, manifest publication batches, metadata payload bytes, copied object
records/bytes, and retired chunk **events**. Chunk IDs are preserved per call;
counts are not converted to bytes or deduplicated across chunk reuse. Metadata
bytes exclude framing, allocator/block metadata, relocation decisions, and object
copies. Copy bytes are encoded object-record bytes. Neither is total I/O.
Current schema 5 removes the obsolete object-directory counters together with
that subsystem. The runner accepts schema 5 only. Historical measurements and
their matching readers remain available in Git history; the current harness
does not read or convert those older ledgers.

One `io_measurement::begin()` guard spans each complete case/size scenario,
starting before Store creation and ending after the final Store is dropped.
It stays active through seeding, setup collection, all mutations, validation,
measured GC calls, Store closure and reopening. Module compilation and temporary
directory setup precede the guard; temporary storage removal follows it. Each GC
invocation takes cumulative snapshots without opening a nested guard.
`application_io.before/after` preserves
the snapshots; `delta` is their difference, and the collection's
`application_io.counters` sums only these **GC-call deltas**. The additional
`scenario_complete.application_io` has whole-scenario `before/after` snapshots
and `counters` equal to their difference, including setup, mutations, validation
and reopen activity. GC-call totals are a subset of whole-scenario totals and
must not be added to them. These measure actual
**FileBackedMapping application requests and operation completions**, separately
from encoded payload and file-size/allocation snapshots. Both attempts and
successes are recorded, including requested write/read bytes, requested flush
bytes, page-expanded flush bytes, actual msync calls, and data/all fence calls.
Exact msync syscall argument bytes are also preserved separately from rounded
effective page coverage.
Flush page expansion is repeated coverage, not unique dirty bytes or device
writes. Successful mapped reads mean range exposure, not callback success or
device reads. Overlapping writes count repeatedly. All writes are `Unclassified`;
there is no claimed allocator-versus-payload attribution.

The fixed observer registry enrolls mappings first touched on the guard thread,
including mappings created before the guard, and follows those mappings across
threads. Unrelated mappings are excluded; worker-only mappings never first used
on the owner thread are unsupported. Registry capacity/overflow and counter
overflow are explicit. DAX operations are excluded and counted as exclusions;
device bytes, other backends, and filesystem operations such as create/truncate,
directory sync, or scratch-file I/O remain unsupported. These counters are not
total application/filesystem/device traffic. Registration and locality history
are **continuous throughout each scenario**, resetting only between scenarios.
Adjacent/nonadjacent/backward/previous-overlap transitions and mapping switches
in a GC-call delta count events whose current operation is inside that call;
their predecessor may be in setup, a mutation, validation, or a reopen outside
the call. These are not isolated intra-GC locality statistics. Whole-scenario
registrations count enrolled mapping identities; repeated reopens can create
new mappings of the same file. The observer adds
locking/counter overhead to the API timer, so compare runs with the same observer.

File snapshots immediately before/after a complete collection list all regular
files in its private storage directory, including the module manifest. Logical
bytes are `st_size`; allocated bytes are Unix `st_blocks * 512`. An unused,
lazily created memory file may be absent. These are filesystem capacity snapshots,
**not writes**, device traffic, required live data, or retained obsolete data.
Copy-on-write, compression, delayed allocation, and sparse-file behavior depend
on the filesystem. Scratch files outside the storage directory are not counted.

Linux memory snapshots read `/proc/self/status` `VmRSS` and `VmHWM`, converting
the kernel's kB to bytes with a factor of 1024. They bracket each GC API call and
also follow reopening, with initial/final snapshots in the ledger. `VmRSS` is a
point-in-time, kernel-reported process resident-set estimate; `VmHWM` is the
**cumulative process high-water mark since process start**. They include JIT
compilation, application data, mapped files, setup/validation, harness allocations,
prior cases, and other threads. A difference in HWM is only a change in that
cumulative watermark, never the current call's isolated peak. No GC-component
peak or allocator attribution is claimed. On non-Linux systems or inaccessible
`/proc`, these metrics are null/unsupported; absent fields remain null.

`store_objects_before/after` and reopen observations read the internal
`ObjectTable::live_count()` and `slot_count()` without scanning or materializing
objects. `resident_object_table_live_count` counts installed live object-table
slots in this Store, including volatile/workspace objects if present. It does not
count the entire durable directory or other Stores. `object_table_slot_length`
includes the table's historical/dead slot address space, so it is not a resident
object count. Both are counts, not heap allocation bytes or RSS. The configured
metadata cache budget is recorded only as configuration and never substituted
for measured process memory.

Device write bytes, GC-component peak memory, page reads, replay counts, retired
bytes, required live bytes, obsolete retained bytes, and separate mark/cut
payload counters remain explicit **null/unsupported** in the header. No file-growth,
cache budget, or allocation delta substitutes for those measurements.
The comparison script requires identical effective settings, compiled relevant
features, build mode, platform, and mutation schedules, and reports per-round
payload/copy/work/timing changes and final storage capacity differences. It does
not impose performance thresholds or claim a statistically significant speedup.
When runner provenance is present, the harness/cycle-module hashes and recorded build environment
must also match. Custom Cargo configuration and unrecorded environment remain the
operator's responsibility; preserve the original build command with saved binaries.
The comparer also reports directory page/payload/reuse deltas, all application
I/O counter deltas, last-call process RSS/cumulative HWM, and installed live-slot
counts. Its `comparisons` contain the GC-only measurements;
`scenario_comparisons` separately compare the whole-scenario I/O totals and final
file capacity. It rejects observer registry/counter overflow and differing support flags.
Unsupported memory metrics stay null. HWM comparisons are between cumulative
process watermarks, never attributed to the current GC call or component.

## Phase timing (schema 5 only)

The current reader rejects every schema other than 5. Existing schema-4 evidence
must use the frozen historical validator captured with that evidence; there is no
conversion or compatibility reader in the current scripts. A saved schema-4 binary
cannot produce a schema-5 measurement. Saved-binary execution records Cargo
version as null and invokes no Cargo command.

Every setup, measurement, scenario summary and final completion record has
`timing = {elapsed_ns, phase_ns, accounted_ns, residual_ns}`. Sibling `phase_ns`
values are disjoint; their sum is `accounted_ns`, and `elapsed_ns` equals that sum
plus `residual_ns`. Residuals retain timing/bookkeeping gaps rather than assigning
them to GC or validation. Timers surround whole phases; there are no per-element
timers and no changes to workload checks or runtime array reads.

Setup phases cover graph generation, module compilation, temporary storage and
observer setup, Store construction, storage creation, instantiation, seed call,
expected-model construction, validation before setup GC, the complete collection
wrapper, and validation after setup GC. Each measured round separately covers
mutation/model updates (including the empty case dispatch for unchanged cases),
pre-GC validation, the complete collection wrapper, post-GC validation, Store
destruction/construction, storage open, post-open observations, reinstantiation,
and reopen validation.

`gc.elapsed_ns` is the sum of GC API invocation durations, **nested inside** the
`collect_wall` phase; never add the two. Collection-wrapper overhead includes
storage/proc/object-table observations and report construction around those calls.
`reopen_elapsed_ns` is exactly the round's `storage_open` phase; it excludes
reinstantiation and validation.

Scenario phases contain the entire setup, the sum of round durations, their
separate ledger emission/remaining observation work, final Store destruction,
final I/O/storage/memory observations, and temporary-directory cleanup. Scenario
elapsed includes graph/module preparation and cleanup; its scope is wider than
the continuous application-I/O guard, which still begins before Store creation
and ends after final Store destruction. Final storage/memory snapshots are taken
before cleanup. Cleanup uses the same best-effort `TempDir` destruction as before.
The scenario's own summary emission is outside its timing and inside the run's
`cases_including_summary_emission` phase. The run also times settings/header and
engine creation. Its final completion-record construction/emission and process
teardown are outside the reported run timing; external process wall time still
includes them. Sum each level separately: setup/round details are nested within
scenario totals, and scenario totals are nested within run totals.

For each of the original six cases, validation records `slots_checked`,
`non_null_slots` and `guest_calls`.
These count successful host-to-guest calls from `verify`, not internal Wasm calls,
decoded elements or allocated bytes. Validation checks array length, each slot's
nullness, each non-null value/self identity, and two root checks. Thus calls equal
`slots_checked + non_null_slots + 3`; large-array alias slots are checked in full.
For 512 nodes with factor 16 and three rounds, the 11 passes check 90,112 slots
and make 180,257 guest calls. The reader checks these counts against workload
dimensions, phase sums/residuals, nested GC/open timing and parent/child timing.
The comparer reports setup, round, scenario and run phase differences separately
and requires identical validation work counts.

Script schema checks (no Cargo):

```sh
python3 -B -m unittest discover -s tests/transaction_gc_measurements -p 'test_*.py'
```

Validate a focused small saved-binary run before repeating the scale matrix:

```sh
python3 tests/transaction_gc_measurements/run.py --test-binary /absolute/path/to/new-schema5-binary --binary-source-commit BUILD_LABEL --ledger /tmp/gc-phase-small.jsonl --case large_array --sizes 2 --rounds 1
```


## Directed multi-node cycle workload

`cycle_graph` is appended at canonical case index 6. It uses the separate
`durable_gc_measurement_tests/cycle_graph.rs` guest and no persistent reference
array. Exactly N >= 2 distinct nodes have `value`, `self` and `next` fields;
`next` forms one directed N-node ring. Two persistent globals alias its single
entry node. There are only N live objects, not N+1 for an array. The original
six-case guest and mutation schedules are unchanged.

The seed transaction builds the ring using node references in guest locals,
then closes the final `next` edge to the first node and installs both aliases.
No host-held object references or extra per-node persistent roots keep nodes
alive. A read-only guest `inspect` traverses the ring and returns seven scalars:
root mask, visited count, all-values-exact flag, all-self-identities flag,
early-entry-return count, final-entry-identity flag and shared-alias-identity
flag. Every visited value is compared exactly with signed-low-32(seed) XOR
its traversal ordinal, not reduced to an XOR checksum. Values are distinct for
the supported ordinal range. Exact ordered values, no early entry return and
return to the same entry after N `next` edges establish the intended N-node
ring; self links alone cannot satisfy the checks. A null intermediate edge
traps, and a short/incorrect cycle fails values/early-return/closure checks.
The harness keeps only the scalar result. Validation never reads a whole guest
array, and requires one host-to-guest call per validation pass.

The setup collection validates the intact ring before and after GC. With the
default three measured rounds, round 0 keeps both aliases (root mask 3), round 1
clears the primary anchor but retains the shared alias (mask 2), and round 2
clears the remaining alias (mask 0). Model live counts are **N, N, 0**. Longer
runs repeat alias-only retention until the final round; two rounds cover both
aliases then whole-cycle removal. `cycle_graph` requires ROUNDS >= 2. Selecting
only the original six cases still permits a one-round smoke run; all-case
ROUNDS=1 now gives a clear error because it includes the cycle case.

Each round validates before/after collection and after closing/reopening the
Store. Final GC marked count and resident object-table live count must equal
the model, as must live counts immediately after open and after reinstantiation/
validation. Thus dropping the last alias checks actual collection and rooted
recovery of an unreachable multi-node cycle, including an empty resident table.
The ledger's expected live count is not merely a descriptive label.

Schema remains 5 with a strict case-specific `cycle_model` and validation shape.
The model records ring size, exact expected reachable count, root mask, signed
seed and `persistent_reference_array = false`. Root transitions and expected
counts are independently derived by the reader from case/size/round/settings;
incorrect marks, reopened counts or mutation schedules reject the ledger.
Comparison requires matching cycle models, validation work, settings and source
provenance. These records do not expose or claim numeric persistent ObjectIds.

For a nonempty validation pass, counters are N `nodes_visited`, N `value_checks`,
N `self_identity_checks`, N `next_edges_followed`, N-1 `early_return_checks`,
one `closure_identity_checks`, two `root_slots_checked`, one
`shared_alias_identity_checks` when both globals are present (otherwise zero),
and one `guest_calls`. Counters derive from the returned visited count and the
fixed per-node operations in the guest. Root-slot count means distinct root
bindings checked, not total global-load instructions. For an empty pass,
node/edge/closure/alias-identity counters are zero while root-slot count remains
two and guest-call count remains one. Cycle/closure/alias-only semantic evidence
is explicitly null where no such observation occurred; an empty graph is not
labelled a measured cycle closure. With three rounds there are 11 verification
passes, eight N-node traversals and three empty checks, for **8N node visits
and 11 guest calls** total. Mutation and seed calls are outside those counters.

A focused parent-built binary run (no Cargo invocation by this saved-binary
command) is:

```sh
python3 tests/transaction_gc_measurements/run.py \
  --test-binary /absolute/path/to/new-cycle-binary --binary-source-commit BUILD_LABEL \
  --ledger /tmp/gc-cycle-small.jsonl --case cycle_graph --sizes 2 --rounds 3
```

Run the focused small case before scale measurements. Python synthetic ledger
checks validate reader/comparer rejection behavior; they do not establish that
the Rust guest parsed, ran, collected or reopened correctly. Runtime execution
and default/MVCC validation are performed separately by the parent. No native
Wasmtime/WasmGC collector behavior is modified by this workload.

## Sustained physical reuse qualification

`runtime::transaction::durable_gc_measurement_tests::physical::stress::durable_gc_physical_stress`
is a separate ignored test with the `transaction-gc-physical-stress-v1` ledger.
The original schema-5 reader does not validate this format. Run from the worktree
with a new ledger path, using the same offline/shared-target environment as the
library checks:

```sh
WASMTIME_GC_MEASURE_LEDGER=/tmp/gc-physical.jsonl \
WASMTIME_GC_MEASURE_SIZES=4,8 \
WASMTIME_GC_MEASURE_ROUNDS=40 \
WASMTIME_GC_MEASURE_LOG_BLOCKS=128 \
WASMTIME_GC_MEASURE_MAX_SLICES=16 \
WASMTIME_GC_MEASURE_STRESS_BACKENDS=file,multi \
cargo test -p wasmtime --lib --offline -j4 --features transaction-mvcc -- \
runtime::transaction::durable_gc_measurement_tests::physical::stress::durable_gc_physical_stress \
--ignored --exact --nocapture --test-threads=1
```

Remove `--features transaction-mvcc` for default. Set
`WASMTIME_GC_MEASURE_STORAGE_DIR` to an existing directory on the intended test
filesystem. Without it, tempfile chooses the system temporary directory, which
can be tmpfs. Record the actual filesystem: tmpfs results establish mapping and
reopen protocol behavior, not SSD latency or power-loss durability.

The four scenarios have fixed populations 4/8 and one/two file regions, each
with 128 blocks. One actual 4,096-element persistent array exceeds 64 KiB. The
multi-region fixture routes actual publications to both backings and uses the
production scan/materialization path with the checked module manifest. All slots
are checked before collection, after collection and after cold reopen. A guest
loop verifies the repeated anchor tail; the distinct head values, nullness, self
identity and root aliases retain host checks. Negative controls reject a wrong
value, null, equal-value/different-identity node, broken self-link and wrong length.

Require forty measurement rows and a qualifying `scenario_complete` per scenario,
plus the final `complete` record. A flushed prefix from a failed test is not a
completed qualification. Record actual Cargo commands, binary hashes and compiled
source hashes separately; execution-time HEAD/status alone cannot prove build
provenance.

Physical snapshots bracket every GC API call and inspect the existing mappings.
They count Free/Active/Sealed/Retired cells, current resident record extents and
actual object-table entries/cells. Metadata is a kind within allocation states,
not another state to add. Peaks are sampled at call boundaries, not instantaneous
internal peaks. The generation observer detects reuse of the same durable
incarnation/region/block. These are finite workload envelopes, not general disk
or RAM bounds.

Copy and certificate-reuse counters describe distinct operations. Installed
forget-only batches transfer omitted stream counts without creating new object
copies. Whole-scenario mapping I/O includes setup, mutation, validation, reopen
and GC; GC-call I/O is a nested subset. Do not add them. Requested writes, flush
coverage, filesystem allocation and actual device traffic remain separate metrics.
Process RSS/HWM includes the observer, guest and earlier scenarios. Component
allocation accounting and actual device traffic remain unmeasured by this test.
