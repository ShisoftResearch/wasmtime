# Final matrix (2026-11-25)

The correctness matrix after the interface-consolidation merges, before the
freeze review. This round measured and changed no source. Main line
`research/interface-consolidation-2026-11-19` at **`63e339de08`** (tip). The
current main-line tip `d43f62a02e` differs from it only in docs and comments
(no non-comment line of any `.rs`, `.py`, `.sh` or `.toml` file changed).
Every row ran on `63e339de08` except one: after the triage below, the author
approved a test-only fix, committed on the main line as **`416ee2d77b`** (on
`d43f62a02e`), and the timestamp ordering + Undo root row was rerun on it. In
code paths, `416ee2d77b` differs from `63e339de08` only in
`tests/transaction_rust_toolset.rs`; everything else is docs and comments.
This note and a pointer line in `2026-11-23-final-matrix.md` are the only
commit, on `docs/final-matrix-2026-11-25`, on top of `416ee2d77b`.

Trees (each a `git archive` of the named commit):

| label | commit | role |
| --- | --- | --- |
| `tip` | `63e339de08` | the main line under test |
| `base` | `76770f8815` | the 2026-11-23 matrix merge on the main line (failure triage only) |
| `fix` | `416ee2d77b` | the main line with the approved lane-test fix (the TO + Undo root row rerun) |

Toolchain: rustc 1.100.0 (`0ef1bc386`, 2026-11-09) everywhere, from
`rust-toolchain.toml` on Selene and `RUSTUP_TOOLCHAIN=1.100` on Genoa.
`CARGO_INCREMENTAL=0`. Expected counts are those of the 2026-11-23 matrix
(`d614aabf48`, "11-23" below).

**No Zero A/B was run in this round, by the author's decision.** Commit
scaling and the CC benchmark ran as records, not as comparisons.

## Summary

- **Correctness: everything passes, after one test fix.** Every
  count differs from 11-23 only by tests that were added, removed or renamed
  since, each accounted for below. The 11-23 Failure 1 (offset + Undo/Redo +
  MVCC in `transaction_offset_refs`) now passes. There were 0 skips.
- **One failure: a pre-existing race in a stale test expectation, fixed in
  `416ee2d77b`.**
  `rust_lane_workers_allocate_from_separate_chunks`
  (`tests/transaction_rust_toolset.rs`) failed once in the Selene root row
  timestamp ordering + Undo, with `transaction write conflict: timestamp
  ordering write version changed` on a push into the worker's own chunk.
  It is **pre-existing**: on Selene, interleaved with 60 tip runs (0
  failures), `76770f8815` failed 2 of 60 the same way. Over all tip runs it
  failed 2 times in 81 on Selene (the root row, 1/20, 0/60) and 0 in 60 on
  Genoa. It is the doomed-claim interference that the test already allows as
  "read version changed", caught at a second write instead of at a read. The
  test-only patch that also accepts "write version changed" passed 60/60; the
  author approved it as `416ee2d77b`. On `416ee2d77b` the whole TO + Undo
  root row passes (101 / 6 ignored) and the test passes 20/20 more (see
  "Failure").
- **Module check passes**: 14/14 CC profiles, 48 PASS and 0 FAIL,
  `matched=True`, inputs and `Cargo.lock` unchanged. Every profile's
  `runtime::transaction::` count is 11-23 − 3 plus its CC tests.
- **Static checks**: gate count 1237 (11-23: 1279), interface reference 42
  traits, `documented=100%`. rustfmt 669 hunks in 154 files (679 in 155).
  Three new distinct `cargo check` warnings, all dead code or unused imports
  left by the reductions (findings, below).
- **Records**: the CC benchmark quick profile ran all 14 policies, 560 cells,
  0 failures; its wait-die, wound-wait, mvcc-wait-die and mvcc-wound-wait rows
  replace the 11-23 rows. Wait-die file-backed hot-key at 16 workers commits
  346 ops/s (it hung at 11-23). Commit scaling of tip: 28.0 / 31.3 / 36.1 /
  45.0 µs mean commit at 1 / 2 / 4 / 8 workers.

## A. Correctness, Genoa

Genoa (192 cores, no PMEM), work dir
`~/.cache/wasmtime-final-matrix-20261125`, tree `trees/tip`
(`63e339de08`). The scripts are the 11-23 `fm-*` scripts, renamed `fm25-*`
(driver `fm25-genoa.sh`).

