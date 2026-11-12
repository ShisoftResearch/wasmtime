# Common native table/offset transaction harness

This standalone crate uses the same guest program and protocol for object-table
and physical-offset addressing. This comparison uses the already-shortened
baseline at `104234e8f31634fb77f21b2c3ad43b0d33e0115d` (the previous scoped reader),
an optimized direct-offset GC-native mutator runtime, and object-table addressing.
Earlier scoped-reader/shortening/eager-cascade evidence
is retained in its original snapshots and output directories. It uses public embedding APIs
only, with no runtime patches, test hooks, or chain-specific counters in the
harness. Revision comparisons apply to the complete revisions; changing the
harness addressing feature selects the runtime's existing representation.
The parent owns compilation, orchestration, source/binary hashes, results and
analysis. This harness has been formatted but has not been built or run by its
implementing worker.

## Interface

Every option takes a separate value. A representative invocation of the binary:

```text
wasmtime-offset-chain-comparison --phase all --data-dir /dedicated/empty/trial \
  --parents 1024 --updates 64 --reads 100 --repeat-reads 10000 \
  --trial 1 --log-blocks 512 --padding-fields 1 --label offset-mvcc
```

| Option | Default | Meaning |
| --- | --- | --- |
| `--data-dir` | required | Dedicated store directory, retained after the run |
| `--phase` | `all` | `all`, `fresh`, `reopen`, or `gc` |
| `--parents` | 1 | Distinct parents sharing one child; zero is supported |
| `--updates` | 64 | Exactly this many committed increments in fresh/all; expected persisted history length in reopen/gc |
| `--reads` | 100 | Separate native read transactions **per path**, excluding the extra first-alias call |
| `--repeat-reads` | 10000 | Iterations inside each of three additional single-transaction guest calls |
| `--trial` | 1 | Positive trial label; does not seed random behavior |
| `--log-blocks` | 512 | Initial capacity in 512 KiB blocks; ignored by Open |
| `--padding-fields` | 1 | Immutable i64 fields per parent, in addition to its child edge |
| `--label` | `unlabelled` | Parent-supplied revision/profile label, not independently verified provenance |

Bounds: parents 0..16384, updates/reads 0..1000000, repeat-reads
0..10000000, padding-fields 0..64. Zero reads disables the separate-transaction
loops; the first alias check still runs when parents > 0. Zero repeat-reads
disables repeated calls. Alias measurements are null/empty for zero parents.
There are no warmup updates or additional measured commits.

`--updates 0` is an explicit seeded-current-version control: seed creates the
same graph with value 7, and no update export is called. All read, alias, reopen,
full graph and GC oracles still run. `writes.commits`, native write count and
total duration are zero, the write sample vector is empty, and p50/p95/max are
null. Per-update report values are N/A. Setup still creates storage and commits
the initial seed, and GC later writes its own records. Linux writeback accounting
can include delayed setup effects; absence of update calls does not imply zero
whole-process I/O.

With zero updates the seeded child has one published version, so existing
`repeat_child` measures a warm current-version fixed-field loop. The additive
`reads.zero_history_repeat_child` and `reopened_reads.zero_history_repeat_child`
fields bind that exact existing call's duration/checksum; they do not add a second
call. They are null for nonzero histories, or when repeat reads are disabled.
`fixture.read_case` is `seeded-single-version` for zero updates and
`post-update-alias` otherwise. No latest offset is extracted or forced. A
post-update read through the child pglobal can still carry an old physical word;
the existing direct-child metric must not be relabelled as a newest-pointer read.
The WAT, loop, field, padding and seed protocol remain identical across variants.

The additional `repeat_child_precast` export casts the child once into a
`(tref null read $Child)` local before entering its loop. The loop then performs
only the fixed scalar field read, checksum arithmetic and control flow; it does
not perform `tglobal.get`, `tref.cast_read`, array lookup or modulo per iteration.
The entire batch still includes its one cast and transaction boundary. Its
duration/checksum appears at `reads.repeat_in_one_transaction.child_precast`
and the corresponding `reopened_reads` path. The checksum uses the same exact
formula as the original repeat calls. A one-iteration initial warmup is outside
timed reads, and each measured precast batch runs after the original alias/child
batches so the first historical-alias timing stays first. The new batch is
covered by the read-phase `/proc/self/io` delta. This is a hot fixed-field control,
not an instruction-only load measurement or a forced newest-offset read.

