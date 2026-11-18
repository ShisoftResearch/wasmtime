# Logging schemes: implementation and verification results

Date: 2026-11-15. Branch `research/logging-schemes-2026-11-14` (from
`transaction` at `96a1ab92dd`). Design and implementation notes:
[2026-11-14-logging-scheme-interface-design.md](2026-11-14-logging-scheme-interface-design.md)
(see its "Implementation" section). Phase 0 findings:
[2026-11-14-logging-phase0-results.md](2026-11-14-logging-phase0-results.md).
Everything was built and run on the Optane server.

## What is implemented

- **One primary logging scheme per build**, `TransactionLoggingScheme`
  (`transaction-logging-undo`, `transaction-logging-redo`, neither = Zero). It is
  a build component, validated at setup and bound in the checked manifest
  (bits 4-5 of the recovery-format byte; Zero = 0, so default manifests are
  unchanged). Object storage sets it and linear memory follows it.
- **Zero** (default): unchanged. Objects publish new versions; linear memory
  uses undo; the commit bit on the last log entry commits both.
- **Undo**: committed objects are overwritten in place in their *home* (their
  first committed record) after their before-image is durable; linear memory
  uses undo as before; the commit bit on the last image entry commits.
- **Redo**: after-images of objects and linear memory are logged, the commit
  bit commits, then homes are installed and flushed, then the after-image
  chunks retire. Recovery replays the newest committed image whose body is
  still present.
- **Formats** for Redo: log role 3, data role 4, block kind 5, stream tag
  `0xC000_0000`. Non-Redo builds reject all of them (fail closed).
- **Recovery** routes images by the domain in their log entry. Object home
  repairs run on every reopen path (file-backed, native PMEM, pending
  recovery, test) before any object body is read.
- **Log retirement** in every scheme: a committed transaction's log block is
  retired once a later transaction of the same store commits, if it holds only
  committed images whose chunks are retired. Placement and guards were decided
  by model checking (design doc, "Log retirement";
  [logging-retirement-model](logging-retirement-model/README.md)).
- **GC** for in-place stores retires whole dead chunks first. Since 2026-11-18,
  it then compacts mixed chunks (live homes beside dead records) in one quiescent
  step, `PagedPostmark::InPlaceCompact`:
  - It runs inside a single GC call under exclusive admission: one attached
    Store, no user commit, no active transaction. So no write lock predates the
    move, and no copy certificate covers mutable bytes.
  - It classifies every selected record identity with the cycle's completed
    marks.
  - It copies the resident live homes at higher record versions, publishes them
    with an LP, installs them in the object directory, and retires the old
    chunks.
  - Recovery selects the highest-version record, so a cut before the LP keeps
    the old home and a cut after it keeps the copy. A writer that locks later
    refreshes its slot from the directory.
  - Home repair skips a pending undo or redo image taken from an older record
    than the selected home. Recovery had already applied that image before the
    copy was taken; reapplying it to the copy fails the header check.

  Model: [`relocation/in_place`](../../tests/transaction_gc_tla/relocation/in_place/README.md).
  Tests: `in_place_home_tests::persistent_gc_compacts_mixed_chunks_with_in_place_homes`
  and `mixed_chunk_compaction_recovers_under_every_cut`. The sliced mixed
  cleaner and control capture stay disabled for in-place homes.

Restrictions (rejected at setup): single-version visibility, object-table
addressing, lock-based concurrency control, the reference collector. Logs that
cannot overwrite in place (multi-region, volatile) keep publishing versions.

## Test suites

Full library suites on the server, after all changes:

| Build | Passed | Failed | Ignored |
|---|---|---|---|
| Default (Zero) | 2378 | 0 | 21 |
| `transaction-mvcc` | 2519 | 0 | 22 |
| `transaction-logging-undo` | 2348 | 0 | 70 |
| `transaction-logging-redo` | 2348 | 0 | 70 |

The in-place builds ignore 47 tests that need behaviour those builds exclude by
design (retained or interleaved collection, sliced reference collection,
compaction and copy certificates, control capture, versioned-object retained
views). They are marked with `cfg_attr(..., ignore = "...")` and still run in
every other build. (The final Undo/Redo counts include the manifest-tag test,
fixed and re-run on its own after the full run.)