What changed in the tests since 11-23 (from the test lists, `lists-diff/`):

- **−10, NUMA and ThreadOwned removal.** Three
  `persist_region_set::tests::multi_region_durable_log_*thread_owned*`,
  `tests::multi_region_config_rejects_negative_numa_node`, three
  `tmemory::numa::tests::parse_cpu_list_*` and three
  `tmemory::region::tests::region_set_*` tests went with the removed code.
- **One rename**: `multi_region_deferred_undo_retirement_uses_recorded_region_after_owner_changes`
  is now `..._after_selection_changes`.
- **+1**: `persist::tests::durable_region_flush_failure_keeps_unflushed_work_pending`
  (the flush test).
- **CC tests** (only in the builds of that CC): wait-die +5, wound-wait +4,
  timestamp ordering +2, optimistic validation +1: the queueing tests of the
  wait-die liveness fix, and tests of read-version handling
  (`timestamp_ordering_refused_read_leaves_no_trace`,
  `*_defers_changed_read_version_of_write_to_commit`).
- **+1 crate integration test**:
  `checked_file_backed_storage_persists_transactional_linear_memory`
  (`crates/wasmtime/tests/transaction_persistence.rs`, `03728ce658`).

So each lib row is 11-23 − 9 (−11 + 2), plus the CC tests of its policy.

### 18 lib suites (`cargo test -p wasmtime --lib`)

All rc=0 with 0 failed. Ignored counts equal 11-23 in every row.

| row | passed / ignored | 11-23 | difference |
| --- | --- | --- | --- |
| none (Zero, table, single-version, lock-based) | 2470 / 23 | 2479 | −9 |
| mvcc | 2619 / 24 | 2628 | −9 |
| offset | 2714 / 23 | 2723 | −9 |
| offset + mvcc | 2890 / 24 | 2899 | −9 |
| undo | 2466 / 61 | 2475 | −9 |
| redo | 2468 / 61 | 2477 | −9 |
| offset + undo + mvcc | 2922 / 60 | 2931 | −9 |
| offset + redo + mvcc | 2921 / 60 | 2930 | −9 |
| gcmoving | 2750 / 25 | 2759 | −9 |
| gcmoving + redo + mvcc | 2958 / 63 | 2967 | −9 |
| parallel + undo + mvcc | 2646 / 61 | 2655 | −9 |
| parallel + mvcc | 2623 / 26 | (new row) | |
| nowait-abort + mvcc | 2593 / 24 | 2602 | −9 |
| strict-2pl | 2434 / 23 | 2443 | −9 |
| wound-wait + mvcc | 2604 / 24 | 2609 | −9 + 4 |
| wait-die | 2451 / 23 | 2455 | −9 + 5 |
| optimistic-validation + offset + undo | 2697 / 62 | 2705 | −9 + 1 |
| timestamp-ordering + mvcc + offset + redo | 2896 / 60 | 2903 | −9 + 2 |

The 11-23 matrix had the other 17 rows; `parallel + mvcc` is added.

### Check rows, test lists, CC integration grid

- **18 check rows** (`cargo check --lib --tests`: 12 scheme/visibility/addressing
  rows, 6 CC rows): all rc=0 with 0 errors. Warnings per row 53..68 (11-23:
  69..87), 16 or 19 fewer in every row (for example none 53 against 69,
  timestamp ordering 68 against 87). Three distinct warnings are new; see
  "Findings: new warnings".
- **66 test lists** (60 lib builds and the 6 root integration rows): all
  rc=0. Each lib list is the 11-23 list with the changes above, nothing else.
  The 6 root lists are identical to 11-23 (107/107/119/119/122/122).
- **CC policy grid, 14 integration builds** (7 CCs × {single-version, MVCC},
  the four `crates/wasmtime` `transaction_*` targets): all rc=0, 0 failed.
  39 passed (nowait-abort 40) single-version and 42 (nowait-abort 43) MVCC, 1
  ignored each: 11-23 + 1, the new persistence test.

### Module selection and the 14 CC profiles

