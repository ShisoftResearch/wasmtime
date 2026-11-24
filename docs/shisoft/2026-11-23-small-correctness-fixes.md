# Small pre-freeze correctness fixes (2026-11-23)

Five small, separate fixes found by the implementation-doc pass and the
final matrix. Branch `fix/small-correctness-2026-11-23`, base `76770f8815`
(the main-line tip of `research/interface-consolidation-2026-11-19`). One
commit per item, then this note. Not merged: each item can be taken or left
on its own.

| item | commit | kind | regression test |
| --- | --- | --- | --- |
| 1. log flush keeps unflushed work pending | `bba0ccbc59` | code (Zero commit path) | `durable_region_flush_failure_keeps_unflushed_work_pending` (fails before) |
| 2. TO refused read leaves no trace | `18ec0df8e2` | code (timestamp ordering only) | `timestamp_ordering_refused_read_leaves_no_trace` (fails before) |
| 3. a write's read-version check: trait rule | `e6fd8a763f` | doc only | two tests pin the documented behaviour (pass before and after) |
| 4. `transaction_offset_refs` MVCC expectation | `31cc34e41d` | test only | the test itself (failed before, under offset + Undo/Redo + MVCC) |
| 5. doc/manual mismatches | `03728ce658` | doc only, plus one test that pins a corrected claim | `checked_file_backed_storage_persists_transactional_linear_memory` (passes before and after) |

## 1. `DurableRegionLog::flush_data` / `flush_log` drop pending work on failure

**Cause.** Both took the whole pending set (`mem::take` of
`pending_data_chunks` / `pending_log_blocks`) and flushed each member with
`?`. A failure part way dropped the failing chunk or block and every later
one from the set, so a retried flush skipped them and reported success
without writing them back. This is the DAX dirty-line bug
(`2026-11-23-dax-flush-dirty-lines.md`) one layer up: the DAX fix keeps the
region's dirty lines, but the log no longer asked the region to flush them.

**Fix.** The hot loop stays the plain consuming loop over the taken set (its
`IntoIter`, ascending order), as before the fix. On error it calls
`requeue_unflushed(pending, failed, &mut rest, error)`, a free function
marked `#[cold]` and `#[inline(never)]`. It puts `failed` and the members the
loop has not reached back into the set and returns the original error.
Members flushed before the failure stay out. The pending-set field docs say
so.

**Shape, chosen by measurement.** The first version (the DAX round's index
analogue: iterate the taken set by reference and pass it to the helper)
passed the 3% bar but cost `offset cold_transactions` +0.9% [+0.5, +1.5]
pooled over three runs, and the decision review asked for no measurable cost
there (pooled CI including 0). Four other shapes were screened, each in a
full A/B next to that version (Selene `ab-var`, `ab-var2`, `ab-var3`):

| shape | offset cold_transactions vs base | worst Zero case vs base |
| --- | --- | --- |
| by reference + helper (first version) | +0.9 [+0.5, +1.5] (3 runs); +1.1 [+0.7, +1.7] (2 more) | offset scalar_precast +3.4 (those 2 runs) |
| v2: `IntoIter`, helper takes the iterator by value (1 run) | +0.9 [+0.1, +2.4] | offset array_scalar +4.0 |
| v3: no take, iterate by reference, `clear()`, helper `retain`s (1 run) | +1.4 [+0.7, +2.6] | table cold_transactions +2.6 |
| **v5: `IntoIter`, helper borrows the iterator (kept)** | **+0.1 [-0.4, +0.5]** (2 runs) | table cold_transactions +2.5 |
| v6: `pop_first` loop, helper re-inserts the failed member | +0.8 [+0.3, +1.2] (2 runs) | offset scalar_precast +2.5 |

The final commit is v5 with rustfmt and docs; its harness binaries have 0
differing functions against the screened v5 (Genoa `hcmp/c5-vs-v5`).

