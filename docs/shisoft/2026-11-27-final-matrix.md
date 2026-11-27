# Final matrix (2026-11-27)

The last correctness matrix before the freeze decision. No source was changed
or measured as an A/B in this round. The main line under test is
`research/interface-consolidation-2026-11-19` at **`e5541a4fb6`** (tip).
Since the 2026-11-25 matrix (`63e339de08`, "11-25" below), these were merged:
the freeze QA fixes (`fe0da9005e`), N1 DAX write-back ownership
(`3520ff94cd`), N2 wound cleanup and the LockBased lost-update fix
(`744a76a193`), the TMemory partial-write test (`d5e9de54ee`), the test
timing bounds (`818238f7f2`), the storage gaps (`3cffb471d7`..`bba9c7de27`)
and the guest/GC/CC gaps (`be900337ab`, `e5541a4fb6`). None of them changed
`scripts/`, `tools/` or any `Cargo.toml`, so the 11-25 commands apply
unchanged. This note is the only commit on `docs/final-matrix-2026-11-27`,
on top of `e5541a4fb6`.

Trees (each a `git archive` of the named commit, without `docs/shisoft`; the
md5 of every file is checked against `TREE.txt` / `TREE-old.txt`):

| label | commit | role |
| --- | --- | --- |
| `tip` | `e5541a4fb6` | the main line under test (every row) |
| `old` | `63e339de08` | the 11-25 matrix tree: test lists, check-row warnings and rustfmt, for the accounting only |

**Everything ran on Selene** (Optane PMEM + CXL, 112 cores), work dir
`/mnt/nvme-scratch/shisoft/final-matrix-20261127`. Genoa was not used (it is
under maintenance); the rows the earlier matrices ran on Genoa ran on Selene.
Toolchain: rustc 1.100.0 (`0ef1bc386`, 2026-11-09) from
`rust-toolchain.toml`, `RUSTUP_TOOLCHAIN` unset, `CARGO_INCREMENTAL=0`;
Gradle required (`PATH=$HOME/.cache/twasm-bin:$PATH
TRANSACTION_KOTLIN_REQUIRE_GRADLE=1`). Expected counts are the 11-25 counts
plus the tests added since. Driver `fm27-main.sh`; it ran from 12:52 to 17:20.

**No Zero A/B was run, by the author's decision.** Commit scaling and the CC
benchmark ran as records.

## Summary

- **Correctness: everything passes. 0 failed, 0 skips, no reruns needed.**
  That covers 18 lib suites, 18 check rows, 66 test lists, the 14-build CC
  integration grid, 12 crate integration rows, the module check (48 PASS, 0
  FAIL), the compile policy, real-fsdax PMEM Zero/Undo/Redo, CXL, 18 root
  rows (6 each under lock-based, OCC and TO), 4 extra lock-based root rows,
  the tools crate and Kotlin.
- **Every count difference is accounted for by tests added since 11-25. No
  test was removed or renamed.** Each lib list gains 20 tests common to all
  builds, plus 0 to 3 build-specific tests (MVCC +1, parallel GC +1, Undo +1,
  single-version Redo +2, Zero with table addressing +1). Every lib suite and
  module-check count equals 11-25 plus exactly that number; ignored counts
  are unchanged. The crate, root, tools and Kotlin lists are identical to
  11-25, and so are their counts. The 11-25 failure (the lane test under TO +
  Undo) did not recur: that row passed 101 / 6 ignored.
- **Static**: gate count **1235** (11-25: 1237). Interface reference
  **42 traits, 444 members, documented 100%** (11-25: 445 members, 356
  methods, now 355). rustfmt **667 hunks in 154 files** (63e339de08: 669 in
  154). Distinct `cargo check` warnings went from **79 to 71**: 8 are gone
  and none is new. Among the 8 are the three 11-25 findings.
- **Records**: CC benchmark quick profile, **14 policies, 560 cells, 0
  failures**. Commit scaling of tip: **28.3 / 32.3 / 37.3 / 53.2 µs** mean
  commit at 1 / 2 / 4 / 8 workers (11-25: 28.0 / 31.3 / 36.1 / 45.0). 1 to 4
  workers are within 3.5% of 11-25. At 8 workers the mean is +18%, and the
  reps rise from the second on (48.5, 44.1, 53.2, 54.8, 57.6 µs). See D.1: this
  is a record, not an A/B, and its cause is not established.

## A. Lib, check, list and crate rows

