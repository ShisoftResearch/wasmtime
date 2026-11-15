# Logging schemes, Phase 0: verification results

Date: 2026-11-14. Branch `research/logging-schemes-2026-11-14` (from
`transaction` at `96a1ab92dd`). Design:
[2026-11-14-logging-scheme-interface-design.md](2026-11-14-logging-scheme-interface-design.md).
Phase 0 verifies the design's unverified assumptions (§6.6, §10), decides
flush precision, and adds an Optane backend to the benchmark harness. All
builds and runs used the Optane server (4 Intel Optane DCPMM, fsdax `dax=always`
on `/dev/pmem0`, CPU 14 / NUMA 0 for the microbenchmarks).

**Follow-up (2026-11-15):** every finding below has been fixed or designed
around, and the three logging schemes are implemented and verified; see
[2026-11-15-logging-schemes-results.md](2026-11-15-logging-schemes-results.md).
The last open item (§7, two recovery paths) was closed on the same day: one of
them was a real gap, see "Closure" at the end.

## Summary

| # | Question | Verdict | Consequence |
|---|---|---|---|
| 1 | tmemory granule versions reset on restart, so undo recovery can skip a needed rollback | **Confirmed, real bug in today's Undo path** (single-version and MVCC) | Fix before any logging work: seed versions on reopen |
| 2 | Whole-chunk flushes | **Confirmed**: 2 MiB flushed per 8-byte commit on the Optane backend | Range-precise flushes are required before Optane results |
| 3 | No Optane path for tmemory in the harness | **Fixed in this branch**; also found and fixed an Optane vendor-check bug | Harness runs tmemory on fsdax |
| 4 | Copy certificates vs in-place writes | **Confirmed**: certificates are re-validated against destination bytes on every reopen and GC | In-place v1: disable compaction or re-certify on each in-place write |
| 5 | Reference collector and the GC commit delta | **No collector reads the delta**, but in-place changes must still invalidate the reachable cache | Change records must set `invalidates_reachable_cache` |
| 6 | Optimistic / timestamp CC reading an in-place home mid-commit | **Confirmed hazard**: reads are unserialized against commit | Keep rejecting OCC and TO for in-place objects |
| 7 | Recovery insertion point for in-place repair | Located (see below) | Apply before `transition(...)` in `open_file_backed_transition_inner` |
| 8 | New stream tags at or below `0x1fff_ffff` | **Refuted**: application streams are `0x2000_0000`-`0x3fff_ffff` | Design §2.5 needs a different encoding |

## 1. Undo recovery after a restart (data-loss bug)

Granule versions live in memory and start at zero in every process
(`vm/memory/tmemory.rs:655`, `:1060`, `:1365`). An undo record carries the
current version plus one (`tmemory.rs:392-401`). Recovery skips an undo record
whose version is at or below the committed floor for that granule
(`recovery/undo_recovery.rs:34-38`). Floors from an earlier process stay in the
log, so after a restart a later process's undo records can fall below them and
their rollbacks are skipped. Nothing seeds the versions on reopen; objects are
seeded (`region_runtime.rs:3733`, `committed_object_floors`), tmemory is not.

Tests (`transaction/restart_undo_tests.rs`, run in child processes that exit at
a test-only crash point just before the commit marker,
`vm/libcalls.rs` `crash_before_commit_lp_for_test`):

| Test | Result |
|---|---|
| Commit, crash before marker in the same process | Rolls back. Passes |
| Commit, restart, crash before marker | No rollback planned; abandoned write survives. **Fails** |
| Restart, commit until versions pass the floor, crash | Rolls back. Passes, which isolates the version reset as the cause |
| Same under `transaction-mvcc` | Same pattern: restart cases fail |

A single-granule write that survives a pre-marker crash looks like a commit
whose marker persisted, so the decisive test is atomicity. With the in-process
persistence simulator (`persistence_sim`, as in `cxl_failure_tests.rs`), which
drops every unflushed write at the cut, a two-granule transaction was cut at
every flush and fence event of both files:

| Case | Cuts | Violations |
|---|---|---|
| No restart | 88 | 0 |
| After a restart | 88 | **4**: memory-file cuts during the in-place writes recover `(new, old)`, a torn transaction |

Fix (next step, small): expose the recovered committed floors
(`UndoMetadata::committed`, `undo_recovery.rs:10`) through `RecoveredRegion`,
record them next to `record_file_backed_tmemory_pages`
(`region_runtime.rs:3748` and the store transition), and seed
`TMemoryGranuleInfo.version` where tmemory is created (`vm/instance.rs:304-320`).
Check that owner instance ids in `pack_tmemory_granule_id` are stable across
restarts. The restart tests above become the regression tests.