`all` and `fresh` require an empty directory (created if absent). Neither
overwrites or deletes storage. `all` performs creation, seed/read warmup,
initial oracle, host-parent capture, timed writes, reads, full oracle, Store
close/reopen, recovery/read measurements and oracle, quiescent GC and oracle,
then a second close/reopen and oracle. `fresh` stops after the first oracle
following writes/reads. `reopen` performs Open, reads and oracle without GC.
`gc` performs Open, reads and oracle, GC and oracle, and reopen/oracle.

For separate-process reopen/gc, supply the same parents, padding, updates and
visibility and addressing profile as creation. Each addressing/profile trial
needs its own fresh data directory. Open uses the same compiled module; this is
a storage compatibility check within one revision and profile, not a
cross-representation or cross-revision file-format test.

## Build contract

The dependency has defaults disabled. Fixed Wasmtime features are `anyhow`,
`std`, `runtime`, `cranelift`, `wat`, `gc-copying`, `transaction-gc-retained`, and
`transaction-cc-lockbased`. Select exactly one harness addressing feature:

| Harness feature | Runtime addressing | Parent build feature flags |
| --- | --- | --- |
| `offset` (default) | `PersistentOffset`; enables `wasmtime/transaction-address-offset` | `--no-default-features --features offset` |
| `table` | `ObjectTable`; leaves the runtime offset feature disabled | `--no-default-features --features table` |

Add `mvcc` to either feature list for `wasmtime/transaction-mvcc`, for example
`--no-default-features --features table,mvcc`. Both addressing tags together,
or neither tag, fail at compile time. Table builds must disable the default
offset feature. Before engine creation or storage access, the executable checks
the actual `TransactionBuildComponents::compiled().addressing` against the
harness tag; dependency feature unification must not silently turn a table build
into an offset build. No payload history or address index is added to offset
mode by this selection.

For `baseline-offset`, use `offset` or `offset,mvcc` against pinned runtime
`104234e8f31634fb77f21b2c3ad43b0d33e0115d`. This baseline already includes
the previous scoped-reader fast path and shortening. The default reference root
is the fresh sibling worktree `.worktrees/offset-mutator-fastpath-control-2026-11-12`;
the parent creates it, and
the builder overlays only this common harness. For `optimized-offset` use the
same flags against the modeled and native-validated optimized runtime. The
parent records both runtime revisions and any implementation feature flags.
For the object-table control use `table` or `table,mvcc`, preferably against the
same runtime revision as the optimized offset build. This control is the
object-table implementation, not the historical eager-cascade offset revision.
Do not start performance work before the parent confirms the modeling and
native validation gates have passed.

The control package may already contain the tracked baseline harness. The
builder replaces only its benchmark `Cargo.toml`, optional `build.rs`, `src/`,
`fixtures/` and generated common `Cargo.lock`. Obsolete source/fixture files are
removed so Cargo cannot discover an old `src/bin` target or stale build script.
Other package files are retained. Runtime files outside this package are never
overlaid. The existing `source_identity` runtime guards remain in force, and the
complete common input inventory/hash mapping is checked in both packages before
and after every variant build.

Source guards recursively cover runtime `crates` (including runtime sys code),
Cranelift, Winch, Pulley, root source/manifests, model inputs under
`tests/transaction_gc_tla`, `.cargo` and Rust toolchain configuration, and any
root sys/sysroot/proto/prototype trees. Uncommitted changes in those paths block
the builder. These guards bind committed sources; the parent still owns and
verifies the model/native qualification evidence. Before building, the controller
requires identical rustc version details, selected sysroot and Cargo version
from both worktree directories. It rechecks that identity before and after each
profile build and records it in `build.json`, together with shared compiler
flags, wrapper/toolchain settings and target/profile environment overrides.
No guard runs a model checker or substitutes for the parent's gate.