Scripts: the 11-25 `fm25-*` scripts, renamed `fm27-*`, with Selene paths.
Changes to the protocol are listed under "Protocol changes".

### Test lists, and what changed in the tests

The **66 test lists** of the protocol (60 lib builds and the 6 root
integration rows), plus 14 crate integration lists (the 12 crate rows and
the nowait-abort CC grid builds, which carry a cfg-gated test) and the two
tools crates, ran on **both** trees: 82 lists each, all rc=0.
`fm27-listdiff.sh` diffed each tip list against the same list of
`63e339de08` (`evidence/lists-diff/`):

- **0 tests removed in any list.**
- **Unchanged**: all 14 crate lists, the 6 root lists
  (107/107/119/119/122/122, as at 11-25), `wasmtime-transaction-tools` (151)
  and `tools/transactional-kotlin` (129).
- **+20 in every lib list (60 of 60):**
  - 8 `runtime::vm::memory::tmemory` tests (N1 and the storage gaps):
    `block_region::tests::dax_flush_writes_back_lines_another_thread_took_and_has_not_fenced`,
    `dirty_lines::tests::taken_lines_stay_in_flight_until_the_taker_fences`,
    `persistence_sim::tests::file_backed_growth_cuts_reopen_at_the_old_or_the_new_block_count`,
    `dirty_bound_tests::{rebuildable_forward_cell_stores_mark_no_line,
    commit_cycles_that_roll_streams_over_leave_no_dirty_line}`,
    `control_retirement::tests::linear_image_retirement_failed_flush_retry_writes_back_and_fences`,
    `control_reservation::tests::{reusable_chunk_generation_skips_an_exhausted_retired_span,
    native_chunk_allocation_skips_an_exhausted_retired_span}`;
  - 12 `runtime::transaction::` tests: `tests::cc::wound_cleanup::*` (5:
    N2), `tests::cc::blind_write::*` (2),
    `tests::cc::tmemory_partial_write::tmemory_partial_write_keeps_a_commit_between_snapshot_and_acquisition`,
    `tests::transaction_tarray_of_funcref_filled_from_telem_reads_back`,
    `tests::transaction_tarray_constructors_refuse_lengths_the_heap_cannot_hold`,
    `object_heap::arena_heap_tests::array_record_admission_refuses_a_length_the_heap_cannot_hold`,
    `in_place_home_tests::persistent_gc_report_times_no_control_capture_that_never_runs`.
- **Build-specific** (only in the builds named; the number of lists is in
  brackets):
  - MVCC [30]: +1 `tests::mvcc::mvcc_failure_after_the_acknowledged_commit_point_keeps_the_durable_commit`;
  - parallel GC [18]: +1 `state::parallel_snapshot::tests::parallel_gc_worker_error_leaves_no_dead_trace`;
  - Undo [18]: +1 `in_place_home_tests::undo_home_store::commit_failing_on_entering_the_commit_point_restores_the_home`;
  - single-version Redo [6]: +2 `in_place_home_tests::redo_home_store::{commit_failing_on_entering_the_commit_point_leaves_no_pending_entry,
    a_retirement_counted_before_a_store_reset_does_not_wrap_the_gauge}`;
  - Zero with table (handle) addressing [16]: +1
    `zero_nonmoving_gc_tests::a_call_stopped_by_a_source_lease_reports_the_cycles_marks`.

So a lib row gains 20 plus its build-specific tests. For example `none` gains
20 + 1 (Zero, table) = 21. `mvcc` gains 20 + 1 + 1 = 22.
`parallel + undo + mvcc` gains 20 + 1 + 1 + 1 = 23.

### 18 lib suites (`cargo test -p wasmtime --lib`, `-j 32`, `--test-threads 32`)

All rc=0 with 0 failed, at most 3 at a time. Every ignored count equals
11-25, and every passed + ignored equals the tip test list of that build.

