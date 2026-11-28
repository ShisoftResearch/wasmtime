# Logging schemes: inherent-cost model and commit profile

Date: 2026-11-27. Branch `research/logging-cost-model-2026-11-27`, worktree
`.worktrees/logging-cost-model-2026-11-27`, from the main line `e5541a4fb6`.
Phase 1 of the Undo/Redo tuning round: the user asked to "tune undo and redo
to a point that is fair for comparison, then we do a matrix comparison", with
fairness defined as **inherent cost only** (each scheme pays only the
persistence work its design requires; tuning stops when the measured cost is
within a few percent of the model; Zero must not regress). This phase
measures and analyses. It changes no production code: the instrumentation is
`#[cfg(test)]` (commit `50dc0a03ce`, section 2).

Paths are relative to `crates/wasmtime/src/runtime/` unless they start with
`crates/`, `docs/` or `tests/`. Line numbers are those of `e5541a4fb6`.

Status: complete. Model (section 3), Selene campaign of 435 runs on Optane
fsdax (section 4: 48 count runs, 240 timing runs, 144 breakdown runs, 3
`strace` runs), ranked gaps (section 5), harness recommendation (section 6).
Every run completed (`runs.index`: 0 failures).

## 1. Summary

- **Model.** On the shared primitives (data record then entry, each flushed
  and fenced, commit bit on the last entry), an object update needs 3 fences
  under Zero, 4 under Undo (before-images, homes, commit point), and 3 plus 1
  after the commit point under Redo (the home install). A linear-memory update
  needs 4 under Zero and Undo (identical code) and 3 plus 1 under Redo. Nothing
  else on the commit path is inherent; image retirement and chunk/log
  allocation are amortisable.
- **Measured persistence work** (1 worker, one object or granule per
  commit): Undo and Redo objects, and **every scheme's linear memory**, take
  **15 fences, 17 flushed lines and 10 stores** per commit; Zero objects take
  4 fences (object table) or 11 (offsets). 11 of the 15 fences are not in the
  model: every image-only commit takes a **fresh stream** (new log block and new
  image chunk, about 9 fences) and **retires** its image chunk and the previous
  log block (2 fences). Each further object costs 3 fences (Undo, Redo) where
  the model has 0 (batching).
- **Measured latency** (median of 5 reps, 2000 commits, probe off, object
  table): single-version, 1 worker, Zero **33.2 µs**, Undo **47.6 µs** (+43 %),
  Redo **48.9 µs** (+47 %); MVCC, 1 worker, Zero 26.2, Undo 42.4, Redo 44.5 µs;
  MVCC, 8 workers, Zero 45.4, Undo 67.1, Redo 133.7 µs. Linear memory, 1
  worker: 26.8-27.0 µs in all three schemes (single-version table).