**Test.** `durable_region_flush_failure_keeps_unflushed_work_pending`
(`transaction/persist.rs` tests). Three streams on a pretend-mode DAX region
give three data chunks and three log blocks. The first chunk and block are
written back directly, so the existing `cfg(test)` seam
`pmem_flush_fault_for_test::fail_nth(1)` hits the second one's write-back.
It checks that exactly the second and third stay pending and that a retry
flushes them and empties both sets. Negative control: with the old loops the
pending set is `[]` where `[6, 8]` is expected. All five shapes pass it.

## 2. `TimestampOrdering::acquire_granule_read` leaves a trace on `Err`

**Cause.** `record_read_typed` raised the granule's read timestamp, then
compared the transaction's recorded read version. A `ReadVersionMismatch`
`Err` left the raised timestamp behind, against the trait rule "On
`WouldWait` or `Err` nothing may be recorded".

**Fix.** The version check moves before the timestamp raise: refuse on a
newer committed write, then insert or compare the read version, then raise
the read timestamp, which cannot fail. A granted read records exactly what
it did before.

**Effect.** None through the API: the transaction's first read of the
granule has already raised the read timestamp to at least its own, and read
timestamps never decrease, so the leftover raise was a no-op. It was a
contract violation in the order of operations, not an observable bug.

**Test.** `timestamp_ordering_refused_read_leaves_no_trace` (`tests/cc`,
compiled in timestamp-ordering builds only) builds the state directly, a
read version without its timestamp, and checks that a refused read records
nothing. Negative control: with the old order `read_timestamps` gains the
reader's timestamp (the `read_timestamps.is_empty()` assertion fails).

## 3. `acquire_granule_write` and the recorded read version

**Finding.** The `ConcurrencyControl::acquire_granule_write` doc said every
policy "must fail if the transaction recorded a different read version for
the granule". The five owner and lock policies (`LockBased`, `NoWaitAbort`,
`StrictTwoPhaseLocking`, `WaitDie`, `WoundWait`) check it there.
`OptimisticValidation` and `TimestampOrdering` do not; `validate_read`
refuses the changed read at commit, so the transaction aborts there.

**Decision: the doc changes, not the code.** Enforcing the check early in
the two ownerless policies would change when, and with which error, they
refuse (a write conflict at the access instead of a read conflict at
commit). The outcome is an abort either way. `OptimisticValidation`'s design
trade-off is that conflicts are found at commit. The trait now states a rule
without naming implementors: a policy must refuse a changed read version of
a written granule, either in `acquire_granule_write` or in `validate_read` at
commit. The per-policy split is in the M01 1.2 method table, which leads with
the rule, and in the two ownerless policies' member docs.

**Tests.** `optimistic_validation_defers_changed_read_version_of_write_to_commit`
and `timestamp_ordering_defers_changed_read_version_of_write_to_commit`
(`tests/cc`, OV and TO builds only) pin the documented behaviour: a write
after a version change is admitted and `validate_read` refuses the read.
They pass before and after, since only the doc changed.

## 4. `transaction_offset_refs`: in-place homes keep their word under MVCC

**Finding.** `native_wasm_cyclic_direct_graph_survives_updates_and_cold_recovery`
failed deterministically under offset + Undo + MVCC and offset + Redo + MVCC
at `assert_ne!(updated_raw, first_raw)` (both 2097182). The test expectation
was wrong, not the runtime.

**Design.** The MVCC root read names the newest committed record of the
object's chain. Under Zero that is a freshly appended record, with a new
word. Under Undo and Redo on offsets an object keeps one record, its home;
every committed write overwrites that record's frame in place, and the chain
stays a singleton (rule D1, `2026-11-20-inplace-offset-design.md` sections 1
and 2.2; M04 "One home per object (D1)"; M02 2.9). So the newest committed
record is the home and the word does not change. The same test's logging
arm already expected the home to be overwritten in place.