| row | passed / ignored | 11-25 | difference | accounted |
| --- | --- | --- | --- | --- |
| none (Zero, table, single-version, lock-based) | 2491 / 23 | 2470 | +21 | 20 + Zero-table |
| mvcc | 2641 / 24 | 2619 | +22 | 20 + MVCC + Zero-table |
| offset | 2734 / 23 | 2714 | +20 | 20 |
| offset + mvcc | 2911 / 24 | 2890 | +21 | 20 + MVCC |
| undo | 2487 / 61 | 2466 | +21 | 20 + Undo |
| redo | 2490 / 61 | 2468 | +22 | 20 + 2 single-version Redo |
| offset + undo + mvcc | 2944 / 60 | 2922 | +22 | 20 + MVCC + Undo |
| offset + redo + mvcc | 2942 / 60 | 2921 | +21 | 20 + MVCC |
| gcmoving | 2770 / 25 | 2750 | +20 | 20 |
| gcmoving + redo + mvcc | 2979 / 63 | 2958 | +21 | 20 + MVCC |
| parallel + undo + mvcc | 2669 / 61 | 2646 | +23 | 20 + MVCC + parallel + Undo |
| parallel + mvcc | 2646 / 26 | 2623 | +23 | 20 + MVCC + parallel + Zero-table |
| nowait-abort + mvcc | 2615 / 24 | 2593 | +22 | 20 + MVCC + Zero-table |
| strict-2pl | 2455 / 23 | 2434 | +21 | 20 + Zero-table |
| wound-wait + mvcc | 2626 / 24 | 2604 | +22 | 20 + MVCC + Zero-table |
| wait-die | 2472 / 23 | 2451 | +21 | 20 + Zero-table |
| optimistic-validation + offset + undo | 2718 / 62 | 2697 | +21 | 20 + Undo |
| timestamp-ordering + mvcc + offset + redo | 2917 / 60 | 2896 | +21 | 20 + MVCC |

The test phases took 267–862 s per row (`evidence/suite/summary`).

### Check rows (`cargo check --lib --tests`)

18 rows (12 scheme/visibility/addressing rows and 6 CC rows): all rc=0 with
0 errors, on tip and on `63e339de08`. The `63e339de08` warning counts
equal the 11-25 counts row for row (53..68), so `old` stands in for the 11-25
`.warn` files, which are on Genoa. Warnings per row, tip / old:

| rows | tip | old | difference |
| --- | --- | --- | --- |
| none, mvcc, undo, redo, undo-mvcc, redo-mvcc | 46, 50, 49, 49, 52, 52 | 53, 57, 56, 56, 59, 59 | −7 |
| cc-strict-2pl, cc-nowait-abort, cc-wound-wait, cc-wait-die | 47, 51, 51, 47 | 54, 58, 58, 54 | −7 |
| offset, offset-mvcc, offset-undo, offset-redo, offset-undo-mvcc, offset-redo-mvcc | 58, 61, 61, 61, 64, 64 | 61, 64, 64, 64, 67, 67 | −3 |
| cc-optimistic-validation, cc-timestamp-ordering | 62, 65 | 65, 68 | −3 |

See "C. Static" for the distinct warnings.

### CC policy grid, 14 integration builds

7 CCs × {single-version, MVCC}, the four `crates/wasmtime` `transaction_*`
targets, `-j 32`, `--test-threads 32`: all rc=0, 0 failed, 1 ignored each. 39
passed (nowait-abort 40) single-version and 42 (nowait-abort 43) MVCC: equal
to 11-25. The crate lists are unchanged.

### Module selection and the 14 CC profiles

`scripts/transaction-component-modules-check.py --jobs 32` (with a git
stand-in for `rev-parse HEAD`, since the tree is an archive): **`matched=True`,
14/14 profiles, 48 PASS and 0 FAIL** (11-25: 48 / 0). `inputs_unchanged`
and `lock_unchanged` are true. `default-full` 2491 / 23 and `mvcc-full`
2641 / 24 equal the `none` and `mvcc` lib suites. The `runtime::transaction::`
tests per profile (passed / ignored; 0 failed):

| CC | single-version | 11-25 | MVCC | 11-25 |
| --- | --- | --- | --- | --- |
| lockbased | 1445 / 17 | 1432 | 1592 / 18 | 1578 |
| no-wait | 1419 / 17 | 1406 | 1566 / 18 | 1552 |
| optimistic | 1418 / 17 | 1405 | 1571 / 18 | 1557 |
| strict-2pl | 1409 / 17 | 1396 | 1561 / 18 | 1547 |
| timestamp | 1417 / 17 | 1404 | 1564 / 18 | 1550 |
| wait-die | 1426 / 17 | 1413 | 1575 / 18 | 1561 |
| wound-wait | 1428 / 17 | 1415 | 1577 / 18 | 1563 |