## Crash-consistency verification

Persistence simulator: every flush and fence of the log (and memory file) is
cut, unflushed writes are dropped, and the store is recovered in a fresh Store.

| Test | Zero | Undo | Redo |
|---|---|---|---|
| Linear memory, 2 granules, after restart (88 cuts) | 0 violations | 0 | 0 |
| Linear memory, 2 granules, no restart (88 cuts) | 0 | 0 | 0 |
| Object, 2 fields, after restart | 0 of 50 | 0 of 66 | 0 of 66 |
| Object, 2 fields, no restart | 0 of 50 | 0 of 66 | 0 of 66 |
| Object + linear memory in one transaction (both files cut) | 0 of 118 | 0 of 104 | 0 of 104 |
| Crash right after the commit point | committed | committed | committed (replayed) |
| Persistent GC around in-place updates, reopen | pass | pass, 0 copies, home fixed | pass, 0 copies, home fixed |
| Linear memory, second commit in a store, which retires the first's log block (log cuts) | 0 of 80 | 0 of 98 | 0 of 100 |
| Optane storage, child crash right before the commit point (real fsdax) | old value | old value (home repaired) | old value |
| Optane storage, child crash right after the commit point (real fsdax) | new value | new value | new value (home replayed) |

Oracle: an acknowledged commit must survive; an unacknowledged one recovers
entirely old or entirely new, never a mix.

LazyFS (real FUSE, process kill, unsynced data lost; server build with the
Ubuntu 24.04 libfuse profile; primitive qualification 13/13): the linear-memory
fixture variant writes the object and two granules in each transaction.

| Fixture | Cases | Result |
|---|---|---|
| Base `96a1ab92dd` (before the restart fix) | quick + memory-file cuts | **fails**: crash after the memory-file sync recovers -1 (object 41, memory 42) |
| This branch | full campaign + memory-file cuts, 42 cases | all pass; the same cut recovers 41 |

Evidence: `logging-phase0-2026-11-14/lazyfs-tmemory-summary.json` and the
gzipped full reports beside it.

## Fixes made along the way

1. **Undo recovery after restart (data loss).** Granule versions restarted at
   zero, so undo records of a later process fell below committed floors and
   their rollbacks were skipped. Reopen now seeds versions above every undo or
   redo version in the log; object images use a runtime clock seeded the same
   way.
2. **Range-precise flushes.** Stores are tracked as dirty 64-byte lines per
   backing file (`block_region/dirty_lines.rs`); flushes write back only dirty
   lines. Optane: 2 MiB flushed per one-granule commit before, under 1 KiB
   after. The persistence simulator persists only dirty lines, so every
   simulator crash test now checks that no store escapes tracking.
3. **Optane vendor check** accepted only `0x8086`; real DCPMMs report `0x8089`.
4. **Allocator bootstrap scan** read every block's metadata separately on
   every commit; it now reads the block table once.
5. **Tests**: `pagemap` tests skip on kernels whose PAGEMAP_SCAN reports
   untouched pages as written (Linux 6.8.0); the CXL crash test and the new
   cut tests clear the thread's current transaction after an interrupted MVCC
   commit; hang guards sized for a loaded machine.
6. **Home repair on the Optane reopen path.** Only the file-backed reopen
   repaired in-place homes; the native PMEM and test reopens did not, so on
   Optane an Undo update that crashed before its commit point survived and a
   Redo update that crashed after it was lost. Every reopen path now repairs
   first; the new Optane crash tests fail without it.

## Per-commit overhead removed

With precise flushes, a one-granule commit on the Optane backend still took
about 2.4 ms. None of it was logging: it was region-wide work that every
transaction repeated. Profiling test `optane_pmem_commit_profile` (500
commits, release build, CPU 14, 2 GiB region):

| Step per commit | Before | After |
|---|---|---|
| Undo image and log entry | 1.4-1.7 ms | 25 µs |
| Commit point (includes undo-chunk retirement) | 0.56 ms | 10 µs |
| Publication setup | 0.46 ms | 6 µs |
| **Whole commit** | **~2.4 ms** | **48 µs** |