Collector,
Cranelift Speed optimization, retained bytecode, GC budgets and store paths
are explicit and identical across profiles. No moving GC feature is enabled.
File-backed persistence behavior otherwise follows the public adapter defaults
in the linked revision; this is not a PMEM/Optane durability experiment.

The manifest repeats the repository's wasm-tools patches because the crate is
a separate workspace. All compared worktrees must use the same sibling
`wasm-tools-transaction` checkout. Use identical Cargo.lock, toolchain, release
flags and target CPU flags. Parent overlays only Cargo.toml, src, fixtures and
lock into the old worktree, and records all source/binary identities externally.
The release profile uses opt-level 3, no LTO, and 16 codegen units. No Cargo,
build or benchmark command is authorized to the worker without a parent slot.

## Fixture and oracle

Two real pglobals root one shared Child and an array of distinct Parents. Each
Parent has one immutable child edge and configurable immutable padding. Seed
allocates all objects in a native tfunc transaction. The child starts at 7.
Each update tfunc reads/increments only the child; it does not explicitly
rewrite a root, array or parent. The expected final value is `7 + updates`.
The graph has exactly `parents + 2` live object identities.

The WAT depends only on padding, not addressing, revision, MVCC, fan-in, trial, or
history length. Fan-in is a seed parameter. A template and deterministic substitutions
generate identical program text across all profiles. `fixture.wat_fnv1a64` is a
noncryptographic check on generated text; the parent records SHA-256 provenance.

The initial full oracle and read-export warmup precede capture of an independently
rooted Parent alias. The captured Parent is kept across all measured updates;
its child edge is not dereferenced again until post-history reads. It is released
before Store close or GC. Host rooting conversions occur outside the call timer.
With zero parents there is no host Parent alias.

After writes, the first native read follows the unchanged program-level
`pglobal array -> Parent -> Child` path before any verifier or other guest read
can prime that path. The next check reads via the old host Parent alias. These
two observations are ordered, not independently cold measurements. Subsequent
separate transactions cycle through parent indices and read the direct child.
The repeated alias export varies its array index inside its loop. All three repeat
exports accumulate every loaded value plus the iteration index and return a
checksum checked against `iters * value + iters * (iters - 1) / 2`.

Full oracles follow timed reads and check every array slot, every child value,
every parent-child alias, all padding fields and exact checksums. Unique
index-based padding proves distinct parents for padding > 0. With no padding,
the oracle compares every parent pair for unequal identity, outside timers.
GC must complete with admission open and exactly `parents + 2` marked objects.
The oracle is repeated after GC and again after reopening its result.
The committed-update parameter is not a claim about measured physical chain
length. No historical snapshot is held across writes; every native read call
opens a current transaction, including in MVCC mode.

## JSON contract

Stdout contains one JSON object. Success has `schema:
"offset-chain-comparison-v1"`, `ok: true`; errors have the same schema,
`ok: false`, `error`, and process exit status 1. Diagnostics must not be printed
to stdout. Wasmtime errors are included with their contextual chain. Failed runs
leave storage for diagnosis. There is no text/help output mode.