- **Where Undo and Redo lose.** At 1 worker, single-version table, their
  scheme-specific steps take about 28 µs against an estimate of about 14 µs on
  the model (Zero's measured record batch plus a home write); the fresh-stream
  allocation (~8 µs) and the per-commit retirement (~5.5 µs) make up nearly all
  of the difference. Fixing those two (G1, G2) predicts Undo and Redo near
  34-35 µs, Zero plus the inherent home write, within the "few percent" target
  of a model that charges Undo one fence and one home write more than Zero.
- **Scheme-neutral costs dominate several cells** and must be fixed or held
  constant before the phase-3 matrix: the single-version post-commit GC
  observation (12 µs at 1 worker, 120-150 µs at 8 workers, every scheme,
  N1), offset commit admission (35 µs at 1 worker, 2.4 ms at 8, N2), Zero
  offset publication without GC (4 ms per commit after 2,000 commits, N3), and
  the MVCC tmemory kernel's shared mutex (N4).
- **Harness.** The CC benchmark is the right base for phase 3 but measures
  only linear memory (where Zero and Undo are the same code) on the object
  table; it needs an addressing axis and object workloads through the
  production driver (section 6).

## 2. Method

### 2.1 The model

Section 3 is derived from the code paths of the single-version driver
(`transaction_commit_single_version_certified`,
`vm/libcalls/single_version_commit.rs:448`), the MVCC terminal commit
(`drive_mvcc_terminal_commit`, `vm/libcalls/mvcc_commit.rs`), the scheme hooks
(`vm/libcalls/single_version_commit/commit_sequence/{undo,redo}.rs`,
`vm/libcalls/mvcc_commit/mvcc_commit_sequence/{undo,redo}.rs`), the stream
publisher (`transaction/persist.rs:5579-5947`) and the region primitives
(`vm/memory/tmemory/block_region.rs`), and checked against the durable order
of the design (`docs/shisoft/2026-11-14-logging-scheme-interface-design.md`
section 3) and M02 2.3.

Costs are counted in the units the hardware charges: stores to the mapped
file (bytes), CLWB of a dirty 64-byte line (55-75 ns each on Selene) and
SFENCE (about 30 ns, but it waits for every outstanding CLWB of the thread),
measured on Selene by the 2026-11-16 replay (memory note
`selene-optane-hardware-ceiling`): a replay of the whole persistence pattern
of a one-granule commit (10 writes, 6 atomic words, 15 flushes, 15 fences)
costs 6-6.7 µs on one thread and 8 µs on eight.

### 2.2 Instrumentation (test builds only)

Commit `50dc0a03ce`:

- `transaction/cost_probe.rs`: a per-thread step profiler. `begin` at the
  start of `CommitDriver::commit` (both visibilities) or of the benchmark's
  tmemory commit, `mark(step)` at each step boundary, `end` at the end. The
  time and the DAX persistence operations since the previous boundary are
  charged to the step that ended, so nested marks never double count. Marks:
  every driver step (`sv.*`, `mv.*`), the Undo/Redo hooks (`undo.*`, `redo.*`),
  the commit point split into its durable part (`lp.authority`), the image
  chunk cleanup (`lp.image_chunk_cleanup`) and the image-log retirement
  (`lp.image_log_retire`), and the benchmark's tmemory kernel (`tm.*`). Events:
  `stream.held` / `stream.fresh` (lease reuse, `held_or_fresh_log_segment`),
  `alloc.log_block`, `alloc.data_chunk`, `retire.image_chunk`,
  `retire.image_log_block`. Off unless a profile test enables it: one relaxed
  load per hook.
- `io_trace` (`vm/memory/tmemory/block_region.rs`) gained allocation-free
  per-thread counters of DAX writes (and bytes), 8-byte atomic stores, flushed
  dirty ranges and lines, and fences, read by the probe.
- `logging_cost_object_commit_profile`
  (`transaction/logging_cost_profile_tests.rs`): object read-modify-write
  commits through the real commit driver on native Optane
  (`TransactionStorageConfig::OptanePmem`). One Store creates the region and
  seeds 64 two-field structs, one persistent root each; each worker attaches its
  own Store to the region (`adopt_shared_runtime_for_test`) and commits
  host-side transactions on its own `K` objects (no conflicts). Only the
  commit call is timed. No persistent GC runs.
- `logging_cost_tmemory_commit_profile` (`transaction/benchmark/storage.rs`):
  the multi-worker tmemory profile (`optane_pmem_multi_worker_commit_profile`,
  disjoint granules, one TMemory per worker on one fsdax storage) with warmup,
  per-commit latencies and the step breakdown. It commits through the
  benchmark kernel (`commit_tmemory_owned_inner`, `transaction/state.rs`),
  whose durable order is the production driver's
  (`commit_staged_tmemory_records`, `single_version_commit.rs:732`): log every
  image, then write every home, then the commit point. Under MVCC it is the
  benchmark's MVCC kernel, which shares one TMemory between workers.

### 2.3 Campaign

Twelve release test builds, one per cell (visibility `sv`/`mvcc` ×
addressing `table`/`offset` × scheme `zero`/`undo`/`redo`), each with
`transaction-storage-optane` and the default lock-based concurrency control,
built on Selene (`lc27-build.sh`). The runner (`lc27-runs.sh`) waits until
the final matrix is gone and the 1-minute load is below 1, then runs one job
at a time on NUMA node 0 (CPU and memory), data on the Optane fsdax mount:

| Phase | What | Runs |
|---|---|---|
| S | probe on, 1 worker, 300 commits after 200 warmup: object `K` = 1 and 4, tmemory `g` = 1 and 4 | 48 |
| T | probe off, 2000 commits after 200 warmup, object and tmemory, 1 and 8 workers, 5 reps (cell order rotated per rep, idle check per rep) | 240 |
| P | as T with the probe on, 3 reps | 144 |
| X | `strace -f -c`, object, 1 worker, the three `sv.table` cells | 3 |

Scripts and the summarizer are in
`docs/shisoft/logging-cost-model-2026-11-27/scripts/`; raw logs stay on Selene
in `/mnt/nvme-scratch/shisoft/logging-cost-20261127/evidence/`.

## 3. Inherent-cost model

### 3.1 The shared primitives

All three schemes commit through the same primitives, and the model keeps
them: changing them would change Zero too and is not part of making the
schemes fair to each other (3.6 lists what a format change could save for
all three).

- **Durable image or record** (`StreamPublisher`, `transaction/persist.rs`):
  append the data record, flush, fence; append the log entry (32 bytes,
  `TxLogEntry`, `vm/memory/tmemory/durable_log.rs:407`), flush, fence. The
  entry is made durable only after its body because recovery treats the body
  of a required image as mandatory (M02 2.4, "A required image whose body is
  missing is an error"). A batch of *m* records needs the two fences once,
  not *m* times: Zero's `publish_object_publications_before_commit_with_markers`
  (`persist.rs:5758`) appends every body, flushes and fences once, appends
  every entry, flushes and fences once.
- **Commit point** (`publish_commit_lp_deferred_retirement`,
  `persist.rs:5927`): rewrite the last entry with bit 0 of `tx_meta` set
  (`mark_last_log_entry_committed`), flush its line, fence. One per commit, in
  every scheme.
- **Home write** (`overwrite_object_home_in_region`, `persist.rs:4030`, for
  objects; `commit_range`, `vm/memory/tmemory.rs:1351-1358`, for linear
  memory): store the bytes, flush their lines, fence. *h* homes written
  together need one fence.
- **Record sizes** in the measured workloads: data record header 24 bytes
  (`TxDataRecordHeader`), so a two-field struct record is 24 + 72 = 96 bytes
  (object header 32 plus two 20-byte value slots), a one-granule undo or redo
  record 24 + 64 = 88 bytes, a home write 72 bytes (object) or 64 bytes
  (granule). Two 64-byte lines each when aligned, three otherwise.

### 3.2 Object write commit, object table, single-version

*n* committed objects updated, no new object. "Fences" counts SFENCEs on the
commit path; lines are dirty lines flushed (about 2 per record, 1 per 2
entries).

| Scheme | Minimal sequence (what the design requires) | Fences to durability | After the commit point | Amortisable, not per commit | RAM work the design requires |
|---|---|---|---|---|---|
| Zero | *n* new version records; F; Fe; *n* entries; F; Fe; LP | 3 | none durable | chunk and log-block allocation (one 512 KiB chunk per ~5,400 records, one block per ~16k entries); **GC of the *n* superseded versions** (capture or witness, retire dead chunks), off the commit path | object-table install of *n* new locations |
| Undo | *n* before-images; F; Fe; *n* entries; F; Fe; *n* home writes; F; Fe; LP | 4 | retire the image chunk and, once a later commit exists, the image-log block | image chunk and image-log block retirement: one per chunk or block filled, if images share a chunk across commits (3.5, G1/G2) | a pre-image only where a reader may see the home during the write: OCC/TO validated reads, MVCC snapshots, a concurrent GC marker reading E |
| Redo | *n* after-images; F; Fe; *n* entries; F; Fe; LP | 3 | *n* home writes; F; Fe; then image chunk and log-block retirement | home installs can be batched across commits (one fence per batch); retirement as Undo | the committed after-image readable until the home is installed (none if the write set stays locked through the install, as single-version lock-based commits do) |

Per commit, with *n* = 1: Zero 3 fences and about 4 lines; Undo 4 fences and
about 6 lines; Redo 3 fences and about 4 lines before the acknowledgement,
plus 1 fence and 2 lines after it. Undo is legitimately one fence and two
lines slower than Zero; Redo's install is legitimately extra work, but it may
leave the acknowledgement path.

### 3.3 Linear-memory (tmemory) write commit

*g* granules. Zero and Undo log linear memory the same way (undo, in place),
so **Zero and Undo are identical by design**, and the same code runs for both
(`undo_image_hooks!`, `transaction/logging/mod.rs:301`).

| Scheme | Minimal sequence | Fences to durability | After the commit point | Amortisable |
|---|---|---|---|---|
| Zero = Undo | *g* before-images; F; Fe; *g* entries; F; Fe; *g* home writes; F; Fe; LP | 4 | retire the image chunk and log block | retirement (as 3.2) |
| Redo | *g* after-images; F; Fe; *g* entries; F; Fe; LP | 3 | *g* home writes; F; Fe; retirement | home install batching; retirement |

### 3.4 Addressing: persistent offsets

- **Zero on offsets** publishes each new version as a version-chain record
  linked to its predecessor (`direct_chain_format`, M04). The durable steps
  are those of 3.2 (records and entries batched, LP), but a commit that
  publishes objects takes the region's direct-chain publication gate, one
  native-graph commit at a time per region runtime
  (`transaction/addressing/offset.rs`, `OffsetCommitStaging`, "Hot path"),
  plus per-object directory lookups and source pins, and relocates the
  commit's local reference words after the LP. These are Zero's own inherent
  offset costs; they serialize Zero's object commits, not Undo's or Redo's.
- **Undo and Redo on offsets** keep one home record per object (design D1):
  the same durable sequence as on the object table. The home write validates
  the home frame (`validate_direct_home_frame`, `persist.rs:4082`: two or
  three extra reads of mapped bytes), not a durable cost. A commit that
  updates only homes publishes no chain record.

### 3.5 Visibility: MVCC

MVCC adds no durable step to any scheme: the commit record is a RAM stamp
(`publish_mvcc_record_and_cleanup`). RAM work it requires:

- Zero: a pending version per written object in the domains (all schemes do
  this for objects published out of place).
- Undo: the pre-image registered at prepare (snapshots read the store),
  pruned at publish once no snapshot needs it.
- Redo: the committed after-image in the store, installed into the home only
  once no snapshot needs the home's current version
  (`mvcc_commit_sequence/redo.rs:21`: "the committer's own snapshot is still
  registered, so its own images wait for a later advance"). The home write,
  its fence and the image retirement therefore move to a later commit or
  drain; amortised, and inherent to Redo under MVCC.

### 3.6 Below the shared primitives (for all schemes alike)

If recovery accepted, in an uncommitted run, an entry whose body is not
durable (skipping it: no home can have been written before the fence that
follows both), body and entry could share one flush and one fence: Zero 2,
Redo 2 (+1 after), Undo 3. And the commit bit could be written with the last
entry when its predecessors are already fenced. These are format and recovery
changes for every scheme; they are out of scope for fairness and listed only
so the model's floor is explicit.

### 3.7 What the code does today (code-derived)

| Step | Zero (objects) | Undo (objects) | Redo (objects) | Zero = Undo (tmemory) | Redo (tmemory) | Source |
|---|---|---|---|---|---|---|
| Images | n/a | per object: D;F;Fe;L;F;Fe (2*n* fences) | same (2*n*) | per granule (2*g*) | per granule (2*g*) | `persist.rs:5597`, `:5644`, called once per update (`single_version_commit.rs:581`, `commit_staged_tmemory_records`) |
| Records | batched (2 fences) | none (no new object) | none | none | none | `persist.rs:5758` |
| Homes before LP | none | per object: validated overwrite; F; Fe (*n*) | none | per granule (*g*) | none | `undo.rs:133`, `persist.rs:4030`, `tmemory.rs:1351` |
| LP | 1 | 1 | 1 | 1 | 1 | `persist.rs:5927` |
| Homes after LP | none | none | per object (*n*) | none | per granule (*g*) | `redo.rs:168`, `state.rs:2684` |
| Stream lease | kept (records published) | **released: image-only commit** | **released: image-only** | **released: image-only** | **released** | `release_keeping_clean_lease`, `state.rs:957` |
| Next commit | same stream, same chunk and block | fresh stream: new log block (header; F; Fe), new image chunk | same | same | same | `held_or_fresh_log_segment`, `state.rs:2084`; `alloc_log_block`, `block_region.rs:1766` |
| Image chunk retirement | none | at the LP, per commit (meta writes; F; Fe) | after install, per commit | per commit | per commit | `finish_commit_lp_cleanup`, `state.rs:2937`; `retire_linear_undo_chunk_generation`, `block_region.rs:5963` |
| Image-log block retirement | none | the previous commit's block, per commit (meta; F; Fe) | same | same | same | `retire_committed_image_logs`, `state.rs:2982`; `block_region.rs:1491` |
| Version store | none | register, publish, release per object (3 shard write locks, 2 `Arc` copies, a shared stamp counter) | register, publish-with-install, release | none | none | `undo.rs`, `redo.rs`, `home_versions.rs:969`, `:1270`, `:2712` |
| Image version | granule version | `next_object_image_version`: region-wide **mutex** plus a shared atomic, per object | same | granule version | granule version | `region_runtime.rs:2247` |

So the code-derived fence count of a one-object commit is Zero 3, Undo
3*n*+1 plus about 4 (allocation and retirement), Redo 3*n*+1 plus about 4,
against the model's 3, 4 and 3+1. Phase S (4.1) checks these counts.

## 4. Measured profile (Selene, Optane fsdax)

Raw logs: `/mnt/nvme-scratch/shisoft/logging-cost-20261127/evidence/runs/` on
Selene. Summaries: `docs/shisoft/logging-cost-model-2026-11-27/summary.md`
(every cell) and `summary.json`. Machine: Selene, Xeon Platinum 8276M, NUMA
node 0, Optane fsdax (`/mnt/wasmtime-optane-gc`), idle (1-minute load below 1
before every batch, `idle.log`), one timing batch at a time under the shared
`TIMING.lock`. Release test builds (`binaries.md5`). The probe costs about 5 %
(probe-on totals of phase P against phase T: Undo 50.1 against 47.6 µs, Zero
35.1 against 33.2 µs), so latencies are phase T and step shares phase P.

A harness artifact was found and fixed before the campaign: test builds
verify every skipped allocator refresh with a full scan of the region, about
12 ns per block twice per commit (~800 µs per object commit on a 16 GiB
region). The tmemory profiles already switch the checks off
(`image_refresh_counter::measure_without_checks`); the object profile now
does too (`519c6a269f`). The first phase-S run with the checks on is kept on
Selene as `runs-v1-invalid-object-timing/` (its counts match the final run).

### 4.1 Persistence operations per commit (phase S, deterministic)

1 worker, probe on, 300 commits after 200 warmup. `K` objects or granules per
commit. "Model" is the fence count of section 3.

| Cell | Kind | K=1 stores | K=1 lines | K=1 fences | model | K=4 fences | model | Events per commit |
|---|---|---|---|---|---|---|---|---|
| Zero, table, SV | object | 5 | 7.5 | **4** | 3 | 7 | 3 | stream held |
| Zero, table, MVCC | object | 5 | 7.5 | **4** | 3 | 13 | 3 | stream held |
| Zero, offset, SV and MVCC | object | 8 | 13 | **11** | 3 | 14 | 3 | stream held, data chunk allocated |
| Undo, every addressing and visibility | object | 10 | 17 | **15** | 4 | 27 | 4 | fresh stream, log block and data chunk allocated, image chunk and log block retired |
| Redo, every addressing and visibility | object | 10 | 17 | **15** | 3+1 | 27 | 3+1 | same as Undo |
| Zero, Undo, Redo, every cell | tmemory | 10 | 16 | **15** | 4 (Redo 3+1) | 27 | 4 (3+1) | same as Undo |

Where the 15 fences of a one-image commit go (identical in every image-only
cell; `sv.table.undo`, object): the image step 11 (2 for the image, about 9
for allocating the fresh stream's log block and image chunk: header and
metadata writes, each flushed and fenced), the home write 1, the commit point
1, image chunk retirement 1, retirement of the previous commit's log block 1.
Redo moves the home write after the commit point and otherwise matches.
Linear memory pays the same 15 in Zero too: its commits are image-only
(M02 2.5.2), so the cost is the scheme-independent image path, not Undo.

Zero's own excess (outside this round, listed for the model): 4 fences
instead of 3 per object commit (one extra in the record batch), +1 per extra
object in single-version and +3 per extra object under MVCC (its publication
is not batched there), and on offsets a fresh data chunk per commit (11
fences).

### 4.2 Commit latency (phase T)

Median over 5 repetitions of the per-repetition mean commit latency (mean
over workers), with min..max; µs. One object or granule per commit, disjoint
per worker, lock-based CC.

| Cell | Object, 1 w | Object, 8 w | Tmemory, 1 w | Tmemory, 8 w |
|---|---|---|---|---|
| SV, table, Zero | 33.2 (32.9..33.7) | 192.7 (189.2..198.1) | 26.9 (26.8..27.5) | 51.4 (48.0..57.8) |
| SV, table, Undo | 47.6 (47.4..48.0) | 179.7 (166.0..192.9) | 26.8 (26.5..27.1) | 50.0 (46.0..55.2) |
| SV, table, Redo | 48.9 (48.5..51.9) | 186.7 (184.4..189.2) | 27.0 (26.7..27.1) | 51.4 (46.9..55.1) |
| SV, offset, Zero | 3998 (3987..4046) | 272570 (230052..288077) | 28.3 (28.1..28.7) | 317.8 (302.4..338.7) |
| SV, offset, Undo | 86.3 (85.5..87.1) | 2526 (2189..2707) | 28.4 (28.4..28.5) | 323.2 (301.6..333.8) |
| SV, offset, Redo | 86.3 (86.1..87.2) | 2400 (2126..2707) | 27.8 (27.6..28.1) | 319.5 (311.5..328.6) |
| MVCC, table, Zero | 26.2 (25.8..28.2) | 45.4 (44.9..46.7) | 29.1 (28.7..29.6) | 403.9 (387.7..427.6) |
| MVCC, table, Undo | 42.4 (42.2..44.2) | 67.1 (66.4..69.6) | 28.6 (28.5..28.9) | 394.8 (381.5..401.1) |
| MVCC, table, Redo | 44.5 (43.6..45.3) | 133.7 (124.8..137.9) | 29.1 (28.8..29.3) | 538.2 (525.6..542.7) |
| MVCC, offset, Zero | 4003 (3964..4063) | 274392 (258957..289663) | 30.1 (30.0..30.3) | 463.4 (452.1..468.7) |
| MVCC, offset, Undo | 81.0 (79.8..82.9) | 2486 (2428..2521) | 30.6 (30.4..30.7) | 463.8 (460.6..469.1) |
| MVCC, offset, Redo | 83.3 (83.0..83.8) | 2729 (2400..2987) | 30.2 (29.9..30.6) | 567.4 (501.9..578.2) |

p50 and p99 per cell are in `summary.md`. Per extra object (phase S, probe
on, K=4 against K=1, single-version table): Zero +3.4 µs, Undo +7.2 µs, Redo
+8.4 µs; per extra granule +7.2 to +7.8 µs in every scheme.

### 4.3 Step breakdown (phase P, median of 3 reps, µs per commit)

Object, 1 worker. "Images" is `sv.object_images` (MVCC:
`mv.home_images_and_writes`, which also holds Undo's home writes under MVCC);
"retire" is `lp.image_chunk_cleanup` + `lp.image_log_retire` (under MVCC Redo
it also holds the home install, which runs inside `publish_homes`); "vstore"
is the version-store registration and stamp (`undo.register_pre_images`,
`sv.install_homes_before_lp`, `sv.at_commit_point`).

| Cell | Total (probe on) | Records | Images | Homes | LP | Retire | Vstore | GC observe | Admission |
|---|---|---|---|---|---|---|---|---|---|
| SV, table, Zero | 35.1 | 7.2 | - | - | 4.1 | 0.4 | 0.2 | 11.8 | 0.1 |
| SV, table, Undo | 50.1 | - | 15.5 | 1.5 | 4.4 | 5.5 | 1.1 | 11.8 | 0.1 |
| SV, table, Redo | 51.4 | - | 15.1 | 2.2 | 4.4 | 6.3 | 0.6 | 12.1 | 0.1 |
| SV, offset, Zero | 4304 | 4216 | - | - | 7.6 | 1.3 | 0.5 | 18.7 | 34.9 |
| SV, offset, Undo | 88.5 | - | 16.2 | 2.0 | 5.1 | 5.5 | 1.3 | 11.9 | 34.6 |
| SV, offset, Redo | 88.9 | - | 15.6 | 2.9 | 5.0 | 5.6 | 0.7 | 12.0 | 34.9 |
| MVCC, table, Zero | 27.6 | 7.7 | - | - | 4.2 | 0.5 | - | 0.2 | 0.1 |
| MVCC, table, Undo | 45.3 | - | 17.9 | (in images) | 4.4 | 5.6 | - | 0.2 | 0.1 |
| MVCC, table, Redo | 46.6 | - | 15.8 | (in retire) | 4.5 | 12.7 | - | 0.2 | 0.1 |
| MVCC, offset, Undo | 82.9 | - | 18.6 | (in images) | 5.1 | 5.4 | - | 0.3 | 34.9 |
| MVCC, offset, Redo | 86.8 | - | 16.6 | (in retire) | 5.1 | 13.9 | - | 0.3 | 35.7 |

At 8 workers (object, table): single-version Zero, Undo and Redo spend
151, 119 and 133 µs of their 189, 169 and 184 µs in `sv.gc_observe`; their
logging steps barely change (Undo images 15.5 to 17.9 µs). Under MVCC the GC
observation is cheap and the schemes separate: Zero 46.0 µs (records 11.0),
Undo 65.7 (images 22.2, cleanup 9.6), Redo 131.1 (`lp.image_chunk_cleanup`
44.1, which holds the redo install and retirement, images 28.7, prepare 11.9,
certification 10.0). On offsets every scheme waits in `sv.admission` (Undo
2,387 of 2,746 µs at 8 workers).

Linear memory, 1 worker, single-version table: identical across schemes
(Zero 27.7, Redo 28.0 µs probe on): `tm.log_images` 13.7-13.9 µs (11
fences: the image plus the fresh stream), commit point 3.9, image chunk
retirement 2.3-2.5, log block retirement 2.1, home write 0.9.

### 4.4 System calls (phase X)

`strace -f -c` of the single-version table object profile, 2,200 commits: no
system call scales with commits in any scheme. 16,384 `pwrite64` calls (the
region's creation zeroes 16 GiB in 1 MiB writes) and about 220 `futex` calls
per run, the same for Zero, Undo and Redo (`X-sv.table.*-strace.txt`). The
commit path on DAX is system-call free; the costs above are user-space work
and CLWB/SFENCE.

## 5. Gap list (ranked by expected gain)

Gains are estimated from the step breakdown (phase P, single-version table,
1 worker unless stated). "Zero path" says whether the fix changes code that
Zero commits run.

| # | Gap (Undo/Redo above the model) | Evidence | Proposed fix | Expected gain | Crash-consistency risk | Zero path |
|---|---|---|---|---|---|---|
| G1 | **Fresh stream per image-only commit**: every commit that logs only images (Undo/Redo object updates, all linear-memory commits) releases its lease (`release_keeping_clean_lease`, `state.rs:957`), so the next commit allocates a new log block and a new image chunk | 9 of the 15 fences; events `stream.fresh`, `alloc.log_block`, `alloc.data_chunk` once per commit; `sv.object_images` 15.5 µs against Zero's 7.2 µs record batch | keep the lease across image-only commits and keep appending images to the stream's current image chunk and log block; move the "retire once a later stream commits" rule to "retire a full block once the stream has a newer block" (block chaining, `block_seq > 0`) | ~8 µs per commit (about 17 % of Undo/Redo object commits, 30 % of linear-memory commits in every scheme) | medium: the image-log retirement guards (newest stream kept, `block_seq == 0`, no next block, M02 2.5.4) and the lease model change; re-run `docs/shisoft/logging-retirement-model` and extend `tests/transaction_gc_tla/worker_stream_lease` first | yes, Zero's linear-memory path (gain); not Zero object commits |
| G2 | **Per-commit retirement**: the commit's image chunk is retired at the commit point and the previous commit's log block right after (`finish_commit_lp_cleanup`, `state.rs:2937`; `retire_linear_undo_chunk_generation`, `block_region.rs:5963`; `retire_committed_image_logs`, `state.rs:2982`) | 2 fences and 5.5-6.3 µs per commit (`lp.image_chunk_cleanup` + `lp.image_log_retire`) | retire a chunk when it is full and the stream moves on, and blocks in batches; with G1 one retirement per ~5,000 images instead of one per commit | ~5 µs per commit | medium: a committed image stays live longer. Undo: committed images are never rolled back (committed floor). Redo: recovery replays the newest committed image with a live body, which is idempotent once the home holds it; both need the retirement model re-checked, including Redo under MVCC (pinned images) | yes, Zero's linear memory (gain) |
| G3 | **Per-image and per-home fences**: each image is D;F;Fe;L;F;Fe and each home write fences (`persist.rs:5597`, `:5644`, called per update, `single_version_commit.rs:581`; `commit_range` per granule) | +3 fences and +7.2 (Undo) / +8.4 (Redo) µs per extra object against Zero's +3.4 µs (batched records); +7.2-7.8 µs per extra granule in every scheme | batch: all images, one flush and fence, all entries, one flush and fence, all homes, one fence (the batched form of design section 3.2) | 0 at one object; ~4-5 µs per extra object or granule | low: same invariants (a home is overwritten only after its image and entry are durable); the persistence simulator's every-cut tests cover it | yes, Zero's linear memory (gain) |
| G4 | **Redo under MVCC at 8 workers** | Redo 133.7 µs against Undo 67.1 and Zero 45.4; `lp.image_chunk_cleanup` 44 µs (install and retirement), images 28.7 µs, prepare 11.9 µs, certification 10.0 µs | attribute with the wait timers (`WASMTIME_TX_PROFILE_WAITS=1`, now printed by the object profile) first; likely the install service and redo-group retirement shared across Stores (`service_home_installs`, `poll_redo_retirements`, `retain_redo_group`) | ~60 µs at 8 workers (to Undo's level) | medium (deferred-install protocol, model `InPlaceMvcc`) | no |
| G5 | **Region-wide mutex per object image**: `next_object_image_version` takes the shared storage-config `Mutex` for the version floor on every object image (`region_runtime.rs:2247`), plus a shared atomic; the home store's stamp is another shared counter (`home_versions.rs:969`) | images grow from 15.5 to 17.9 (Undo) and 28.7 (Redo, MVCC) µs at 8 workers | keep the floor in an atomic set at reopen; per-region counters on separate cache lines | small at 1 worker; part of the 8-worker growth | low | no |
| G6 | **Home write validation**: `overwrite_object_home_in_region` (`persist.rs:4030`) reads the record header, the block metadata, the object header and (offsets) the frame, each into a fresh `Vec`, before a 72-byte store | `undo.write_homes` 1.5 µs, `redo.install_object_homes` 2.2 µs (offsets 2.0-2.9) for one store, one 2-line flush and one fence (well under 0.5 µs of hardware) | compare in place (borrowed reads), keep every check | ~1 µs per home | none (checks unchanged) | no |
| G7 | **Version-store bookkeeping in single-version lock-based builds**: register, stamp, publish and release per object (three shard write locks, `Arc` copies) | 0.6-1.3 µs per commit | register only where a reader can see the home mid-write (OCC/TO validated reads, MVCC, an active GC pin) | ~1 µs | medium: the concurrent markers read E through the store; a pin starting mid-commit must still find the pre-image | no |

Inherent, and so legitimately slower (keep in the fair comparison):

- Undo writes each home before the commit point: one fence and one 72-byte
  home write per commit more than Zero (measured 1.5 µs plus a fence).
- Redo writes each home after the commit point (2.2 µs measured); with G1-G2
  it is the only extra work, and it could leave the acknowledgement path
  (deferred install, design section 3.3) if the comparison measures
  acknowledgement latency rather than throughput.
- Redo under MVCC keeps committed images in the store until no snapshot needs
  the home's current version, so installs and retirements move to later
  commits.
- Zero pays for its out-of-place versions later: GC of superseded versions
  (not measured here; GC was off) and, on offsets, growing version chains
  (N3). A commit-only comparison favours Zero.

Scheme-neutral costs found on the way (not logging gaps, but they decide
several cells of a matrix and should be fixed or held constant first):

| # | Cost | Evidence | Note |
|---|---|---|---|
| N1 | Single-version post-commit GC observation (`observe_persistent_gc_commit_delta_after_commit_best_effort`, `state.rs:6209`), with automatic GC off | 12 µs per commit at 1 worker, 119-151 µs at 8 workers, every scheme; it makes all three single-version 8-worker object cells ~180-190 µs | it advances or rebuilds the incremental marker state after every commit; in-place updates invalidate it explicitly (`invalidates_reachable_cache`, `single_version_commit.rs:549`), and it is rebuilt from the roots (64 here). Why Zero pays the same and what contends at 8 workers is not traced (wait timers next). MVCC builds spend 0.2 µs |
| N2 | Offset commit admission (`sv.admission`, `mv.admission_prepare`) | 35 µs at 1 worker, 2.4 ms at 8 workers, Undo and Redo on offsets | serializes offset object commits; Zero's offset commits pay it too |
| N3 | Zero on offsets without GC | `sv.publish_records` 4.2 ms per commit after ~2,000 commits of one object, 270 ms at 8 workers | version chains grow without collection; a fair offset comparison needs GC on or a bounded history |
| N4 | MVCC linear-memory kernel shares one TMemory between workers (`worker_tmemory`, `transaction/benchmark/storage.rs:239`) | MVCC tmemory 395-567 µs at 8 workers against 50 µs single-version | a benchmark artifact |
| N5 | Linear memory in offset builds at 8 workers | 318-323 µs against 50 µs on the table, every scheme | not investigated |
| N6 | Test-build allocator verification | ~800 µs per object commit on a 16 GiB region until switched off | profiles must call `image_refresh_counter::measure_without_checks` |

Suggested order for phase 2: G1 and G2 together (one retirement and lease
change, checked once in the models; they remove 11 of the 15 fences and about
13 µs, and also speed up Zero's linear memory), then G3, G6 and G5 (low
risk), then G4 after its wait-timer attribution. G7 last, if at all. With G1
and G2 the model predicts single-version table object commits of about 34-35
µs for Undo and Redo against Zero's 33.2 µs (the difference being the
inherent home write and its fence).

## 6. Recommendation for the phase-3 comparison harness

No existing benchmark runs the whole cross-product. What each covers:

| Harness | Logging | Addressing | Visibility | CC policies | Workloads | Workers | Storage | Gaps for phase 3 |
|---|---|---|---|---|---|---|---|---|
| `scripts/transaction-cc-bench.py` + `transaction_cc_benchmark_driver` (`transaction/benchmark/`) | `--logging zero,undo,redo` | **object table only** (no `transaction-address-offset` in its feature closure) | `<policy>` and `mvcc-<policy>` | all 7 (lock-based, no-wait, OCC, strict 2PL, TO, wait-die, wound-wait) | read-only, disjoint-writes, hot-key, write-skew | 1-16 | vmemory, file-backed, optane-pmem | **linear memory only**, through the benchmark kernel (`commit_tmemory_owned_inner` / the MVCC kernel), not the production driver; Zero and Undo are then the same code (3.3); the MVCC kernel shares one TMemory mutex between workers, which serializes them; repetitions exist, CIs are not computed |
| `logging_cost_object_commit_profile` (this branch) | all | both (build features) | both | any (build features; default lock-based) | disjoint object RMW, *K* objects per commit | any | optane-pmem | write-only, no conflicts, no reads to measure, no GC; host-side transactions (no guest code) |
| `logging_cost_tmemory_commit_profile` (this branch) | all | both | both | any | disjoint tmemory RMW | any | optane-pmem | as the CC benchmark's disjoint-writes, plus the step breakdown |
| `experiments/transaction-components/offset-read-cost` | Zero only (no logging feature) | `table` / `offset` features | `mvcc` feature | lock-based | read-heavy object reads through guest `tfunc`s, one `own_write` case | 1 | file-backed | no logging features, no Optane config, no workers |

Recommendation: make the CC benchmark the phase-3 harness and extend it,
rather than build a new one, because it already has the policy × visibility ×
logging × worker grid, the repetition protocol and the report schema:

1. **Addressing axis**: add `--addressing table,offset` (feature
   `transaction-address-offset`) to `features_for`/`storage_features`, as
   `--logging` does.
2. **Object workloads through the production driver**: an object storage
   beside `BenchmarkStorage`'s TMemory, built as
   `logging_cost_object_commit_profile` builds it (one region, one Store per
   worker, host-side transactions committed by
   `transaction_commit_for_test`), with the same four workload kinds over
   objects: read-only (read-heavy), disjoint writes, hot key, write skew. This
   is what makes Undo and Redo differ from Zero; the tmemory kernels cannot.
3. **One TMemory per worker under MVCC** too (the kernel's shared instance
   serializes MVCC workers), or report MVCC tmemory cells as serialized.
4. **Commit-heavy and read-heavy mixes**: a read ratio parameter on the
   object workloads (for example 0, 90 and 100 percent read-only
   transactions), so both are one grid.
5. **Statistics**: at least 5 repetitions per cell with rotated cell order
   and an idle check per repetition (as `lc27-runs.sh` and `fm27-scale.sh` do),
   and report medians with bootstrap 95 % intervals in the report script.
6. **GC**: keep `gc_commit_interval` for a second pass, since Zero's deferred
   cost (GC of superseded versions) is inherent and must appear in a fair
   comparison; the commit-only pass alone favours Zero.

## 7. Evidence, reproduction and cleanup

Repository (`docs/shisoft/logging-cost-model-2026-11-27/`): `summary.md`
and `summary.json` (every cell, every step), `runs.index` (one line per run:
rc, worker lines, seconds, load), `runs.log` (batches, lock), `build-summary`
and `binaries.md5`, the three `strace` summaries, `diag-zero-waits.log` (the
wait-timer run that located N6), and `scripts/`:

- `lc27-sync.sh`: `rsync -rlc` of the worktree to Selene (no `.git`, no
  `docs/`).
- `lc27-build.sh [cells]`: one release test build per cell
  (`cargo test --release -p wasmtime --lib --features
  transaction-storage-optane,... --no-run`), binary copied to `bin/lc-<cell>`.
- `lc27-runs.sh`: the campaign (phases S, T, P, X), idle check, `TIMING.lock`.
- `lc27-summarize.py <runs> <prefix>`, `lc27-steps.py`, `lc27-ops.py`:
  summaries and per-step views.

Reproduce one cell: build it with `lc27-build.sh sv.table.undo`, then

```sh
WASMTIME_TX_PMEM_TEST_DIR=<fsdax dir> WASMTIME_TX_PROFILE_WORKERS=1 \
WASMTIME_TX_PROFILE_COMMITS=2000 WASMTIME_TX_COST_WARMUP=200 \
WASMTIME_TX_COST_LOG_BLOCKS=32768 [WASMTIME_TX_COST_PROBE=1] \
numactl --cpunodebind=0 --membind=0 bin/lc-sv.table.undo \
  logging_cost_object_commit_profile --ignored --nocapture
```

(`logging_cost_tmemory_commit_profile` with
`WASMTIME_TRANSACTION_BENCH_PMEM_DIR` for linear memory.)

Commits on the branch: `50dc0a03ce` (instrumentation and profile tests),
`519c6a269f` (object profile without test-build checks), and this document.
Raw evidence stays on Selene under
`/mnt/nvme-scratch/shisoft/logging-cost-20261127/evidence/` (`runs/`,
`runs-v1-invalid-object-timing/`, `diag/`, build logs).

Cleanup on Selene: the build tree (`wasmtime/`), the target dir and the
binaries were removed after the campaign; the PMEM data directory
`/mnt/wasmtime-optane-gc/wasmtime-dcpmm/logging-cost-20261127` was removed by
the runner; `evidence/` is kept.

## 8. Phase 2 (2026-11-28): G1, G2, G3, G6 done; G7 not merged

Branch `fix/logging-fairness-2026-11-28` (worktree
`.worktrees/logging-fairness-2026-11-28`) from `159d469c32`. Evidence:
`docs/shisoft/logging-fairness-2026-11-28/` (summaries, run indexes, build
summary, binary md5s, scripts). Same harness and machine as section 4
(Selene, node 0, Optane fsdax, release test builds with
`transaction-storage-optane` and lock-based CC), each timing batch under
`timing-guard.sh`; functional runs on node 1. Phase T: 2000 commits after
200 warmup, 5 reps, rotated cell order; K: 4 objects or granules per commit,
1 worker, 5 reps; S: probe on, 300 commits; P: probe on, 3 reps. Latencies
are the median over reps of the per-rep mean, with min..max (single slow reps
occur in every tree; section 4 used the same statistic). Rebuilt
baseline: `159d469c32` itself (`base`). Trees: `wt` = G1+G2, `g3` = G1-G3
and G6, `g7` = `g3` + G7 (sections 8.2-8.8 are measured on `159d469c32`;
section 8.9 repeats the A/B, the suites and the scaling on the main line
`9dbf63673c` after the rebase). The final branch adds one follow-up commit to `g3`
(held streams end at a GC call and at Store drop, 8.1); it touches neither
the commit path nor the profiles' measured loop, so the `g3` timings stand
for it.

### 8.1 What changed

| Gap | Change | Where |
|---|---|---|
| G1 | an image-only commit keeps its lease; the next commit appends to the same log block and image chunk (held image stream) | `TransactionState::finish_commit_lp_cleanup`, `hold_image_chunks`, `release_keeping_clean_lease`, `prepare_active_publication` |
| G2 | a held stream's chunks are retired only when it ends (half-full block, abort with effects, deferred Redo install), its block after a later stream commits | `retire_image_chunks_now`, `retire_committed_image_logs` (close stamps) |
| G1/G2 guard | held chunks registered region-wide with birth stamps; a block is retired only if no held stream was born before it closed; idle held streams that hold retirement back, or that the moving GC needs retired, are taken | `region_runtime/held_images.rs`, `held_image_stream_blocks`, `take_idle_held_image_streams` |
| G1/G2 ends | a persistent GC call first retires the idle held streams (a cycle leaves no image chunk of a quiescent region); a Store's drop ends its held stream (a clean shutdown leaves no live chunk, which reopen would treat as a leftover) | `StoreOpaque::collect_persistent_transaction_objects`, `Drop for StoreOpaque`, `TransactionState::end_held_image_stream` |
| G3 | a commit's images are logged as one batch (every body, fence, every entry, fence), its homes written with one fence | `StreamPublisher::publish_images_before_commit`, `LoggingScheme::publish_object_images` / `publish_tmemory_images`, `write_object_homes`, `TMemory::commit_ranges`, Redo `install_home_image_unfenced` + `fence_installed_homes` |
| G6 | the home write's record and object headers are checked in one borrowed read | `overwrite_object_home_in_region` |
| G7 | not merged (8.5) | |

Zero object commits run none of the new code except two cheaper paths
(a records-only commit no longer touches the image-log retirement map). Zero's
linear memory takes G1-G3, as it shares Undo's image path.

### 8.2 Persistence operations per commit (phase S, 1 worker)

| Cell | K | fences base -> final | atomic stores | lines | writes | model (fences) |
|---|---|---|---|---|---|---|
| Zero, object | 1 | 4 -> 4 | 0 -> 0 | 7.5 -> 7.5 | 5 -> 5 | 3 |
| Undo, object | 1 | **15 -> 5** | 6 -> 0 | 17 -> 9.5 | 10 -> 6 | 4 |
| Redo, object | 1 | **15 -> 5** (4 + 1 after the LP) | 6 -> 0 | 17 -> 9.5 | 10 -> 6 | 3 + 1 |
| Zero, object | 4 | 7 -> 7 | 0 | 17 -> 17 | 17 -> 17 | 3 |
| Undo, object | 4 | **27 -> 8** | 6 -> 0 | 43 -> 25 | 25 -> 21 | 4 |
| Redo, object | 4 | **27 -> 8** | 6 -> 0 | 43 -> 25 | 25 -> 21 | 3 + 1 |
| Zero = Undo = Redo, linear memory | 1 | **15 -> 5** | 6 -> 0 | 16 -> 8.4 | 10 -> 6 | 4 (Redo 3 + 1) |
| Zero = Undo = Redo, linear memory | 4 | **27 -> 8** | 6 -> 0 | 38 -> 20.5 | 25 -> 21 | 4 (Redo 3 + 1) |

Events per commit: `stream.held` 1.0 in every cell (base: `stream.fresh`,
`alloc.log_block`, `alloc.data_chunk`, `retire.image_chunk`,
`retire.image_log_block` once per commit). Per step (final, K = 1): images 3
fences (Zero's record batch: 3), home write 1, commit point 1. Undo and Redo
now take exactly Zero's fences plus the home write's one, which is the
model's difference. The fence the model does not count is in the shared
append primitive: Zero's record batch takes it too (3 instead of 2, and one
more per further record), so it is out of scope for fairness (3.6, 4.1).

### 8.3 Commit latency (phase T and K, 1 worker, µs)

| Cell | base | after G1+G2 | final (G1-G3, G6) | model |
|---|---|---|---|---|
| Zero, object, K=1 | 33.4 (33.2..55.2) | 33.5 (33.0..55.3) | **33.0** (32.7..35.0) | |
| Undo, object, K=1 | 49.7 (48.3..79.6) | 36.0 (35.1..41.4) | **36.3** (35.6..39.3) | 34-35 |
| Redo, object, K=1 | 51.6 (49.2..81.5) | 37.1 (36.2..41.4) | **36.9** (36.5..37.6) | 34-35 |
| Zero, object, K=4 | 51.1 (50.3..53.3) | 50.8 (50.1..60.0) | **50.0** (49.4..51.0) | |
| Undo, object, K=4 | 80.6 (79.4..81.3) | 65.7 (65.1..66.6) | **58.0** (57.0..58.6) | |
| Redo, object, K=4 | 79.4 (78.5..86.0) | 68.8 (67.3..70.2) | **60.0** (59.0..62.1) | |
| Zero / Undo / Redo, linear memory, g=1 | 27.1 / 27.8 / 27.8 | 15.5 / 15.7 / 15.7 | **15.8 / 15.8 / 16.0** | |
| Zero / Undo / Redo, linear memory, g=4 | 51.1 / 51.4 / 51.2 | 40.3 / 39.5 / 40.5 | **31.9 / 32.1 / 32.5** | |

Mean ± 95 % t-interval over the 5 reps of the final cells: Zero object
33.39 ± 1.18, Undo 36.95 ± 1.89, Redo 37.05 ± 0.65; K=4: 50.12 ± 0.72,
57.90 ± 0.73, 60.40 ± 1.42 (`summary-g3.md`).

- **One object:** Undo -27 %, Redo -28 %. Against Zero: Undo +3.3 µs
  (+10 %), Redo +3.9 µs (+12 %), down from +16.3 / +18.2 µs. The model
  charges Undo and Redo one home write and its fence more than Zero, measured
  1.5 µs (`undo.write_homes`) and 2.2 µs (`redo.install_object_homes`, after
  the acknowledgement).
- **Per further object** (K=4 against K=1, / 3): Zero 5.7, Undo 7.2, Redo
  7.7 µs (base 5.9, 10.3, 9.3).
- **Linear memory** -42 % at one granule and -37 % at four, in every scheme
  (Zero included: its linear memory is Undo's path).
- **8 workers** (object, table, every scheme): 186-192 µs before and after;
  `sv.gc_observe` (N1) takes 152-155 µs of it. Not a logging cost.

### 8.4 Where the remaining difference is (phase P, final, 1 worker, µs, probe on)

| Step | Zero | Undo | Redo | Note |
|---|---|---|---|---|
| total (probe on) | 35.3 | 40.1 | 39.4 | |
| records / images | 7.38 | 8.26 | 8.04 | the same fences; images include the region-wide image version mutex (G5, object-scaling agent) |
| home write | - | 1.50 | 2.22 (after LP) | inherent |
| version store (register, stamp, publish) | - | 1.01 | 0.47 | G7, not merged |
| `sv.gc_observe` | 12.11 | 13.08 | 12.36 | N1 (other agent); in-place updates invalidate the reachability cache |
| image cleanup and log retirement | - | 0.45 | 0.95 | held-stream bookkeeping: one registry lock per commit, plus Redo's install-group path |
| object install / staging | 1.73 / 1.49 | - / 2.00 | - / 1.89 | Zero installs new locations; Undo/Redo stage before-images |

Inherent (stays in the comparison): the home write and fence; the
before-image copy at staging (Undo/Redo) against Zero's object-table install.
Not inherent but outside this agent's files: G5 (image version mutex) and the
part of N1 that in-place updates add. Left here: G7 (about 1.0 µs Undo, 0.5
µs Redo) and the held-stream registry lock (about 0.3-0.4 µs).

### 8.5 G7: not merged

Implemented and measured (`g7` binaries, phase T, `summary-g7.md`): Undo
35.9 (34.7..36.2) and Redo 36.6 (34.9..56.9) µs against 36.3 and 36.9 without
it, Zero 33.7 in the same batch; the gain (0.3-0.4 µs) is within the
batch-to-batch spread of Zero (33.0 to 33.7). Then dropped from the branch: it
makes single-version lock-based commits skip the home version store when no
GC E pin is held. The argument (a pin is cut only with no user permit held,
the committer holds one; every lock-based reader waits for the write lock)
holds for the code read, but five existing tests define the store's
behaviour in exactly that case (`in_place_home_tests::undo_home_store::{
aborted_commit_restores_the_home_and_leaves_no_chain_entry,
commit_failing_on_entering_the_commit_point_restores_the_home,
committed_overwrite_without_pins_leaves_the_store_empty}`,
`redo_home_store::{aborted_commit_registers_nothing_durable_and_leaves_no_entry,
without_pins_the_install_happens_at_the_commit}`: registration counters and
the store's reader attachment). Changing the store's contract in
single-version builds is a design decision for the author; the patch is kept
with the evidence (`g7-dropped.patch`). **Decision (2026-11-28): G7 stays
dropped** — its gain is within noise and it changes the home version
store's contract.

### 8.6 Correctness

Models (TLC locally):

- `docs/shisoft/logging-retirement-model/held_streams.py` (new): held
  streams, 2 stores, 2 granules, 2 transactions each, one crash anywhere,
  aborts, failing chunk retirement, deferred Redo installs. The design passes
  in both schemes (Undo 454,993 states, Redo 3,345,319); every guard's
  negative control violates its invariant (no-birth: Redo DURABLE;
  no-keep-newest: NAMES; no-block: Undo DURABLE; retire-on-defer: Redo
  DURABLE; take-busy: Undo MISSING, Redo DURABLE). README "Held image
  streams".
- `tests/transaction_gc_tla/worker_stream_lease` (extended: `HoldImages`,
  held chunks, `NoAppendRetired`, `HeldOwned`, 3 new cases): 13 of 13 cases
  as expected, `safe` 48,806,336 distinct states. Its first run found two
  orphaned held chunks (a rebind to a fresh name, a release after deferred
  cleanup); the runtime hands both off (`prepare_active_publication` leaves
  the rebound stream's registration idle for a taker).

Crash-consistency argument: section 8.7. Tests added (6): every-cut
enumeration of an object update that ends a held stream
(`object_update_is_atomic_under_every_cut_while_ending_a_held_stream`) and of
a linear-memory commit that ends one and of one commit per stream
(`restart_undo_tests::tmemory_commit_is_atomic_under_every_cut_*`),
`held_image_stream_tests::{image_only_commits_continue_one_held_stream,
a_held_stream_ends_when_its_block_is_half_full,
an_idle_held_stream_is_taken_when_it_holds_back_retirement}`. The existing
every-cut tests (`tmemory_two_granule_commit_is_atomic_under_every_cut_*`,
`object_update_is_atomic_under_every_cut_*`) now run on held streams.

Two existing tests encoded the old design and were updated:
`in_place_offset_tests::leftover::a_leftover_image_chunk_is_discharged_by_the_next_completed_cycle`
asserted that a stalled retirement costs a log block per commit (now none:
the commits continue one held stream), and
`tests::file_backed_mixed_commit_recovers_tmemory_and_reuses_committed_linear_undo_chunk`
expects the commit's undo chunk to be reused, which happens once its stream
ends (the test now ends it, as a Store's drop does).

Suites: see 8.8.

### 8.7 Crash-consistency arguments

**G1 + G2, held image streams.** What is durable at each crash point of a
commit on a held stream S (log block B, image chunk C shared with S's earlier
commits T1..Tk, all committed):

- Before Tj's commit point. Undo: Tj's images are uncommitted, above the
  committed floor of their granules, and their bodies are in C, which is live
  (it is retired only when S ends, or by a taker, and neither can happen while
  Tj runs: Tj's transaction marked S busy before its first effect). Recovery
  rolls Tj's homes back; T1..Tk's entries are committed floors and their
  bodies are never read (only their headers are validated). Redo: Tj's
  images are uncommitted and ignored; Tj wrote no home.
- After Tj's commit point, before the home install (Redo). Tj's images are
  the newest committed images of their granules, bodies in C: recovery
  replays them. Replaying an image the home already holds is idempotent
  (same bytes). Earlier commits' images of the same granule have lower
  versions and are not chosen.
- At the stream's end, while C is retired. Every image in C is committed
  (Undo: nothing to roll back; Redo: every home installed, or the install
  deferred, in which case C is not retired here but with the deferred
  retirement after the install). A partly retired chunk set leaves only
  committed images, with or without bodies: recovery needs none of them.
- While B is retired (a later stream's commit). B holds only committed
  images whose chunks are retired (checked by the block layer). Undo: B's
  floors suppress no rollback, because retirement is blocked once an
  uncommitted undo image may exist (block guard, unchanged). Redo: no live
  body of an older image of one of B's granules may remain, or recovery
  would replay it once B is gone. Any such image was committed, under the
  granule's lock, before B's image, so before B closed; its stream therefore
  registered before B closed, and the birth guard keeps B until that stream
  ends or is taken. Failed chunk retirements hold retirement back as
  before (deferred guard). Deferred installs did too, region-wide, until
  2026-11-28; since then they carry a birth stamp like held streams and
  hold back only the blocks that closed after it (8.10).
- Takers. A taker retires an idle stream's chunks under the registry lock;
  the owner marks its stream busy (under the same lock) before its next
  transaction's first durable effect, so a taken chunk never holds an
  uncommitted image, and the owner's next image goes to a fresh chunk (the
  block layer revalidates the cached tail before every append).
- Names. The newest stream of a Store is never retired (keep newest), so
  reopen never reissues a name.

Model: `docs/shisoft/logging-retirement-model/held_streams.py` (every
policy, controls fail as expected); lease: `tests/transaction_gc_tla/worker_stream_lease`
(TLC, 13 cases).

**G3, batched images and homes.** Inherent orderings kept: every image body
is durable (fence 1) before any entry (fence 2), every entry before any home
write (Undo) or before the commit point (Redo), every home durable (fence 3)
before the commit point (Undo) or before the commit's image chunks are
retired (Redo). A crash inside the batch: bodies without entries (no
recovery effect), entries without every home write (Undo: uncommitted,
rolled back; Redo: uncommitted, ignored), homes partly written and not yet
fenced (Undo: before the commit point, rolled back from the durable images;
Redo: after the commit point, replayed from the durable images, whose chunks
are still live).

**G6.** The same checks on the same bytes, read in place instead of copied.

### 8.8 Suites, PMEM, Zero A/B

**Lib suites** (the final matrix's 18 rows, `fm27-job.sh suite` semantics,
`lf-suites.sh`, node 1, `-j 24 --test-threads 24`; `suites/`). Expected:
final matrix count + 6 in Undo/Redo builds (3 `held_image_stream_tests`, 1
object every-cut, 2 linear-memory every-cut) and + 3 elsewhere; ignored
unchanged.

| row | final matrix | this branch | |
|---|---|---|---|
| undo / redo | 2487 / 61, 2490 / 61 | 2493 / 61, 2496 / 61 | +6 |
| offset+undo+mvcc / offset+redo+mvcc | 2944 / 60, 2942 / 60 | 2950 / 60, 2948 / 60 | +6 |
| gcmoving+redo+mvcc | 2979 / 63 | 2985 / 63 | +6 |
| parallel+undo+mvcc | 2669 / 61 | 2675 / 61 | +6 |
| optimistic-validation+offset+undo | 2718 / 62 | 2724 / 62 | +6 |
| timestamp-ordering+mvcc+offset+redo | 2917 / 60 | 2923 / 60 | +6 |
| none / mvcc | 2491 / 23, 2641 / 24 | 2494 / 23, 2644 / 24 | +3 |
| offset / offset+mvcc / gcmoving | 2734 / 23, 2911 / 24, 2770 / 25 | 2737 / 23, 2914 / 24, 2773 / 25 | +3 |
| parallel+mvcc / nowait-abort+mvcc / wound-wait+mvcc | 2646 / 26, 2615 / 24, 2626 / 24 | 2649 / 26, 2618 / 24, 2629 / 24 | +3 |
| strict-2pl / wait-die | 2455 / 23, 2472 / 23 | 2458 / 23, 2475 / 23 | +3 |

All rc=0, 0 failed. The three offset + MVCC Redo rows first failed one test
(the leftover test expected no block per commit, which MVCC Redo still
pays: its deferred installs end a stream per commit); fixed in the test
(`b5fddc4b1e`) and those rows rerun on the final tree (`final4-summary`).
Release builds with `transaction-storage-optane` (Zero, Undo, Redo) also
pass their full lib suites (`suite-summary`).

**Real fsdax PMEM rows** (`optane_home dax_pmem_fsdax`, as `fm27-selene.sh`):
Zero / Undo / Redo 7 / 7 / 7, 0 skips (final matrix 7 / 7 / 7;
`pmem-summary`).

**Zero A/B** (offset-read-cost harness, 14 cases, protocol of
`2026-11-23-small-correctness-fixes.md`: CPU 14, Optane data, rotated tree
order, cold 3 x 20 + warm 3 x 6 pooled, A/A control; each batch under
`timing-guard.sh`; `ab/`). **BLOCKED on the 3 % bar.** The final tree is
outside it in read cases:

| run | trees | worst cases (vs base, 95 % CI) | A/A |
|---|---|---|---|
| full 14, G1-G3+G6 (`wt3`) | base, aabase, wt3 | mvcc scalar_precast +4.5 [+2.7, +6.2], offset alias +2.8, mvcc array_scalar +2.7; rest within ±3.5 (mvcc cold_transactions -3.5) | ±2.2 |
| full 14, with the follow-up (`final2`) | base, aabase, final2 | mvcc array_scalar +8.9, mvcc scalar_cast +8.5, mvcc scalar_precast +5.1, offset round_robin +4.5, offset scalar_cast +3.6, offset alias +3.3, offset array_scalar +3.1; cold cases within ±1.2 | ±1.0 |
| head-to-head, final + cold slow paths (`final3`) | base, final2, final3 | final3: mvcc array_scalar +6.6, scalar_cast +6.1, offset alias +6.1, round_robin +5.7 | |
| head-to-head, + registry field last (`final4`) | base, final3, final4 | final4: mvcc scalar_cast +6.1, array_scalar +4.4, offset alias +4.3, scalar_cast +2.9, round_robin +2.5 | |
| bisect | base, wt (G1+G2 without the follow-up), wt3, final4 | wt within ±1.7 everywhere; wt3 +2.4 / -1.4 / +1.8 / +3.3; final4 +5.2 / +4.7 / +3.8 / +5.7 (mvcc array_scalar, scalar_cast, offset alias, round_robin) | |

Every regressing case is a warm read loop (many reads per transaction); the
cold (commit-heavy) cases are within the bar in every run. None of the
commits changes a read path: between `wt3` and `final2` the only runtime
changes are a call in `Drop for StoreOpaque` and one at the start of a
persistent GC call (neither runs in the read loop; GC is off in the
harness), and making the slow paths cold or moving the registry field did
not remove it. That points at code placement (codegen-unit partitioning and
inlining in the `wasmtime` crate) rather than work added to the reads, but
it is not proven, and a read-loop profile is not possible on Selene (no
perf). Options for the author: bisect further by moving the Store-drop
retirement out of `store.rs` (for example into a `TxDurableLog` drop), or
accept a layout shift as in the 2026-11-24 simplification round.

### 8.9 Round 2: rebased onto the main line `9dbf63673c`

The branch was rebased onto `9dbf63673c` (N1 shard spread, S1/G5/G4 object
commit scaling, offset S2/S3/S5); the rebase applied without conflicts and
the merged code needed no change. Every comparison below is against
`9dbf63673c` itself (`main`), not `159d469c32`. Trees: `tip` = the rebased
branch with the Store-drop retirement in `Drop for StoreOpaque`; `tipa` =
`tip` with it moved into `Drop for TxDurableLog` (`60e9ad0e53`, option (a)
of 8.8; no other change).

**Zero A/B** (same protocol as 8.8; A/A `aamain` is a byte copy of `main`;
`ab/ab-r2-matrix.txt`, `ab/ab-r2a-matrix.txt`; vs `main`, 95 % CI):

| case | tip | tipa (final) | A/A (tip run / tipa run) |
|---|---|---|---|
| mvcc alias | +3.4 [+1.9, +4.6] | -0.0 [-1.1, +1.2] | +0.6 / +0.2 |
| mvcc array_scalar | +2.3 [+0.1, +6.3] | -0.6 [-2.0, -0.1] | +0.6 / +0.6 |
| mvcc cold_transactions | +2.5 [+1.7, +3.6] | +1.0 [-0.0, +1.9] | +0.2 / -0.0 |
| mvcc round_robin | +3.2 [+0.7, +5.0] | +0.2 [-2.0, +1.8] | -0.9 / -0.4 |
| mvcc scalar_cast | +5.0 [+2.8, +7.3] | -1.0 [-2.6, +2.0] | +1.3 / +0.3 |
| mvcc scalar_precast | +3.4 [+1.2, +5.1] | +3.0 [+2.0, +4.3] | -0.7 / +1.1 |
| offset alias | -1.1 [-2.4, +0.7] | +1.5 [-0.0, +2.6] | -1.4 / -0.2 |
| offset array_scalar | +0.2 [-1.9, +2.6] | **+5.1 [+3.4, +6.9]** | +0.3 / +0.6 |
| offset cold_transactions | +4.5 [+3.6, +5.9] | -0.7 [-1.4, -0.2] | -0.4 / -0.2 |
| offset round_robin | -0.1 [-1.3, +1.9] | +2.3 [+1.2, +3.0] | -1.3 / -0.0 |
| offset scalar_cast | +0.6 [-2.0, +1.8] | -0.7 [-2.7, +0.7] | -0.3 / -0.9 |
| offset scalar_precast | +3.8 [+1.6, +5.5] | +2.5 [+0.3, +3.7] | +0.6 / -0.3 |
| table cold_transactions | -5.5 [-6.4, -4.6] | -4.7 [-5.3, -4.2] | -0.8 / -0.2 |
| table scalar_cast | -2.4 [-5.1, +0.0] | -0.9 [-1.7, +0.5] | -1.4 / -0.4 |

With the retirement out of `store.rs`, 13 of 14 cases are within 3 % (the
MVCC read cases recover completely); **one case, offset array_scalar, is
+5.1 %**, where `tip` was +0.2 %. The cases that move between `tip` and
`tipa` (offset cold_transactions +4.5 -> -0.7, offset array_scalar +0.2 ->
+5.1) differ only in where a drop-time call lives, so the residual is code
placement, not added work. Per the coordinator's instruction the A/B
iteration stops here; the per-case numbers go to the author.

**Object-commit scaling on `9dbf63673c`** (`lf-sweep.sh`, `sweep-r2.md`;
object table, K = 1, 2000 commits + 200 warmup, probe off, 5 reps, order
rotated per rep, each rep under `timing-guard.sh`; `tip` binaries, whose
commit path equals `tipa`'s). Median of the per-rep mean commit latency, µs,
with the 95 % t-interval of the mean:

| cell | workers | main | tip | tip vs main |
|---|---|---|---|---|
| SV Zero | 1 / 8 / 16 | 22.1 / 28.4 / 40.6 | 21.6 / 26.4 / 40.9 | -2.5 / -7.2 / +0.8 % |
| SV Undo | 1 / 8 / 16 | 37.1 / 47.1 / 61.4 | 24.7 / 34.0 / 40.9 | **-33 / -28 / -33 %** |
| SV Redo | 1 / 8 / 16 | 37.7 / 48.3 / 65.5 | 25.8 / 31.9 / 39.5 | **-32 / -34 / -40 %** |
| MVCC Zero | 1 / 8 / 16 | 26.7 / 47.9 / 147.2 | 26.9 / 44.9 / 145.1 | +0.7 / -6.2 / -1.4 % |
| MVCC Undo | 1 / 8 / 16 | 43.3 / 66.0 / 164.0 | 29.9 / 57.0 / **243.8** | -31 / -14 / **+49 %** |
| MVCC Redo | 1 / 8 / 16 | 45.5 / 86.1 / 208.3 | 47.3 / 89.2 / 194.8 | +4.0 / +3.6 / -6.5 % |

CIs (full table in `sweep-r2.md`): SV cells ±0.5-2.8 µs except single slow
reps (SV Undo 1 worker 23.4..36.4); MVCC Undo 16 workers 164.7 ± 10.2 (main)
against 245.8 ± 5.7 (tip). With S1 the post-commit GC observation is gone, so
the single-version cells are no longer dominated by it (section 4.3's ~190 µs
at 8 workers is outdated): at 8 and 16 workers SV Undo and Redo are now at
or below Zero's latency plus the home write (Undo 40.9 vs Zero 40.9 µs at 16).

**MVCC Undo at 16 workers** (diagnostic, `diag16/`, probe and wait timers,
2 reps each): the tip's commit spends less in persistence (`io_flush` 14 µs
in 5 flushes against 19 µs in 15) but 4 x 34-36 µs waiting on the shared
MVCC domains mutex (`w_mvcc_domains` at `domains.rs:338/507/931`, `gc.rs:149`)
against 4 x 9-10 µs on main: shorter persistence gaps let more committers
reach that one mutex at once, and the queue convoys (`mv.cleanup` 79 against
34 µs, `mv.prepare` 50 against 18, `mv.certification` 42 against 13). The
cost is the MVCC coordinator's shared lock, not logging work; the main line
since `ec24bbd4c6` shards those domains by key (below).

**MVCC scaling on `ec24bbd4c6`** (the branch rebased once more, onto the
sharded MVCC domains; `tip2` vs `main2` = `ec24bbd4c6`; `sweep-r3.md`, same
protocol):

| cell | workers | main2 | tip2 | tip2 vs main2 |
|---|---|---|---|---|
| MVCC Zero | 1 / 8 / 16 | 26.1 / 38.0 / 69.4 | 27.1 / 38.0 / 67.0 | +3.7 / 0.0 / -3.5 % |
| MVCC Undo | 1 / 8 / 16 | 43.6 / 59.4 / 86.7 | 29.5 / 47.6 / 74.3 | **-32 / -20 / -14 %** |
| MVCC Redo | 1 / 8 / 16 | 45.4 / 82.3 / 153.7 | 46.2 / 80.0 / 156.6 | +1.9 / -2.8 / +1.9 % |

With the domains sharded the 16-worker MVCC Undo convoy is gone: the branch
is 14 % faster there. MVCC Zero 1 worker: means 29.3 ± 9.0 (main2, one slow
rep) and 27.8 ± 3.0 µs, within noise. MVCC Redo gains nothing: its installs
wait for the committer's own snapshot, so each commit defers its install
and ends its image stream (the old per-commit path); that cost is inherent
to Redo under MVCC (3.5) as long as installs are deferred.

**Suites, round 2** (`suites/`; every row rc=0, 0 failed). On `9dbf63673c`
(`tip`): undo 2513 / 61, redo 2516 / 61, offset+undo+mvcc 2971 / 60,
offset+redo+mvcc 2970 / 60, gcmoving+redo+mvcc 3007 / 63, parallel+undo+mvcc
2695 / 61, optimistic-validation+offset+undo 2745 / 62,
timestamp-ordering+mvcc+offset+redo 2945 / 60, offset 2757 / 23, offset+mvcc
2934 / 24, mvcc 2664 / 24, parallel+mvcc
2669 / 26, nowait-abort+mvcc 2638 / 24, wound-wait+mvcc 2649 / 24. On
`tipa`: undo, redo, offset+redo+mvcc, offset+undo+mvcc pass with the same
counts. On `ec24bbd4c6` (`tip2`), the MVCC Undo/Redo rows: undo+mvcc
2690 / 59, redo+mvcc 2684 / 59, offset+undo+mvcc 2975 / 60,
offset+redo+mvcc 2974 / 60, gcmoving+redo+mvcc 3011 / 63,
parallel+undo+mvcc 2699 / 61, timestamp-ordering+mvcc+offset+redo
2949 / 60. Test lists of the release optane builds (SV and MVCC x Zero,
Undo, Redo) against `9dbf63673c`: nothing removed, exactly the 6 (Undo,
Redo) or 3 (Zero) new tests added (`lists-tip-vs-main.txt`).

**PMEM** (`tipa` release binaries, real fsdax): Zero / Undo / Redo
7 / 7 / 7, 0 skips.

**Bases used:** Zero A/B, the 1/8/16 sweep of all six cells, the 16-worker
diagnostic and the 15 lib rows: `9dbf63673c`. MVCC sweep and the 7 MVCC
Undo/Redo lib rows: `ec24bbd4c6`. Sections 8.2-8.8: `159d469c32`.

### 8.10 Install groups get birth stamps (2026-11-28, `fix/redo-retirement-birth-2026-11-28`)

The deferred guard of 8.7 had one region-wide term that held streams did
not: no block was retired while any deferred Redo install (an install
group, `redo_groups_retained`) was outstanding anywhere in the region.
Under MVCC Redo every object commit defers its install, so with several
workers the region was almost never free of groups, and the comparison
matrix's 4-worker runs exhausted the 4096-block log (F2,
`2026-11-28-comparison-matrix-harness.md`). The term is replaced by the
held-stream rule applied to groups: every Redo commit takes a birth stamp
from the held-image clock after its images are durable and before its
commit point, the birth moves with the commit's chunks (active, then the
deferred group, which also takes the birth of a held stream whose chunks it
takes over) until they are retired, and a block is held back only while a
birth older than its close is outstanding. The argument is 8.7's: an older
live image of one of the block's granules belongs to a commit that reached
its commit point before the block's newer image committed, so its birth is
older than the block's close. Stamping after the commit point is not
enough under MVCC (the granule is released at publication, before the
group would register); the extended `held_streams.py` (`--mvcc`) finds that
trace and passes the design. Failed or in-flight chunk retirements and
reopen leftovers still hold every block (region-wide, unchanged), as does
`image_retirements_outstanding` for the direct moving GC. Design, model,
crash-consistency argument and evidence: `2026-11-28-redo-retirement.md`.

Results (Selene, `2026-11-28-redo-retirement.md` section 7): the matrix
harness's F2 cells (MVCC Redo, table and offset, 4 and 16 workers, 1 s +
10 s, 4096 blocks) run ok in 40 of 40 runs with one block retired per
commit, where the main line exhausted its log at 4 workers; the busy-shard
skip of the drain round, which had stopped retirement, is re-applied and
scales MVCC Redo from 4.3x to 5.1x (table) and 4.5x to 5.4x (offset) at 16
workers. The held-streams model with groups (`held_streams.py`, lock and
MVCC mode) passes the design and fails every control.