`scripts/transaction-component-modules-check.py --jobs 32` (`git rev-parse
HEAD` answered by a stand-in, since the tree is an archive): `default-full`,
`mvcc-full`, then for each of the 7 CCs × {single, MVCC} the build, the
depinfo module checks (exactly the selected CC, visibility and GC-admission
files compiled in) and the `runtime::transaction::` tests, then the two
rejected selections.

**Passes**: `matched=True`, 14/14 profiles, **48 PASS and 0 FAIL** (11-23:
48 / 0), `inputs_unchanged` and `lock_unchanged` true. `default-full` 2470 /
23 and `mvcc-full` 2619 / 24 equal the `none` and `mvcc` lib suites. The
`runtime::transaction::` tests per profile (passed / ignored; 0 failed),
against 11-23:

| CC | single-version | 11-23 | MVCC | 11-23 | difference |
| --- | --- | --- | --- | --- | --- |
| lockbased | 1432 / 17 | 1435 | 1578 / 18 | 1581 | −3 |
| no-wait | 1406 / 17 | 1409 | 1552 / 18 | 1555 | −3 |
| optimistic | 1405 / 17 | 1407 | 1557 / 18 | 1559 | −3 + 1 |
| strict-2pl | 1396 / 17 | 1399 | 1547 / 18 | 1550 | −3 |
| timestamp | 1404 / 17 | 1405 | 1550 / 18 | 1551 | −3 + 2 |
| wait-die | 1413 / 17 | 1411 | 1561 / 18 | 1559 | −3 + 5 |
| wound-wait | 1415 / 17 | 1414 | 1563 / 18 | 1562 | −3 + 4 |

The −3 is the lib-row −9 restricted to `runtime::transaction::`: the three
`persist_region_set` ThreadOwned tests and the NUMA config test (−4), plus
the flush test (+1). The six `runtime::vm::memory::tmemory` NUMA/region tests
are outside the filter. The ignored counts equal 11-23. Rejected
selections: no CC (`transaction requires one transaction concurrency-control
feature`) and two CCs (`select exactly one transaction concurrency-control
feature: ...`).

### Compile policy (supported and rejected)

- `scripts/transaction-compile-policy-check.py --run`: default, default-mvcc,
  offset and offset-mvcc all rc=0.
- Rejected, Undo + Redo: `cargo check --features
  transaction-logging-undo,transaction-logging-redo` fails in the build
  script (rc=101) with `select at most one primary logging scheme`, as
  intended.
- Rejected no-CC and two-CC selections: from the module check, above.

### Crate integration tests (`crates/wasmtime/tests`)

The four `crates/wasmtime` integration targets (`transaction_persistence`,
`_conflict_generator`, `_exception_payload_cost`, `_offset_refs`;
`_offset_refs` only with `transaction-address-offset`), 12 rows: the 11 of
11-23 plus offset + undo + mvcc, which 11-23 ran only for the triage. All
rc=0, 0 failed, 1 ignored each.

| row | passed | 11-23 |
| --- | --- | --- |
| zero, undo, redo | 39 each | 38 |
| mvcc, undo-mvcc, redo-mvcc | 42 each | 41 |
| offset, offset-undo, gcmoving-undo | 41 each | 40 |
| offset-mvcc | 44 | 43 |
| **offset-redo-mvcc** | **44** | 42 + **1 failed** |
| **offset-undo-mvcc** | **44** | 42 + **1 failed** (triage run) |

Every row is 11-23 + 1 (the new persistence test). The two offset + Undo/Redo
+ MVCC rows also pass
`native_wasm_cyclic_direct_graph_survives_updates_and_cold_recovery`, which
was 11-23 Failure 1.

### cc-bench runner tests

`python3 -m unittest discover -s scripts/tests -p
'test_transaction_cc_bench*.py'`: 30 tests, OK.

## B. Correctness, Selene

Selene (Optane PMEM + CXL), work dir
`/mnt/nvme-scratch/shisoft/final-matrix-20261125`. Tree: `git archive
63e339de08` without `docs/shisoft`; the md5 of every file equals the Genoa
tree without `docs/shisoft` (`TREE.txt`). Toolchain from
`rust-toolchain.toml` (`RUSTUP_TOOLCHAIN` unset), Gradle required
(`PATH=$HOME/.cache/twasm-bin:$PATH TRANSACTION_KOTLIN_REQUIRE_GRADLE=1`).
Driver `fm25-selene.sh`; each policy's six root rows ran in two groups of
three with a fresh target each (disk). 0 skips in every row.