Every single-version profile is **+13** and every MVCC profile is **+14**.
That is the lib-row addition restricted to `runtime::transaction::`: the 12
common `runtime::transaction::` tests plus the Zero-table test, and in MVCC
also the MVCC test. The 8 `tmemory` tests are outside the filter. Ignored
counts equal 11-25. The rejected selections fail as intended: no CC gives
`transaction requires one transaction concurrency-control feature`, and two
CCs give `select exactly one transaction concurrency-control feature: ...`.
The module check ran from 12:52 to 16:40.

### Compile policy (supported and rejected)

- `scripts/transaction-compile-policy-check.py --run`: default,
  default-mvcc, offset and offset-mvcc all rc=0.
- Rejected, Undo + Redo: `cargo check --features
  transaction-logging-undo,transaction-logging-redo` fails in the build
  script (rc=101) with `select at most one primary logging scheme`, as
  intended.
- The rejected no-CC and two-CC selections are covered by the module check,
  above.

### Crate integration tests (`crates/wasmtime/tests`)

The four `crates/wasmtime` integration targets, 12 rows, `-j 32`,
`--test-threads 32`: all rc=0, 0 failed, 1 ignored each, **equal to 11-25**.

| row | passed | 11-25 |
| --- | --- | --- |
| zero, undo, redo | 39 each | 39 |
| mvcc, undo-mvcc, redo-mvcc | 42 each | 42 |
| offset, offset-undo, gcmoving-undo | 41 each | 41 |
| offset-mvcc, offset-redo-mvcc, offset-undo-mvcc | 44 each | 44 |

### cc-bench runner tests

`python3 -m unittest discover -s scripts/tests -p
'test_transaction_cc_bench*.py'`: 30 tests, OK.

## B. PMEM, CXL, root rows, tools (Selene chain)

`fm27-selene.sh` is `fm25-selene.sh` with this round's paths. It ran
sequentially (one Gradle user at a time) in one of the three test slots.
PMEM dir `/mnt/wasmtime-optane-gc/wasmtime-dcpmm/final-matrix-20261127`
(removed after). 0 skips in every row. Gradle: 0 daemons after the chain and
before the records.

| row | 11-25 | actual (passed / ignored) |
| --- | --- | --- |
| PMEM Zero / Undo / Redo (real fsdax) | 7 / 7 / 7 | 7 / 7 / 7 |
| CXL | 20 / 1 | 20 / 1 |
| root rows, lock-based: zero, undo, mvcc, offset-mvcc, offset-redo-mvcc, gcmoving-undo | 101/101/101/115/115/112 | 101/101/101/115/115/112 (6/6/6/7/7/7 ignored) |
| the same 6 rows, optimistic validation | same | same |
| the same 6 rows, timestamp ordering | 101 / **100 + 1 failed** / 101 / 115 / 115 / 112 | 101/101/101/115/115/112, **0 failed** |
| extra lock-based root rows: offset, redo, undo-mvcc, redo-mvcc | 112/101/101/101 | 112/101/101/101 |
| `wasmtime-transaction-tools` | 151 / 0 | 151 / 0 |
| `tools/transactional-kotlin` | 126 / 3 | 126 / 3 |

The root, tools and Kotlin lists are unchanged (A). As a second check, the
names of the tests run in each of the 28 Selene logs equal those of the same
log of the 11-25 Selene run (`evidence/out-names-vs-1125/summary`, 0
differences in every log). The 11-25 failure,
`rust_lane_workers_allocate_from_separate_chunks` under TO + Undo, passed:
that row has 101 passed and 6 ignored. It carries the test fix
`416ee2d77b`.

## C. Static

- **Gate count**: `grep -rcE 'feature *= *"transaction-' crates --include='*.rs'`
  = **1235** (`63e339de08` and 11-25: 1237; the storage gaps removed 2).
- **Interface reference** (`scripts/interface-reference/build.sh` on the
  `e5541a4fb6` worktree, output outside the repository): `ok traits=42
  methods=355 members=444 documented=100%`, `missing=[]`, `undocumented=0`
  (11-25: 356 methods, 445 members). Implementation page: `ok impls=62
  fields=137 members=920 aliases=34 documented=100%`, 0 types without a
  **Selected by:** paragraph (11-25: 923 members).
- **rustfmt** (report only): `cargo fmt --all --check` gives **667 hunks in
  154 files** (`63e339de08`: 669 in 154, as at 11-25). Of these, 633 hunks in
  139 files are transaction or `tmemory` paths (635 in 139). The two fewer
  hunks are in `tmemory/block_region.rs` (23 to 22) and
  `tmemory/block_region/append_policy/capture.rs` (7 to 6).