**Fix.** The MVCC arm branches on
`TransactionBuildComponents::compiled().logging`, like that logging arm:
Zero asserts a new word, Undo/Redo the same word. Both still require the new
value (42) in the record the word names. It passes under offset + MVCC with
Zero, Undo and Redo.

## 5. Doc and manual mismatches

The docs now say what the code does; no code changed.

- **`PmemPolicy::preflight_path`, M04 4.1.** They said "nearest existing
  parent/ancestor". `OptanePmem` and `CxlPmem` open the path or its
  immediate parent (`.` for a bare name) and fail if that parent is missing.
  M04 now also says that only `CxlPmem::recovery_identity`
  (`validate_cxl_path`) walks up to the nearest existing ancestor.
- **`MovingControlRecords::fixed_payload_limit`.** Documented as "the exact
  size". For `Move` it is a limit, 332: the larger of the two exact forms
  (288 ordinary, 332 selected-member); `decode` checks the exact framing.
  The trait doc and the `ranged.rs` comment say "limit".
- **FileBacked linear memory (M04 4.4 vs the public docs).** M04 said
  FileBacked linear memory persists (raw file); the public
  `TransactionStorageConfig::FileBacked` doc said it "does not establish
  persistence for transactional linear memory", and
  `Store::create_transaction_storage` said the recovery contract covers only
  object roots. The code persists it: `memory_path` is the raw linear-memory
  file (`with_file_backed_tmemory_path`, `_existing_path` on open), and
  `open_transaction_storage` reconciles it with the log
  (`TMemory::reconcile_capture_rollbacks`: undo rollbacks and the committed
  size). A probe on Genoa (not committed) confirmed it: a value written in
  one Engine/Store was read back after `open_transaction_storage` in a fresh
  one. Both public docs and M04 4.4 now say so. The new test
  `checked_file_backed_storage_persists_transactional_linear_memory`
  (`crates/wasmtime/tests/transaction_persistence.rs`) pins it with the
  grown size and two values.
- **Stale paths.** M06 6.3 (and M02 2.2, 2.3) cited
  `vm/libcalls/commit_sequence.rs` and `vm/libcalls/mvcc_commit_sequence.rs`;
  they are `vm/libcalls/single_version_commit/commit_sequence.rs` and
  `vm/libcalls/mvcc_commit/mvcc_commit_sequence.rs`. M06 6.2 named the key
  `Addressing::HomeKey`; it is `HomeAddressing::Key` (`SelectedHomeKey`).

## Machine code

Release CGU 16, one build path, six configs (harness offset/table/mvcc, CLI
table/offset/mvcc), per-function normalized disassembly of each commit
against its parent, and the `.cwasm` of 9 modules x 3 CLI configs (Genoa
`cmp/`). Toolchain 1.100.

| commit | differing functions (harness offset / table / mvcc; CLI table / offset / mvcc) | `.cwasm` |
| --- | --- | --- |
| 1 `bba0ccbc59` vs base | 121 / 58 / 169; 14 / 90 / 213 | 27/27 identical |
| 2 `18ec0df8e2` | 0 (binaries md5-identical) | identical |
| 3 `e6fd8a763f` | 0 (md5-identical) | identical |
| 4 `31cc34e41d` | 0 (md5-identical) | identical |
| 5 `03728ce658` | 0 (`.text` bytes differ only in immediates: `store.rs` line numbers moved) | identical |
| whole branch vs base | the item-1 lists exactly | 27/27 identical |