| row | 11-23 | actual (passed / ignored) |
| --- | --- | --- |
| PMEM Zero / Undo / Redo (real fsdax) | 7 / 7 / 7 | 7 / 7 / 7 |
| CXL | 20 (1 ignored) | 20 / 1 |
| root rows, lock-based: zero, undo, mvcc, offset-mvcc, offset-redo-mvcc, gcmoving-undo | 101/101/101/115/115/112 | 101/101/101/115/115/112 (6/6/6/7/7/7 ignored) |
| the same 6 rows, optimistic validation | same | same |
| the same 6 rows, timestamp ordering | same | 101 / **100 + 1 failed** / 101 / 115 / 115 / 112 |
| timestamp ordering undo, rerun on `416ee2d77b` (the fix) | 101 | **101 / 6, 0 failed** |
| extra lock-based root rows: offset, redo, undo-mvcc, redo-mvcc | 112/101/101/101 | 112/101/101/101 |
| `wasmtime-transaction-tools` | 151 | 151 / 0 |
| `tools/transactional-kotlin` | 126 (3 ignored) | 126 / 3 |

The root rows equal 11-23; no root integration test was added or removed (the
root test lists are unchanged). The one failure is the lane test under
timestamp ordering + Undo, below. The rerun of that row on `416ee2d77b`
(`fm25-fix416.sh`: the same script, row and feature set, on a `git archive`
of `416ee2d77b` without `docs/shisoft`, own target, deleted after) passed
101 with 6 ignored and 0 skips across its 18 binaries. Gradle: 0 daemons
after the correctness run, before the record runs and after the rerun.

## C. Static

- **Gate count**: `grep -rcE 'feature *= *"transaction-' crates --include='*.rs'`
  = **1237** (11-23: 1279).
- **rustfmt** (report only): `cargo fmt --all --check` gives **669 hunks in
  154 files** (11-23: 679 in 155). Of these, 635 hunks in 139 files are
  transaction or `tmemory` paths (11-23: 644 in 139). The largest are
  `in_place_mvcc_tests.rs` 44, `home_versions.rs` 40, `block_region.rs` 23 and
  `state.rs` 22.
- **Interface reference** (`scripts/interface-reference/build.sh`, output not
  in the repository): `ok traits=42 methods=356 members=445
  documented=100%`, `missing=[]`, `undocumented=0` (11-23: 72 traits, 374
  methods). Implementation page: `ok impls=62 fields=137 members=923
  aliases=34 documented=100%`, 0 types without a **Selected by:** paragraph.
- clippy was not run in this round.

### Findings: new warnings

Three distinct warnings of the 18 check rows did not exist at 11-23
(`chk-new-warnings.txt`; the count is the number of rows that show it):

| warning | rows |
| --- | --- |
| `crates/wasmtime/src/runtime/transaction/mod.rs`: unused imports `GcObjectRecordRef` and `read_gc_object_ref_in_view` | all 18 |
| `crates/wasmtime/src/runtime/gc/enabled/rooting.rs`: method `prepare_transaction_root_fixups` is never used | the other 10 |
| `crates/wasmtime/src/runtime/store/transaction_stack_roots.rs`: method `publish_direct_reference_transform_admitted` is never used | 8: offset, offset-mvcc, offset-undo, offset-redo, offset-undo-mvcc, offset-redo-mvcc, cc-optimistic-validation, cc-timestamp-ordering |

All three are leftovers of the reductions (an import and two methods whose
last caller was removed). They are findings for the cleanup work, not
failures; nothing was changed here.

## D. Records (Selene)

### 1. CC benchmark (record)

`scripts/transaction-cc-bench.py` on tip, quick profile (100 ms warmup,
500 ms measurement, one repetition), 14 builds × {vmemory, file-backed} ×
{read-only, disjoint-writes, hot-key, write-skew} × {1, 2, 4, 8, 16} workers,
after the commit-scaling record. **14 policies, 560 cells, 0 failures**
(`ccbench/summary.txt`, `run.log`). These are single 500 ms measurements, for
the record only. The wait-die, wound-wait, mvcc-wait-die and mvcc-wound-wait
rows are now the rows of record (queued textbook schemes, restarts keep their
timestamps; `98fca623c6`, merged in `0a68873009`); the 11-23 rows of those
four policies are superseded. A few rows (committed ops/s):