| Field | Content |
| --- | --- |
| `args` | All effective arguments, including defaults |
| `build` | Compiled public component description, actual `addressing` (`table`/`offset`), actual `addressing_mode` (`ObjectTable`/`PersistentOffset`), MVCC flag, fixed settings, optional compile-time RUSTFLAGS and caller label |
| `fixture` | Generated-WAT identity, exact graph geometry and expected values |
| `setup` | Engine/module compilation, seed/read warmup, initial Store setup, close, pre-GC reopen and post-GC reopen timing |
| `writes` | `native_calls` latency group, commits, expected value, optional process-I/O delta and scheduler status; null for Open-only phases |
| `reads` | First Store's `first_alias`, `old_host_alias`, `alias_per_transaction`, `child_per_transaction`, `repeat_in_one_transaction`, optional `proc_self_io_delta`, scheduler status |
| `reopened_reads` | Same read schema after pre-GC reopen in `all`; null otherwise |
| `gc` | Call latency group, completion/admission/epoch, exact marked count, common public counters, fixed budgets and optional I/O delta; null without GC |
| `validation` | All oracle stages with exact expected/observed checksums, geometry and checked semantics |
| `automatic_gc_final` | Final disabled scheduler status |
| `storage.snapshots` | Labelled snapshots with total `storage_file_bytes_logical` and `files_logical_bytes` mapping |
| `storage.update_logical_growth_bytes` | Signed after-update minus before-update logical length; null without writes |
| `memory` | Optional process-wide RSS snapshots from `/proc/self/status`, with explicit source, units and limits |
| `measurement` | Clock, units, ordering, scope and counter limitations |
| `host` | Optional Linux CPU affinity and load-average snapshots |

Latency groups contain numeric `count`, `total_ns`, `wall_loop_ns`, raw
`latency_ns` in chronological order, and p50/p95/max (null when empty).
`total_ns` sums only call-duration samples. `wall_loop_ns` also includes clock
reads, checksum guards and recording samples. A first/repeat read has
`duration_ns` and `checksum`; repeat metadata includes `expected_checksum` and
`iterations_per_transaction`. All durations are integer nanoseconds. Tiny sample
sets and paired-trial counts do not support tail-latency claims.

Each Store explicitly calls `set_transaction_persistent_gc_schedule(None)`;
status checks require scheduling disabled, no automatic maintenance/completion,
and no maintenance error. Explicit GC is outside write/read clocks. Timer
windows include native guest entry/exit and commit, not export lookup, module
compilation, setup, full oracles, host-root conversion, storage metadata reads,
or process-counter sampling. GC's total loop wall time includes call recording
and public-counter accumulation; its sample sum contains API calls only.

Recovery uses a fresh Store with reused compiled Engine/Module. Configure and
instantiate times are separate. OS caches are not evicted; label this a **warm
OS cache Store reopen**, not cold storage or full process startup. The first
post-reopen alias read precedes the reopened full oracle. The caller must
compare whole revisions under matching compiler/environment settings and record
host noise; this executable does not manage unrelated workloads.

Storage sizes are regular-file logical lengths (`metadata.len`), including
reserved capacity. They are neither allocated blocks nor bytes written.
Optional `/proc/self/io` deltas report Linux `write_bytes`, `wchar`, `syscw`,
and `cancelled_write_bytes` around writes, each `reads()` invocation, and GC.
`reads.proc_self_io_delta` and `reopened_reads.proc_self_io_delta` bracket all
first-alias, host-alias, separate-transaction and repeat reads in their respective
invocation. This read-phase accounting includes the host-alias identity check,
root conversions and checksum guards; it is not a per-export or pure load-byte
counter. Both samples occur outside all native-call and loop clocks. Forwarding
cache writes performed by a read remain inside that read's call timing.
No extra flush or fence is added for measurement. Unflushed mapped cache stores
can produce zero Linux counter deltas, which does not imply no cache writes or
no PMEM traffic. Mapped writes, delayed writeback, filesystem behavior and
process attribution prevent treating these counters as physical device or PMEM
traffic measurements. Common public GC
counters are labelled by their runtime semantics, including metadata payload,
encoded/copy bytes and retired bytes. There is no common public runtime
write-byte counter in use; `measurement.runtime_write_byte_counter` is null.

`memory.snapshots` records `before_updates` and `after_updates` for fresh/all,
`after_initial_reopen` for reopen/gc, and `after_pre_gc_reopen` for all. Reopen
snapshots precede guest reads and the reopened oracle. Sampling occurs outside
timed windows and does not read guest objects. Each available snapshot contains
`VmRSS`, `RssAnon` and `RssFile`, converted from Linux kB to integer bytes;
unavailable/incomplete snapshots are null. These are approximate process-wide
resident-memory counts, including engine/code, allocator state, mappings and
harness allocations. They are useful context for table-versus-offset memory
behavior, not exact heap sizes or isolated object-payload RAM accounting.