Five causes, each fixed:

1. **Allocator rebuilds.** Each commit rebuilt the allocator state from the
   whole region three or four times (`refresh_from_image`), so that a handle
   would see what other handles of the same file did. Every store to a backing
   is now counted, per backing and per mapping handle (`ImageStoreStamp`). A
   refresh is skipped when every store since this handle's last rebuild was its
   own and made inside an operation that keeps its allocator state current
   (`trusted_image_op`: appends, the commit marker, in-place home writes, and
   undo/redo chunk retirement, which now leaves the state a rebuild would), and
   no GC copy claim or append policy is active.
2. **Publication bootstrap.** Every transaction rescanned the region's control
   inventory to derive the stream-id floor. The issuer is shared per backing
   and raises its floor past every stream it issues, so the rescan is skipped
   while no region has an append policy and the authority is unchanged.
3. **Unsealed-region check.** Every rebuild dropped the cached "no control
   blocks" verification, and the next append rescanned all block metadata. A
   rebuild that follows only this handle's own stores keeps it; control
   allocations invalidate it themselves.
4. **First-touch faults on fsdax.** The first store to a never-written block
   of a `MAP_SYNC` file costs about 150 µs (see the Phase 0 closure), and every
   transaction's new log block was such a block. Strict-DAX region files are
   now zeroed when created or grown.

5. **First-fit allocation from block 0.** Each allocation scanned the block
   table from the start, past every live log block. Allocation now starts at
   a hint below which every block is in use, plus a set of blocks freed below
   it, which gives the same choice as a scan from block 0.

In a 16 GiB region (32,768 blocks) over 30,000 commits, the first and last
1,000 commits both average 47 µs, so cost no longer grows as the log fills.
Two test-only checks had been distorting this measurement: an O(streams)
cleanup in undo-chunk retirement (now constant time) and an invariant scan
over the allocator table (now off in measurement runs).

Test builds keep every skip honest: a skipped refresh still rebuilds and fails
if the held state differs or the rebuild had to write; a skipped bootstrap
still scans and fails if it observes a stream at or above the issuer's floor
(`file_backed_commits_skip_allocator_rebuilds` also checks that steady-state
commits rebuild nothing). The first full run caught a race in the bootstrap
check itself (it compared floors before and after the scan while other workers
issued streams); the check now runs inside the scan. The shortcuts assume no
other process writes the storage files while they are open; there is no
cross-process locking today either.

## Scheme comparison on Optane (and why it is not yet meaningful)

Benchmark driver, `optane-pmem` backend (fsdax), lock-based concurrency
control, linear-memory read-modify-write workloads (Zero and Undo both use
undo for linear memory; Redo uses redo), quick profile, 3 repetitions, NUMA
node 0. Median committed operations per second:

| Workload | Workers | Zero | Undo | Redo |
|---|---|---|---|---|
| disjoint-writes | 1 | 467 | 468 | 470 |
| disjoint-writes | 2 | 381 | 256 | 256 |
| disjoint-writes | 4 | 248 | 247 | 249 |
| disjoint-writes | 8 | 239 | 238 | 237 |
| hot-key | 1 | 465 | 466 | 464 |
| hot-key | 2 | 256 | 258 | 257 |
| hot-key | 4 | 245 | 250 | 247 |
| hot-key | 8 | 237 | 236 | 240 |

About 2.1 ms per commit for every scheme, and no scaling: commits serialize on
the shared storage lock while each one does the region-wide allocator work
above. The schemes cannot be told apart until that fixed cost is removed (the
single 381 cell is one outlier repetition set). Raw cells and orchestrator logs:
`logging-phase0-2026-11-14/optane-scheme-benchmark/`.

## Next steps

1. Remove the per-commit region-wide allocator work (reuse a stream's chunk and
   log block across transactions, or make allocator refresh incremental), then
   rerun the comparison. This is the prerequisite for any logging evaluation.
2. Object workloads in the benchmark harness (struct field and array element
   updates), so in-place homes are measured, not only linear memory.
3. Extend in-place homes to MVCC (undo log as version store) and to the
   concurrent collectors, as sketched in the design (§8).