| policy | vmemory disjoint w=1 / w=16 | vmemory hot-key w=1 / w=16 | file-backed hot-key w=1 / w=8 / w=16 |
| --- | --- | --- | --- |
| lockbased | 181607 / 53271 | 257803 / 481 | 2051 / 950 / 301 |
| optimistic | 291155 / 50729 | 293090 / 2243 | 2093 / 1161 / 752 |
| timestamp | 288197 / 48555 | 222450 / 2317 | 2089 / 1109 / 715 |
| wait-die | 162587 / 52985 | 233361 / 476 | 2067 / 693 / **346** |
| wound-wait | 170473 / 53099 | 187556 / 620 | 2078 / 544 / 274 |
| mvcc-optimistic | 248048 / 50318 | 138438 / 6655 | 1856 / 1500 / 1107 |
| mvcc-wait-die | 210451 / 53571 | 115892 / 766 | 2092 / 474 / 233 |
| mvcc-wound-wait | 138854 / 54226 | 115927 / 285 | 1869 / 440 / 134 |

Wait-die file-backed hot-key at 16 workers commits about 346 ops/s. At 11-23
that cell hit the cell watchdog with no worker making progress (11-23
Failure 2), and at 8 workers it committed 60 ops/s (now 693).

### 2. Multi-worker commit scaling (record)

`fm25-scale.sh`: `optane_pmem_multi_worker_commit_profile`, 4000 commits per
worker, disjoint granules, release test build with
`transaction-storage-optane` built on Genoa (`fm25-stbuild.sh`, md5 `st-tip`
`f67f7d73…`), `numactl` node 0, Optane fsdax, 5 reps, idle check before each
rep. Median (min..max) of the mean commit time, and total commits per
second:

| workers | tip | total | 11-23 D.2 tip (information) |
| --- | --- | --- | --- |
| 1 | 28.0 µs (27.9..28.1) | 36k/s | 28.1 µs |
| 2 | 31.3 µs (30.9..31.8) | 64k/s | 31.4 µs |
| 4 | 36.1 µs (35.7..36.7) | 111k/s | 36.2 µs |
| 8 | 45.0 µs (41.8..47.5) | 178k/s | 46.7 µs (44.0..52.9) |

A record, not a comparison: the numbers sit where the 11-23 tip column was,
and 8 workers still varies most between reps.

## Failure: the lane test under timestamp ordering + Undo

`rust_lane_workers_allocate_from_separate_chunks`
(`tests/transaction_rust_toolset.rs`) failed in the Selene root row
timestamp ordering + Undo (`rows-timestamp-ordering-a`, 100 passed, 1
failed):

```
lane 3: unexpected conflict while bumping its own chunk: error while executing at wasm backtrace:
    0:    0x475 - <unknown>!<wasm function 7>: transaction write conflict: timestamp ordering write version changed
```

For single-version optimistic validation and timestamp ordering, the test
accepts only "read version changed" on a push into a worker's own chunk
(`:749-756`, added in `1961fe2354`).

**Classification: a pre-existing race in a stale test expectation, fixed in
`416ee2d77b`.** It is not a regression: it fails on `76770f8815` too, and
the runtime behaviour it trips on is legitimate TO behaviour.

### Repro rate

All runs use the root row's exact feature list (timestamp ordering + Undo,
single-version; `fm25-rlw*.sh`) and run the one test with `--exact` in a
fresh process each time.

| tree | machine | failed / runs |
| --- | --- | --- |
| tip `63e339de08` | Selene, root row | 1 / 1 |
| tip | Selene, `rlw/wasmtime-undo` | 1 / 20 (run 18) |
| tip | Selene, `rlw60/tip`, interleaved with base | 0 / 60 |
| **base `76770f8815`** | Selene, `rlw60/base`, interleaved with tip | **2 / 60** (runs 38, 42) |
| tip, Undo / Zero | Genoa, `rlw/tip-undo`, `rlw/tip-zero` | 0 / 30, 0 / 30 |
| 11-23 (`d614aabf48`) | Selene, root row | 0 / 1 |
| tip + the patch | Selene, `rlw60/patched` | 0 / 60 |
| **fix `416ee2d77b`** | Selene, whole TO + Undo root row (`fix416/`) | **0 / 1** (101 passed) |
| **fix `416ee2d77b`** | Selene, `rlw60/fix416` | **0 / 20** |

