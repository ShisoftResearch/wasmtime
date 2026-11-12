# Common native offset-chain harness

This standalone crate is intended to be copied unchanged to baseline
`19e61eb2c9` and forward-chain `75394fa3c1`. It uses public embedding APIs only;
it has no runtime patches, test hooks, or chain-specific counters. Differences
are attributable to the complete revisions, not an isolated algorithm switch.
The parent owns compilation, orchestration, source/binary hashes, results and
analysis. This harness has been formatted but has not been built or run by its
implementing worker.

## Interface

Every option takes a separate value. A representative invocation of the binary:

```text
wasmtime-offset-chain-comparison --phase all --data-dir /dedicated/empty/trial \
  --parents 1024 --updates 64 --reads 100 --repeat-reads 10000 \
  --trial 1 --log-blocks 64 --padding-fields 1 --label new-mvcc
```

| Option | Default | Meaning |
| --- | --- | --- |
| `--data-dir` | required | Dedicated store directory, retained after the run |
| `--phase` | `all` | `all`, `fresh`, `reopen`, or `gc` |
| `--parents` | 1 | Distinct parents sharing one child; zero is supported |
| `--updates` | 64 | Exactly this many committed increments in fresh/all; expected persisted history length in reopen/gc |
| `--reads` | 100 | Separate native read transactions **per path**, excluding the extra first-alias call |
| `--repeat-reads` | 10000 | Iterations inside each of two additional single-transaction guest calls |
| `--trial` | 1 | Positive trial label; does not seed random behavior |
| `--log-blocks` | 64 | Initial capacity in 512 KiB blocks; ignored by Open |
| `--padding-fields` | 1 | Immutable i64 fields per parent, in addition to its child edge |
| `--label` | `unlabelled` | Parent-supplied revision/profile label, not independently verified provenance |

Bounds: parents 0..16384, updates/reads 0..1000000, repeat-reads
0..10000000, padding-fields 0..64. Zero reads disables the separate-transaction
loops; the first alias check still runs when parents > 0. Zero repeat-reads
disables repeated calls. Alias measurements are null/empty for zero parents.
There are no warmup updates or additional measured commits.

`all` and `fresh` require an empty directory (created if absent). Neither
overwrites or deletes storage. `all` performs creation, seed/read warmup,
initial oracle, host-parent capture, timed writes, reads, full oracle, Store
close/reopen, recovery/read measurements and oracle, quiescent GC and oracle,
then a second close/reopen and oracle. `fresh` stops after the first oracle
following writes/reads. `reopen` performs Open, reads and oracle without GC.
`gc` performs Open, reads and oracle, GC and oracle, and reopen/oracle.

For separate-process reopen/gc, supply the same parents, padding, updates and
visibility as creation. Open uses the same compiled module; this is a storage
compatibility check within one revision, not a cross-revision file-format test.

## Build contract

The dependency has defaults disabled. Fixed Wasmtime features are `anyhow`,
`std`, `runtime`, `cranelift`, `wat`, `gc-copying`,
`transaction-address-offset`, `transaction-gc-retained`, and
`transaction-cc-lockbased`. The harness has no default features. Its only
optional feature, `mvcc`, enables `wasmtime/transaction-mvcc`. Collector,
Cranelift Speed optimization, retained bytecode, GC budgets and store paths
are explicit and identical across revisions. No moving GC feature is enabled.
File-backed persistence behavior otherwise follows the public adapter defaults
in the linked revision; this is not a PMEM/Optane durability experiment.

The manifest repeats the repository's wasm-tools patches because the crate is
a separate workspace. Both worktrees must use the same sibling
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

The WAT depends only on padding, not revision, MVCC, fan-in, trial, or history
length. Fan-in is a seed parameter. A template and deterministic substitutions
generate identical program text in both revisions. `fixture.wat_fnv1a64` is a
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
The repeated alias export varies its array index inside its loop. Both repeat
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
| `build` | Compiled public component description, MVCC flag, fixed settings, optional compile-time RUSTFLAGS and caller label |
| `fixture` | Generated-WAT identity, exact graph geometry and expected values |
| `setup` | Engine/module compilation, seed/read warmup, initial Store setup, close, pre-GC reopen and post-GC reopen timing |
| `writes` | `native_calls` latency group, commits, expected value, optional process-I/O delta and scheduler status; null for Open-only phases |
| `reads` | First Store's `first_alias`, `old_host_alias`, `alias_per_transaction`, `child_per_transaction`, `repeat_in_one_transaction`, scheduler status |
| `reopened_reads` | Same read schema after pre-GC reopen in `all`; null otherwise |
| `gc` | Call latency group, completion/admission/epoch, exact marked count, common public counters, fixed budgets and optional I/O delta; null without GC |
| `validation` | All oracle stages with exact expected/observed checksums, geometry and checked semantics |
| `automatic_gc_final` | Final disabled scheduler status |
| `storage.snapshots` | Labelled snapshots with total `storage_file_bytes_logical` and `files_logical_bytes` mapping |
| `storage.update_logical_growth_bytes` | Signed after-update minus before-update logical length; null without writes |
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
and `cancelled_write_bytes` around the write and GC windows only. They do not
establish physical device traffic: mapped writes, delayed writeback, filesystem
behavior and process attribution limit that interpretation. Common public GC
counters are labelled by their runtime semantics, including metadata payload,
encoded/copy bytes and retired bytes. There is no common public runtime
write-byte counter in use; `measurement.runtime_write_byte_counter` is null.

For calibration, inspect successful oracle stages, scheduler status, source
identity, exact commit count and latency counts before increasing matrix size.
Keep repetitions, order, CPU pinning and noise recording in parent orchestration.
Do not interpret this harness's finite history parameter or its local file
backend as an analytical performance claim.
## Recorded local comparison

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

From a checkout containing this package, use a fresh baseline worktree and fresh
evidence paths for a new build. Both trees need the matching sibling
`wasm-tools-transaction` checkout named by the build receipt.

```sh
python3 compare.py build --old-root /path/to/fresh/eager-worktree \
  --new-root /path/to/this/candidate-worktree \
  --output /path/to/new/build --target-dir /path/to/cargo-target
python3 compare.py run --build /path/to/new/build/build.json \
  --output /path/to/new/campaign --cpu 14 --log-blocks 512 \
  --workloads 1:1,1:64,128:1,128:64,1024:1,1024:8 \
  --reads 100 --repeat-reads 2000 --repetitions 6
python3 report.py --campaign /path/to/new/campaign --output /path/to/new/report
```

Run the build command from this package's candidate checkout so the source driver
and `--new-root` agree. Choose an available CPU consistently for both variants.
The report generator requires Matplotlib; numerical verification and CSV
generation in `analyze.py` use the Python standard library.