## 2. Flush precision

`flush_data_chunk` flushes the whole chunk and `flush_log_block` a whole 512 KiB
block (`block_region.rs:4587-4599`). Microbenchmark on fsdax
([flush.c](logging-phase0-2026-11-14/flush.c),
[msync.c](logging-phase0-2026-11-14/msync.c),
[results](logging-phase0-2026-11-14/flush-results.txt)), p50 over 20,000 writes:

| Write | Flush | CLWB + SFENCE (Optane backend) | msync (file-backed backend) |
|---|---|---|---|
| 64 B | written bytes | 0.15 µs | 4.7 µs (one 4 KiB page) |
| 64 B | 512 KiB | **240.7 µs** | 4.7 µs |
| 4 KiB | 512 KiB | 240.1 µs | 4.5 µs |

CLWB costs about 29 ns per line even when clean, so a whole-chunk flush costs
about 1,600 times a precise one. `msync` writes back only dirty pages, so the
file-backed backend is unaffected, and so are earlier Optane results, which
used it. Counting flushes in the harness (test-only counter in
`PersistEngine::flush`): one 8-byte tmemory commit on the Optane backend makes
17-19 flush calls covering 2,047 KiB and takes 2.9-4.5 ms.

Decision: implement range-precise flushes (flush the bytes written since the
last flush of that chunk or block) before any Optane logging comparison. Report
Optane results only with them.

## 3. Optane backend in the benchmark harness

- New `optane-pmem` backend kind (`benchmark/config.rs`, `storage.rs`), built
  through the runtime's native storage transition with
  `PersistentStorageBackend::OptanePmem`. Files go under
  `WASMTIME_TRANSACTION_BENCH_PMEM_DIR`; requests are rejected without the
  feature or the directory. The script adds `transaction-storage-optane` when
  the backend is requested. The Wasm-level tfunc controls are skipped for it,
  because checked native storage rejects tmemory modules (`reopen.rs:68-72`).
- **Vendor-check bug.** The Optane topology check accepted only NFIT vendor
  `0x8086` (`storage/cxl_topology.rs`). Real Optane DCPMMs report the JEDEC
  Intel id `0x8089` ([server-topology.txt](logging-phase0-2026-11-14/server-topology.txt)),
  so the Optane backend could never open storage on this server. It now accepts
  both, with a test using the real value.
- Smoke run (lockbased, disjoint writes, 1 worker, quick profile, unpinned,
  one repetition; [raw](logging-phase0-2026-11-14/harness-smoke-lockbased.jsonl)):
  volatile 327,167 commits/s; Optane backend 247 commits/s, consistent with the
  flush cost above. (The file-backed cell ran in the default temp directory on
  an ordinary disk, not on DAX, so its 112 commits/s is not comparable.)

## 4. Copy certificates

Recovery recomputes the full CRC of a certificate's destination in
`validate_materialize` on every reopen (`recovery/relocations.rs:63-71`,
`:537-541`, `gc_copy.rs:393-397`; also `recovery/retained.rs:551`). Later GC
cycles carry a certified current source forward only if its checksum matches,
and a mismatch is a hard error (`gc_copy/origin_index.rs:212-215`). A certificate
stays authoritative while its copied record is the object's winner. In-place
writes create no new version, so it would stay authoritative indefinitely and
fail. In-place v1 must disable compaction or re-certify on every in-place write.

## 5. GC commit delta

The delta built from publications (`libcalls.rs` ~1427) feeds only the
in-memory `PersistentGcState` marker (`state.rs:5724-5763`,
`object_gc.rs:321-337`). No durable collector reads it (Reference:
`state/reference.rs:89-108`; dispatch `state.rs:7724-7748`). However
`invalidates_reachable_cache` is set only for globals, table elements or
publications (`state.rs:5635-5637`); an in-place change with none of these would
leave a stale reachable set for the uncoordinated sweep. Change records must set
it.

## 6. Optimistic and timestamp concurrency control

Object reads (`read_canonical_object_request`, `state.rs:5019-5057`) read mapped
bytes without a lock. The only reader/committer exclusion is
`check_terminal_owner_conflict` (`region_runtime.rs:3681-3699`), which needs a
granule owner; OptimisticValidation and TimestampOrdering have none
(`optimistic_validation.rs:95-97`, `timestamp_ordering.rs:107-109`). Validation
would probably reject the reader later, but code could first run on a torn home,
which breaks opacity. Lock-based policies have owners. Keep the design's v1
rejection of OCC and TO for in-place objects.

## 7. Recovery insertion point