- clippy was not run in this round.

### Distinct `cargo check` warnings

Over the 18 check rows there are 71 distinct warnings on tip and 79 on
`63e339de08`. **0 are new**, and 8 are gone (`evidence/chk-diff/changed.txt`;
in brackets, the number of rows that showed it):

| gone | rows |
| --- | --- |
| `transaction/mod.rs`: unused imports `GcObjectRecordRef` and `read_gc_object_ref_in_view` (11-25 finding) | 18 |
| `vm/libcalls.rs`: unused variable `state` | 18 |
| `gc/enabled/rooting.rs`: method `prepare_transaction_root_fixups` is never used (11-25 finding) | 10 |
| `gc/enabled/rooting.rs`: enum `TransactionRootSlot`, struct `PreparedTransactionRootFixups`, field `transaction_root_owner`, methods `address`/`read`/`write` (4 warnings) | 10 |
| `store/transaction_stack_roots.rs`: method `publish_direct_reference_transform_admitted` is never used (11-25 finding) | 8 |

`e0a5b0ae86` cleared the three 11-25 findings. In `rooting.rs` it also
cleared the four warnings of the helper types that only that method used.
The 10 rows are those without offset addressing, and the 8 are the 6
offset rows plus OV and TO. That gives −7 per row without offset addressing
and −3 per offset row, as in the check table.

## D. Records (Selene)

Both ran last, with nothing else running (load < 2; 0 Gradle daemons, 0
cargo/rustc processes in `records-preflight.txt`).

### 1. Multi-worker commit scaling (record)