Item 1's intended changes are the four `DurableRegionLog<{DaxPmemBlockRegion,
FileBackedMemoryBlockRegion}>::with_commit_handle` instances that inline
`flush_data` and `flush_log`, and the new `requeue_unflushed`; the CLI builds
do not contain `DurableRegionLog`'s flush at all. The rest is codegen-unit
repartitioning (backtraces, trap catchers, module registry, control
install), as in the DAX round. Item 2 changes no function in these six
builds: timestamp ordering is not compiled into them.

## Zero A/B (Selene)

Protocol of the final matrix: CPU 14, Optane fsdax data dir, tree order
rotated, idle check before every batch, cold 3 x 20 + warm 3 x 6 pooled,
A/A control, `gradle --stop` with 0 daemons first. Another agent's runs on
Selene delayed several batches (the idle check waited). The final tip
`03728ce658` (`tipf`) against base `76770f8815` and against `04c781b49d`
(`fix`, for the cumulative view), pooled over three runs (the two v5
screening runs and a dedicated final run; `ab-pool-final/`):

| case | tip vs base | tip vs fix (cumulative) |
| --- | --- | --- |
| mvcc alias | -2.4 [-3.0, -1.4] | -3.2 [-3.6, -2.2] |
| mvcc array_scalar | -3.9 [-6.0, -1.5] | -5.0 [-5.9, -4.2] |
| mvcc cold_transactions | -2.6 [-3.1, -2.0] | +3.6 [+3.1, +4.0] |
| mvcc round_robin | -2.1 [-2.9, -0.3] | -4.5 [-5.2, -3.7] |
| mvcc scalar_cast | -2.3 [-5.4, +0.0] | -4.6 [-5.8, -3.7] |
| mvcc scalar_precast | -1.3 [-2.1, -0.5] | -3.8 [-4.8, -3.0] |
| offset alias | -1.5 [-1.9, -0.6] | -0.2 [-0.6, +0.8] |
| offset array_scalar | +0.4 [-0.1, +2.1] | -0.6 [-1.1, +1.2] |
| **offset cold_transactions** | **+0.1 [-0.2, +0.5]** | -1.0 [-1.4, -0.7] |
| offset round_robin | +0.4 [-0.7, +1.8] | +0.7 [-0.5, +2.1] |
| offset scalar_cast | -1.0 [-3.2, +0.9] | -0.7 [-1.8, +0.2] |
| offset scalar_precast | -2.3 [-3.0, -1.7] | -9.0 [-9.6, -8.4] |
| table cold_transactions | +2.6 [+2.1, +3.1] | +4.4 [+3.9, +5.2] |
| table scalar_cast | -0.6 [-1.6, +0.2] | -0.4 [-1.2, +0.4] |

- All 14 Zero cases are within 3% of base; `offset cold_transactions`'
  pooled CI includes 0. The dedicated final run alone: +0.5 [-0.0, +0.9],
  worst case table cold_transactions +2.2 [+1.7, +2.7], A/A within ±1.1%.
- **Cost moved to `table cold_transactions`**: +2.6% vs base here, against
  +1.1..+1.4% for the first version. Under 3%, but the CI upper bound is
  3.1%.
- Cumulative vs `fix`: `table cold_transactions` +4.4% and `mvcc
  cold_transactions` +3.6% exceed 3%. Most of it predates this branch: in
  the same runs base itself is +1.8% (table) and +6.3% (mvcc) slower than
  `fix` on those cases. `offset cold_transactions` is -1.0% vs `fix` here
  (the final matrix measured +4.0% for its tip vs `fix` in another build
  path).

## Correctness

Expected counts are the final matrix's plus the new tests: every lib build
gains the item-1 test; timestamp-ordering builds also gain the two TO tests,
optimistic-validation builds the OV test; every build of the four
`crates/wasmtime` integration targets gains the linear-memory test. All rows
below are rc=0 with 0 failed; ignored counts are unchanged.

**Genoa** (toolchain 1.100, at most 64 cargo jobs).

- 17 lib suites, final tip `03728ce658` (`suites-final/`), identical to the
  same rows on the first full-matrix tree (`suites-tip/`, `cac36e06db`: item 1 in the first shape, before the wording amendment of item 3): none 2480 / 23, mvcc 2629 / 24,
  offset 2724 / 23, offset + mvcc 2900 / 24, undo 2476 / 61, redo 2478 / 61,
  offset + undo + mvcc 2932 / 60, offset + redo + mvcc 2931 / 60, gcmoving
  2760 / 25, gcmoving + redo + mvcc 2968 / 63, parallel + undo + mvcc 2656 /
  61, nowait-abort + mvcc 2603 / 24, strict-2pl 2444 / 23, wound-wait + mvcc
  2610 / 24, wait-die 2456 / 23, OV + offset + undo 2707 / 62 (+2), TO + mvcc
  + offset + redo 2906 / 60 (+3). Every other row is +1.
- `crates/wasmtime` integration targets, 12 feature rows (final tip,
  `crate-final/`): zero, undo, redo 39; mvcc, undo-mvcc, redo-mvcc 42; offset,
  offset-undo, gcmoving-undo 41; offset-mvcc, **offset-redo-mvcc,
  offset-undo-mvcc 44**, each 1 ignored. The two in-place MVCC rows now pass.
The next three ran on `cac36e06db` only; since then only item 1's loop shape and comments changed.

- CC policy grid, 14 builds x those 4 targets (`int-tip/`): 39 (nowait-abort
  40) single-version and 42 (nowait-abort 43) MVCC, 1 ignored each.
- 18 check rows (`chk-tip/`): rc=0, 0 errors, warnings byte-identical to the
  final matrix.
- 66 test lists (`lists-tip/`, `lists-vs-final.txt`): all rc=0. Each lib list
  is the final matrix's plus exactly the new tests of that build, nothing
  removed; the 6 root lists are identical (107/107/119/119/122/122).
- Module check (`scripts/transaction-component-modules-check.py --jobs 32`):
  41 entries PASS and 0 FAIL when this note was written; the last seven
  (wound-wait single and MVCC: build, `runtime::transaction::` tests, module
  selection; reject-no-cc, reject-two-cc) were still running under heavy
  disk contention from other jobs on Genoa (wait-die MVCC's tests took 3.1 h,
  against 22 min in the final matrix). The result is appended to the Genoa
  evidence README when it finishes. `default-full` 2480 / 23 and `mvcc-full`
  2629 / 24. `runtime::transaction::` tests per profile (single / MVCC):
  lock-based 1436 / 1582, no-wait 1410 / 1556, optimistic 1409 / 1561 (+2),
  strict-2pl 1400 / 1551, timestamp 1408 / 1554 (+3), wait-die 1412 / 1560;
  the others +1. Its tree path was re-pointed while it ran, so its profiles
  were built from `cac36e06db`, `078de3a296` (item-3 wording) or the final
  `03728ce658`; these differ only in comments and item 1's loop shape.
- Gate count 1279 (unchanged). rustfmt drift (stdin, base vs tip, every
  touched `.rs` file): none.

**Selene** (Gradle required, 0 failed, 0 skips everywhere).

- First tree (`6c630f8e20`: item 1 in the first shape, the commits before the
  rustfmt and wording amendments; `out-6c630f8e20/`): PMEM Zero/Undo/Redo
  7/7/7; CXL 20 (1 ignored); root rows lock-based, optimistic validation and
  timestamp ordering, each 101/101/101/115/115/112; extra lock-based rows
  112/101/101/101; `wasmtime-transaction-tools` 151;
  `tools/transactional-kotlin` 126 (3 ignored).
- Final tree `03728ce658` (`out/`): PMEM 7/7/7; CXL 20 (1 ignored); root rows
  lock-based 101/101/101/115/115/112; extra rows 112/101/101/101. The OV and
  TO root rows and the tool rows were not repeated: between the two trees
  only item 1's loop shape (CC-independent), comments and test layout
  changed.

## Evidence

Genoa `~/.cache/wasmtime-small-fixes-20261123/evidence` and Selene
`/mnt/nvme-scratch/shisoft/small-fixes/evidence` (scripts, results,
md5s). Toolchain 1.100.