All four failing runs have the same message at the same site (`0x475` in
function 7). Base fails too, so it is pre-existing and no bisect was run.
The TO write path (`acquire_write_typed`, `validate_write_typed` in
`concurrency/timestamp_ordering.rs`) is the same in both trees. The only
TO logic change since `76770f8815` is the order inside `record_read_typed`:
a refused read now leaves no trace. The lanes guest and the SDK allocator
are unchanged since then.

### Mechanism

The failing site is in the guest, not in the runtime commit. Function 7 is
the `push` export. Its disassembly (Genoa `evidence/rlw-site/push-func7.wat`,
the guest built with `TWASM_ALLOC_CHUNK_BYTES=1024`) is, in order:

| offset | access | granule |
| --- | --- | --- |
| `0x41c` / `0x431` | load, then store of `lane.head` (`take`) | the lane's own granule |
| `0x43c` | `tcall 32`, the allocator: header load and store, or a claim | the chunk header |
| `0x453` | store `node.next` | the node's granule |
| `0x466` | store `node.value` | the same granule |
| `0x475` | reload of `lane.head` | the lane's granule |
| `0x4f5` | `return`: the commit | |

A tmemory store is staged at the next tmemory access
(`flush_pending_tmemory_store`, called first by `transaction_tmemory_load_impl`
and `_store_impl` in `vm/libcalls.rs`). So the load at `0x475` stages the
store of `node.value`. The flush stages it through
`stage_tmemory_write_owned_from_snapshot` → `acquire_granule_write`, with
the granule's current shared version. The transaction already holds a
write record for that granule from `node.next`, so TO's
`acquire_write_typed` compares the two versions and refuses with
`WriteVersionMismatch`. The node's granule changed version between the
owner's two stores to it.

Besides the owner, only a doomed claimer writes that granule. A claim writes
the new chunk's header and its first node, at the first payload granule.
Under OV and TO a claimer can read the cursor just before another worker's
claim commits and then write the header and first node of that worker's new
chunk. It then fails on the cursor, and its abort bumps the version of every
granule it wrote (`bump_active_versioned_write_granules`). The owner's next
push puts its node in the same first payload granule (16-byte nodes, 64-byte
granules). If the bump lands between that push's two node stores, the
second one is refused as "write version changed". If it lands earlier, the
push fails later as "read version changed" (the allowed case). This is the
reading of the earlier triage, with two refinements: the granule is the
node's, written twice rather than blind-written once; and the refusal comes
at the staging of the second store, not at commit.

The run-18 log cannot show which transaction wrote the granule: it has no
granule-level trace. It does show that doomed claims happened in that run:
every lane had claim conflicts ("read version changed" at the commit `0x4f5`
or in the claim path under `0x43c`). Its failing access is `0x475`. So a
**test-only diagnostic variant** (`rlw60/diag`: the patch below plus one
`eprintln!` per conflicted push, with the push's index in its chunk) ran 60
times on Selene:

- 60/60 pass;
- 103 conflicts on pushes that did not claim, **all 103 on the first push
  after the worker's own claim** (`push_in_chunk=1`), whose node shares the
  first payload granule with the claim's node;
- of these, 98 were "read version changed" (commit `0x4f5` 56, `0x43c` 17,
  `0x466` 15, `0x453` 9, `0x475` 1) and **5 "write version changed" at
  `0x475`**, the failing case;
- 279 conflicted claims, 268 of them "read version changed" at commit.

No conflict hit a later push in a chunk, so nothing else interferes. The
second and third pushes put their nodes in that granule too and never
conflicted: a doomed claim aborts within one push of the claim that beat
it. The write-version case is the same interference, landing in the short
window between two stores. That window is why it is rare (the test fails
only when such a conflict is a lane's last conflict on a non-claiming
push).

### Fix (`416ee2d77b`)

The patch `~/.cache/wasmtime-final-matrix-20261125/lane-test-write-version.patch`
(local machine) is test-only. For the same single-version OV/TO case, it also
accepts `write version changed`, with a comment on the second-store window.
The lock-based assertion (zero conflicts), the MVCC one, the global bound
(fewer than 1 in 20 pushes), distinct final chunks and the length/sum checks
are unchanged. Selene, applied to the tip tree, root-row features: **60/60
pass** (`rlw60/patched`). The author approved it, and it is committed on the
main line as `416ee2d77b`, with the same diff. On `416ee2d77b` the whole
timestamp ordering + Undo root row passes once (101 passed, 6 ignored), and
the test passes 20 more times on its own (`rlw60/fix416`).

## Harness notes (not product failures)

- The CC benchmark records `git rev-parse HEAD` and `git status` as
  provenance, and the Selene tree is an archive. As at 11-23, a git stand-in
  answered the commit and ` D docs/shisoft`, the one real difference
  (`ccbench/env.txt`).
- The first export of `76770f8815` to Selene carried `docs/shisoft` (768 MB
  over a slow link). It was stopped and redone without it.
- The repro scripts' result lines have an empty message column (the grep
  missed the two-line error). The message of every failing run is taken from
  its kept log.
