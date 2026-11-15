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
  repairs run in `open_file_backed_transition_inner` before any object body is
  read.
- **GC** for in-place stores reclaims whole dead chunks only (no copying, no
  control capture), so homes never move and no copy certificate covers mutable
  bytes.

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

## Remaining cost: region-wide allocator work per commit

With precise flushes, a one-granule commit on the Optane backend still takes
about 2.4 ms (500-commit mean, release build). Test-only phase timers show
where (4096-block log):

| Phase | Mean |
|---|---|
| Image log (append data + log entry) | 1.4-1.7 ms |
| of which: image refresh before the data append | 0.29 ms |
| of which: region append (first-fit chunk allocation) | 0.33 ms |
| of which: image refresh before the log append | 0.28 ms |
| Commit point (includes undo-chunk retirement) | 0.56 ms |
| Publication ids (allocator bootstrap) | 0.46 ms |
| Flushes and fences | ~1.5 µs each |

Each transaction gets a new stream, so every commit allocates a new data chunk
and log block, and allocation refreshes allocator state from the whole region.
This cost is independent of the logging scheme and proportional to the region
size. It is the next performance target, before scheme throughput comparisons
can be read as anything but this overhead.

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
