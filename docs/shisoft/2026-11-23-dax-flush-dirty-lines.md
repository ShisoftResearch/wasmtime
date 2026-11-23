# DAX flush keeps unflushed lines dirty on failure (2026-11-23)

A pre-freeze correctness fix found by the interface doc review. Branch
`fix/dax-flush-dirty-2026-11-23` at base `f83f69aac4`. Commits:
`336f69706c` (the fix and its regression test), `20ab4a7430` (the
`SelectedAddressing::KIND` pin), and this note.

## The bug

`DurableMappedBytes::flush` promises that a failed flush leaves its range
dirty, so a retry still writes it back. `DaxPmemMapping::flush` did not keep
that promise. It takes the range's dirty lines (`take_dirty`, which removes
them from the dirty set) and writes each taken range back with
`PersistEngine::flush`. A failure returned through `?`. The failing range and
every range after it had already been taken, so they were no longer dirty. A
retried flush skipped them and reported success, although the bytes were
never written back. On x86_64 CLWB cannot fail. On every other target each
PMEM flush fails, so these lines were always lost there.

`DaxPmemBlockRegion::flush_for_capture` (`append_policy/capture.rs`) had the
same loop and the same bug; it is fixed the same way.

`FileBackedMapping::flush_bytes`, the other `take_dirty` caller, was already
correct. When `msync` fails it re-marks every taken range. `msync` writes back
the whole range whatever the marks say, so file-backed marks only bound the
set and feed the persistence simulator. Its only other failure points after
the take are test-only (the simulator and the mapping fault seam).

## The fix

Both loops iterate the taken ranges by index
(`for (index, range) in dirty.iter().enumerate()`). On error they call
`remark_unflushed_dirty(native, &dirty[index..], error)`, a free function in
`block_region.rs` marked `#[cold]` and `#[inline(never)]`. It re-marks the
failing range and every later one through `NativeExclusion::mark_dirty` and
returns the original error. A range that cannot be re-marked (a poisoned
shard) does not stop the others; the first such failure is added to the error
as context. Ranges written back before the failure stay clean. The trait doc
now says that both mappings keep the contract.

The loop shape was chosen by measurement. Any change to these functions
repartitions the codegen units of the release CGU-16 builds, so inlining and
placement shift in unrelated functions, Zero hot ones included. Five shapes
were screened (Genoa evidence `hcmp/`). The first two candidates kept a live
`IntoIter` and passed `IntoIter::as_slice` to the helper (on `NativeExclusion`,
then as a free function). Both changed `offset scalar_precast` by +5..+6% and
`table cold_transactions` by +7..+8%, reproduced in two A/B runs. An inline
re-mark loop without a helper also failed. The index form passed.

## Regression test

`PersistEngine::flush` in pretend mode never fails, so a `cfg(test)` seam
was added: `pmem_flush_fault_for_test::fail_nth(n)` makes the n-th non-empty
`PersistEngine::flush` on the current thread fail once (a guard clears it).
The test `dax_flush_failure_keeps_unflushed_lines_dirty` (block_region tests)
writes three non-adjacent lines of a pretend-mode DAX mapping, fails the
second write-back, and checks that:

- only the first range was written back (the flush counters);
- exactly the second and third ranges are dirty;
- a retried flush writes back exactly those two, and nothing stays dirty.

It needs no PMEM and runs in every `cargo test` build. As a negative control,
the base flush loop with the same test fails: the dirty set is `[]` where
`[1024..1088, 2048..2112]` is expected.

## The KIND pin

The `const _` assertion in `transaction/addressing.rs` compared
`SelectedAddressing::KIND` with `TransactionBuildComponents::compiled().addressing`.
`compiled()` reports that same `KIND`, so the check was vacuous. Each
`cfg_select!` arm now pins its own `KIND`: `PersistentOffset` under
`transaction-address-offset`, `ObjectTable` otherwise. Because the arm is chosen
by the cargo feature, this checks that `KIND` agrees with the feature, and it
adds no feature gate. It is compile-time only.

## Evidence

Genoa `~/.cache/wasmtime-dax-flush-20261123/evidence` and Selene
`/mnt/nvme-scratch/shisoft/dax-flush/evidence` (README, scripts, results).
Toolchain 1.100.

- **Machine code** (release CGU 16, one build path, six configs,
  per-function normalized disassembly against base). Differing functions:
  harness offset 30, table 36, mvcc 103; CLI table 16, offset 62, mvcc 697.
  In all six, the intended functions differ: `DaxPmemMapping::flush`,
  `DaxPmemBlockRegion::flush_for_capture`, and the new
  `remark_unflushed_dirty`. The rest is codegen-unit repartitioning. All 27
  `.cwasm` files are identical. The `KIND` pin alone changes no function.
- **Zero A/B** (Selene, cold 3×20 + warm 3×6 pooled, A/A control, idle check
  per batch). The final harness binaries are md5-identical to the screened
  variant that passed. A dedicated run passes, with all 14 Zero cases within
  3%:
  - worst: `offset cold_transactions` +2.6% [+2.1, +3.1] (+1.9% for the same
    binary in the screening run);
  - `mvcc cold_transactions` +1.7%, `offset scalar_precast` +1.6%,
    `table cold_transactions` +1.3%;
  - A/A worst +0.9%.
- **Lib suites** (Genoa, 17 rows): base and final rc=0. Every final row is
  base + 1 passed (the new test), with ignored counts unchanged.
  - A run of the second candidate hit one load-dependent failure,
    `home_versions` `stress_current_readers_against_redo_writers_with_aborts`
    (`reads > 0`: the readers were not scheduled before the writer finished).
    In isolation it passed 20/20 on both that candidate and base.
- **Selene** (final tree, Gradle required):
  - PMEM Zero/Undo/Redo 7/7/7;
  - CXL 20 (1 ignored);
  - root integration rows, lock-based, through
    `scripts/transaction-root-integration-rows.py`: 101/101/115/115/112;
  - 0 failed and 0 skips everywhere.
- **Gate count** 1279, unchanged.
- **rustfmt drift** (stdin, base → final): `block_region.rs` 445 → 442,
  `capture.rs` 45 → 33, `addressing.rs` 4 → 4.