- `fm25-genoa.sh`'s header comment names `67b9ffab83`; the tree it ran is
  `63e339de08` (`evidence/tip.COMMIT`, `trees/tip/.fm-commit`).
- Genoa trees `76770f8815` and `22e2b55d34` were exported for a possible
  bisect and not used; the repro ran on Selene.
- The diagnostic lane-test variant is test-only and is not part of the
  patch. No runtime code was changed or built differently for the triage.
- The module check's `runtime::transaction::` test phases took 1590–4184 s
  per profile against 750–1330 s at 11-23 (the last profile, wound-wait, took
  768 / 1246 s, as at 11-23). Nothing failed. Most of the CPU was idle (test
  processes at 30–75%, load 7–11 on 192 cores); the cause was not
  investigated. The whole Genoa part ended at 20:55 (GENOA-DONE).

## Evidence

- Genoa `~/.cache/wasmtime-final-matrix-20261125/evidence`: `tip.COMMIT`,
  `scripts/` (`fm25-*`), `genoa.summary`, `extra.summary`,
  `suites-final/results`, `chk-final/` (`summary`, per-row `.warn`),
  `chk-new-warnings.txt`, `lists-final/`, `lists-diff/` (added/removed per
  list against `lists-old-20261123/`), `int-final/`, `crate/`, `modules/` +
  `modules.out`, `policy/`, `reject-undo-redo.log`, `ccbench/` (runner tests),
  `static/` (gates, fmt per file against 11-23), `scale/` (st-tip build),
  `rlw/` (the 30 + 30 Genoa repro runs), `rlw-site/` (the lanes guest,
  `lanes.wat` with offsets, `push-func7.wat`), disk.log. The interface
  reference output is in the local `~/.cache/wasmtime-final-matrix-20261125/iref`
  (`iref.out`).
- Selene `/mnt/nvme-scratch/shisoft/final-matrix-20261125/evidence`: COMMIT,
  TREE.txt, `scripts/` (`fm25-*`, among them `fm25-rlw60.sh`,
  `fm25-rlw60b.sh`, `fm25-rlw60-chain.sh`), `out/summary` (PMEM, CXL, root
  rows per policy, extra rows, tools), `out/rows-timestamp-ordering-a/`
  (the failing row), `rlw/wasmtime-undo/` (20 runs, `run-18.log`),
  `rlw60/` (`tip`, `base` with `run-38.log` and `run-42.log`, `patched`,
  `diag` with every run log, `diag-lines.txt`, `patches/`, `fix416`),
  `fix416/` (the TO + Undo root row on `416ee2d77b`: `summary`, `row/`,
  `row.out`), `scale-final/`,
  `st-md5.txt`, `ccbench/` (`summary.txt`: all 560 cells, `run.log`,
  `env.txt`, `results/`), `chain.summary`, disk.log.
- The patch: local `~/.cache/wasmtime-final-matrix-20261125/lane-test-write-version.patch`
  (also in Selene `rlw60/patches/`).

Peak disk: Genoa 32G (5-minute samples), Selene 52G sampled. The samplers
were stopped before the rerun on `416ee2d77b`, whose row target was 18G.