Bodies are first read in `materialize_reachable_objects` on the test path, and
earlier on the production path: under offset addressing,
`prepare_recovered_direct_chain_install` checks body CRCs
(`direct_chain_recovery.rs:341`, `:373`), and `prepare_durable_gc_recovery` may
retrace a retained cut. In-place repair should collect images during replay
(including the control-activation branch) and apply them in
`open_file_backed_transition_inner` between recovery and `transition(...)`
(`persist.rs:1829-1838`), with the matching points in the native-pmem path
(`:1654-1680`) and the test path (`region_runtime.rs:3730-3733`). Unverified:
whether `restore_control_cohort` or the native `adoption.resume` path
(`store.rs:2344-2377`) reads bodies.

**Outcome (2026-11-15).** The first implementation repaired homes only on the
file-backed path. The native PMEM transition
(`TxDurableLog::open_persistent_transition_for_runtime`) and the test path
(`TransactionRegionRuntime::open_file_backed_for_test`) recovered without
repairing, so on Optane a crash right before the commit point left an Undo
update in place, and a crash right after it lost a Redo update. Both now repair
before any body read, as does the pending-recovery transition
(`recover_owned_transition_for_runtime`) for completeness.
`restore_control_cohort` reads control seals and the physical inventory, not
object bodies. The `adoption.resume` path exists only for a left-over retained
cut or control capture, which Undo/Redo builds never create.

## 8. Stream ids

Application streams are issued from `0x2000_0000` to `0x3fff_ffff`
(`region_runtime.rs:68-70`, `:122-134`); reserved ids are
`0x1fff_fff8`-`0x1fff_fffe` (`recovery/closed_cuts.rs:232-247`). A proposed
`0xC000_0000 | id` tag would collide with existing tagged streams. The design
should carry the new data roles in the record (or the block kind), not in new
stream-tag bits.

## LazyFS

The external LazyFS campaign (`tests/transaction_lazyfs/`) uses an object-only
fixture, so it could not see this tmemory bug. The cut enumeration above uses
the in-tree simulator from the same failure-test family. Extending the LazyFS
fixture with a tmemory action is the real-FUSE confirmation for the fix and the
natural vehicle for the Undo/Redo crash matrices of Phases 3-5.

## Changes in this branch (uncommitted)

- `transaction/restart_undo_tests.rs`: restart and cut-enumeration tests (the
  two restart tests and the after-restart cut test fail until the fix).
- `vm/libcalls.rs`: test-only crash point before the commit marker.
- `vm/memory/tmemory/block_region.rs`: test-only flush counters.
- `transaction/benchmark/*`, `scripts/transaction-cc-bench.py`: `optane-pmem`
  backend.
- `transaction/storage/cxl_topology.rs`: accept NFIT vendor `0x8089`.
- Regression: benchmark, storage and topology tests pass in default and
  `transaction-storage-optane,transaction-storage-cxl` builds; the only failures
  are the restart tests that demonstrate the bug.

## Closure (2026-11-15)

- **§7 recovery paths: one real gap, fixed.** See the outcome under §7. New
  test `transaction/optane_home_recovery_tests.rs` (needs an fsdax directory in
  `WASMTIME_TX_PMEM_TEST_DIR`): a child process crashes at the test-only hook
  right before or right after the commit point of an object update on Optane
  storage, and the parent reopens and reads. With the fix it passes under Zero,
  Undo and Redo. With the native-path repair removed it fails as predicted:
  Undo reads `(42, 42)` after a crash before the commit point (expected
  `(41, 41)`), Redo reads `(41, 41)` after a crash after it (expected
  `(42, 42)`). The simulator cut tests had not caught it because they run on
  file-backed storage only.
- **Optane first-touch faults (harness, §3).** On fsdax with `MAP_SYNC`, the
  first store to a block the filesystem has not written yet costs about
  150 µs (filesystem allocation plus a synchronous metadata commit), whether
  the file is sparse or `fallocate`d; after the range is written with zeros it
  costs 0.8-3 µs ([fault.c](logging-phase0-2026-11-14/fault.c),
  [zero.c](logging-phase0-2026-11-14/zero.c)). Every transaction allocates a
  fresh log block, so this cost hit every commit. Strict-DAX region files are
  now zeroed when created or grown (about 1 s per 2 GiB, once).
- **Benchmark driver and test-build checks (harness, §3).** The driver runs as
  a `cargo test` binary. The allocator-refresh and bootstrap skips added in the
  commit-overhead work are cross-checked by a full rebuild in test builds, which
  made measured commits cost about 24 ms. The driver and the profiling test now
  turn those checks off for their process; the test suites keep them.