`fm27-scale.sh` (`fm25-scale.sh` with this round's paths):
`optane_pmem_multi_worker_commit_profile`, 4000 commits per worker, disjoint
granules, `numactl` node 0, Optane fsdax, 5 reps, idle check (load < 0.5)
before each rep. The release lib test binary with `transaction-storage-optane`
was **built on Selene this time** (`fm27-stbuild.sh`; at 11-25 it was built
on Genoa). It is the same command and toolchain, `st-tip`, 70719184 bytes,
md5 in `st-md5.txt`. Median (min..max) of the mean commit time, and total
commits per second:

| workers | tip | total | 11-25 tip (information) |
| --- | --- | --- | --- |
| 1 | 28.3 µs (28.2..28.7) | 35k/s | 28.0 µs (27.9..28.1) |
| 2 | 32.3 µs (32.2..32.7) | 62k/s | 31.3 µs (30.9..31.8) |
| 4 | 37.3 µs (36.7..37.7) | 107k/s | 36.1 µs (35.7..36.7) |
| 8 | **53.2 µs (44.1..57.6)** | 150k/s | 45.0 µs (41.8..47.5) |

One to four workers sit within 1–3.5% of 11-25. **At 8 workers the median
is 18% higher.** The five reps were 48.5, 44.1, 53.2, 54.8 and 57.6 µs, so
the mean rises from the second rep on. 8 workers varied most at 11-25 too, but less
(41.8..47.5). This round has no A/B, so the record cannot attribute the
shift. Three candidates are plain: the code merged since 11-25 (N1 changes
which thread writes back a DAX line that several flushes share; the storage
gaps change the append roll-over and retirement paths); the build machine
of the binary; and the state of the PMEM device and machine on the day. The Zero A/Bs of those merges used the
single-worker harness, so none of them measured multi-worker commits. Only
an interleaved run of this binary and the 11-25 `st-tip` could tell the
first two apart. The 11-25 binary is still in the local
`~/.cache/wasmtime-final-matrix-20261125/bin/st-tip`. That run was not done
here.

### 2. CC benchmark (record)

`scripts/transaction-cc-bench.py` on tip, quick profile (100 ms warmup,
500 ms measurement, one repetition), 14 builds × {vmemory, file-backed} ×
{read-only, disjoint-writes, hot-key, write-skew} × {1, 2, 4, 8, 16} workers,
after the commit-scaling record: **14 policies, 560 cells, 0 failures**
(`ccbench/summary.txt`, `run.log`). A git stand-in answered the commit and
` D docs/shisoft` (`ccbench/env.txt`). Each cell is a single 500 ms
measurement. The rows are records, not a comparison. Some rows, in
committed ops/s:

| policy | vmemory disjoint w=1 / w=16 | vmemory hot-key w=1 / w=16 | file-backed hot-key w=1 / w=8 / w=16 |
| --- | --- | --- | --- |
| lockbased | 215816 / 55553 | 244665 / 490 | 2092 / 951 / 564 |
| optimistic | 169067 / 56697 | 282533 / 2417 | 2030 / 1103 / 748 |
| timestamp | 200083 / 49465 | 283790 / 2757 | 2104 / 1143 / 755 |
| wait-die | 161309 / 48811 | 264531 / 429 | 2088 / 619 / 319 |
| wound-wait | 165356 / 52226 | 155210 / 561 | 2044 / 551 / 262 |
| mvcc-optimistic | 161375 / 48872 | 151574 / 6519 | 1784 / 1430 / 1038 |
| mvcc-wait-die | 184477 / 48307 | 207828 / 675 | 1934 / 558 / 275 |
| mvcc-wound-wait | 139176 / 48157 | 110432 / 259 | 2001 / 499 / 139 |

File-backed hot-key is within about 20% of 11-25 in every row shown,
except lock-based at 16 workers (564 against 301).

## Failures

None. No row failed, so nothing was rerun, triaged or bisected, and no
patch was prepared.

## Protocol changes from 11-25 (harness, not product)

- **All rows on Selene.** The lib suites, check rows, lists, CC grid, crate
  rows, module check, compile policy and the commit-scaling build ran on
  Genoa at 11-25.
- **Parallelism**: lib suites `-j 32 --test-threads 32` (11-25: `-j 24`,
  default threads on 192 cores). The CC grid and crate rows also ran with
  `-j 32 --test-threads 32`. The Selene chain ran with `CARGO_BUILD_JOBS=32
  RUST_TEST_THREADS=32` (11-25: 112 default threads). At most 3 test jobs ran
  at once, the module check counted as one. The module check (internal
  `--test-threads=4`, unchanged) ran from the start, alongside the
  compile-only phase (lists and check rows at `nice 10`, `-j 14` / `-j 21`).
  The 1-minute load never exceeded 40 in the 5-minute samples.
- **TMPDIR** per job on the NVMe scratch (11-25 lib/crate rows:
  `/dev/shm`).
- **Accounting baseline**: the lists, check rows and rustfmt ran on
  `63e339de08` too, because the 11-25 lists and `.warn` files are on Genoa.
  The `63e339de08` warning counts, rustfmt totals and the counts implied by
  its lists equal the 11-25 numbers, so this baseline is the 11-25 matrix. The
  lists gained the crate, tools and Kotlin lists (82 per tree, not 66).
- **rustfmt parse**: rustfmt 1.11 prints `Diff in <path>:<line>:`, not
  `... at line`. The first static pass used the 11-25 pattern and counted
  files as hunks. The hunk files were recomputed from the kept
  `fmt-all.diff`, and `fm27-static.sh` was fixed. The totals are unaffected.
- The commit-scaling binary is now built on Selene (D.1).

## Evidence

Selene `/mnt/nvme-scratch/shisoft/final-matrix-20261127/evidence` (73 MB):
`COMMIT`, `OLD.COMMIT`, `TREE.txt`, `TREE-old.txt`, `scripts/` (`fm27-*`),
`main.log`, `lists-tip/`, `lists-old/`, `lists-diff/` (`summary`,
per-list `.added`/`.removed`, `added-all.txt`), `chk-tip/`, `chk-old/`,
`chk-diff/`, `suite/`, `int/`, `crate/` (summary and log per row),
`modules/` + `modules.out` + `modules.summary`, `policy/`, `policy.out`,
`reject-undo-redo.log`, `extra.summary`, `ccbench-unit/`, `static/{tip,old}/`
(gates, `fmt-all.diff`, hunks per file), `out/` (the Selene chain: `summary`,
PMEM/CXL/tools/Kotlin logs, `rows-*`), `out-names-vs-1125/`, `scale/` (build
summary, `binaries.md5`), `scale-final/` (`results`, `summary.txt`,
`idle.log`), `st-md5.txt`, `ccbench/` (`summary.txt`, `run.log`, `env.txt`,
`results/`), `records-preflight.txt`, `records.summary`, `disk.log`. The
interface reference output and the accounting notes are in the local
`~/.cache/wasmtime-final-matrix-20261127/` (`iref/`, `iref.out`,
`notes-accounting.txt`).

Peak disk 64 G (54 five-minute samples). The Selene build trees, the binary and
the PMEM subdir were removed after the run; `evidence/` is kept.