For calibration, inspect successful oracle stages, scheduler status, source
identity, exact commit count and latency counts before increasing matrix size.
Keep repetitions, order, CPU pinning and noise recording in parent orchestration.
Do not interpret this harness's finite history parameter or its local file
backend as an analytical performance claim.
## Three-way analysis and reports

### Native qualification profiles

The parent runs `qualify.py` after the model gate, with fresh `--output` and the
allocated `--target-dir`. There are nine profiles: the original four library profiles
(offset/table × single/MVCC) and four offset native profiles
(moving/nonmoving × single/MVCC). Library commands remain unchanged. Every native
command selects both `--test transaction_offset_forward_chain` and
`--test transaction_offset_mutator` in one Cargo invocation, followed by
`-- --nocapture --test-threads=1`. Repeated `--case` options can select profiles.

The ninth profile, `library-offset-mvcc-call-hook`, enables offset addressing,
moving GC, reference/parallel collectors, MVCC and `call-hook`. It uses
`-p wasmtime --lib mutator -- --test-threads=4` to exercise the mutator mechanism
tests with optional call-hook support enabled. The original eight profiles
retain their flags and commands, including the feature-off coverage. This extra
profile addresses host-boundary capability invalidation and distinguishes it
from ordinary per-getter libcall handling. A zero-test filtered run cannot pass.

The mutator target is gated on offset addressing and Unix. Its current suite
has four tests for single-version builds and one additional MVCC-only test.
The qualifier does not hardcode those counts: it requires successful, nonempty
native test summaries for both selected targets, retaining every summary, exact
command, source inventory, log hash and compressed-log hash in the receipts.
Missing summaries, a failed suite or a zero-test native suite prevents a pass.
No additional benchmark workload or graph oracle is introduced by qualification.
This worker verifies command construction using mocks; actual native qualification
and all Cargo execution belong to the parent.

After the parent has completed the model/native gates, built all six variant/
visibility binaries and run a complete campaign, analyze the resulting receipts:

```sh
python3 analyze.py --campaign /path/to/completed/campaign --output /path/to/fresh/analysis
python3 report.py --campaign /path/to/completed/campaign --output /path/to/fresh/report
```

Each command requires a fresh output directory; the report command runs analysis
itself. `report.py --no-plots` produces verified tables without Matplotlib.
The default report also produces PNG/SVG plots from the verified campaign.
No synthetic measurements or hardcoded historical results are used in reports.

### Reproducible synthetic checks

The verification source is kept in this package, not solely in a temporary path:

```sh
python3 -B test_contracts.py
```

It checks existing-control overlays, removal of stale build inputs, preservation
of runtime/unrelated package files, exact common input hashes, and the six-artifact
builder path using mocked process/tool operations, rejection of differing
compilers, coverage of model/sys/config source guards, and the cast-once scalar
loop shape. It also checks 48 synthetic
native records covering both visibility modes, all three variants and histories
0/1/8/64; empty write samples; paired ratios; input/output bindings; zero-history
sample identity; report N/A handling; and tamper/missing-variant rejection.
Plot arithmetic uses a graphics stub. No native executable, Cargo command,
profiler or actual figure renderer is run. Synthetic data and mock artifacts are
confined to temporary directories and removed after the checks.

The three labels are `baseline-offset`, `optimized-offset`, and `object-table`.
The analyzer checks the controller's variant contract and reuses its exact
`validate_native` implementation. The current controller and archived `runner.py`
must match the campaign runner hash. Build manifest, all six binaries, plan,
case stdout/stderr, native validation receipts and binary bindings are checked.
Native duration sums, reopened read checksums and marked-object counts receive
additional independent checks. Missing variants/repetitions, duplicate cases,
nonfinite metrics, changed inputs and failed native contracts are rejected
before creating output. Optional unavailable counters remain unavailable.

The analysis output schema is `offset-chain-three-way-analysis-v1`:

| File | Contract |
| --- | --- |
| `observations.csv` | Flattened numeric metrics with case ID, visibility, geometry, repetition and explicit variant |
| `summary.csv` / `summary.json` | One row per visibility/geometry/metric/variant, with expected repetitions, actual observations and median/min/max |
| `pairs.csv` | Each matched numerator/denominator observation and its ratio, for all three pairwise comparisons |
| `pairwise_summary.csv` / `.json` | Median/min/max of paired ratios, plus positive-pair count and completeness |
| `inputs.json` | Raw-input, runner, analyzer, build, runtime-source, common-driver and binary bindings; hashes of generated analysis files |

Comparisons are optimized/baseline, optimized/table, and baseline/table.
Ratios retain explicit numerator and denominator labels. A ratio summary is
available only when every expected matched pair has strictly positive values;
zero, negative or missing counters do not become infinite or fabricated ratios.
Absolute zero counters are preserved. Partial optional-counter coverage is
counted rather than silently removed through a global metric intersection.

The controller defaults to histories `0,1,8,64`; explicit `--workloads` accepts
zero updates while retaining positive parent counts. Balanced three-variant
order and both visibility profiles are unchanged. All six binaries share the
same manifest, source, WAT and lockfile. The analyzer binds the zero-history
repeat metric to its original child-read sample and requires no fabricated
write samples or write quantiles in zero-update cases. The additional precast
scalar checksum is checked in both Store sessions and gets its own report table.
Figures omit per-update
bars for these rows and mark them N/A. The report separates the zero-history
fixed-field direct-read control from the existing parent-alias measurements.

Local `perf stat` permission was checked using `/usr/bin/true`, not a benchmark.
Task-clock and user-mode cycles, instructions, branches and branch misses were
available. The parent owns profiling after the model/native gates; no profiler
is enabled in the primary measurement controller, and no benchmark was run by
this worker.

`REPORT.md` derives workload rows, repetitions, CPU pin, capacity and read counts
from the verified plan. It includes write/read/reopen/GC durations and optional
read-side Linux I/O and process RSS accounting, with their interpretation limits.
Duration ratios below one favor the named numerator. `headline.json` retains
machine-readable table inputs. `comparison.png` and `.svg`, when requested,
show absolute costs for all three variants, with medians and observed min/max
spreads. These spreads are neither confidence intervals nor tail estimates.
`report-inputs.json` binds the generator, analysis bindings and generated report
artifacts. Figures and source explanations should be reviewed against actual
data and the final runtime revision; no source diagram is generated before that.

## Historical eager-cascade comparison

The earlier two-revision campaign and its controller/report reproduction live
in historical snapshot `c0fc`. Use that snapshot for historical reproduction;
the current controller and analysis require three explicit variants.
The JSON schema remains `offset-chain-comparison-v1` with additive addressing
metadata. Call counts, oracle logic, WAT, timing boundaries and GC budgets are
unchanged; the default log capacity is now 512 blocks to match the successful
local NVMe campaign.

The parent built and ran the common harness against both pinned runtime revisions.
The [completed report](../../../docs/shisoft/offset-chain-performance-2026-11-12/REPORT.md)
contains all 144 selected observations and their interpretation. The measured
recipe uses six paired repetitions of each visibility/workload combination,
512 log blocks, 100 separate read transactions per path, and 2,000 repeated reads
per path inside a transaction. Automatic GC is disabled; explicit RetainedGraph
collection and warm-cache reopening are measured separately.

The workload pairs are `1:1,1:64,128:1,128:64,1024:1,1024:8`, meaning
`parents:committed-updates`. A first 64-block attempt exhausted capacity; its raw
failure is retained separately and contributes no selected samples.

The new builder uses `--reference-root` and `--candidate-root`, and must run from
the candidate package checkout. Both trees need the same sibling
`wasm-tools-transaction` checkout named by the build receipt. Choose one available
CPU consistently for all variants. The report generator requires Matplotlib
unless `--no-plots` is supplied; numerical verification and CSV generation use
the Python standard library.
