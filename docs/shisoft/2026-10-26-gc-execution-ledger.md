# Persistent GC execution ledger

Objective: implement every milestone in the
[completion plan](2026-10-26-persistent-gc-completion-plan.md).
Status: active; the objective is not complete.

## Baseline preservation

The preceding coupled implementation, protocol models, regression tests, and
validation reports are saved in commit
`cf7cb4c83d73cc1b9a76b108ad6498144b297bf9`.
Subsequent work uses branch `persistent-gc-completion-2026-10-26` in
`.worktrees/persistent-gc`.

A separate clean checkout at `.worktrees/persistent-gc-baseline-verify` verifies
that commit without relying on later edits. Cargo uses the existing shared
target directory; dependencies come from the local offline Cargo cache.

| Fresh baseline check | Evidence | Result |
| --- | --- | --- |
| Default library suite | `/tmp/transaction-gc-completion-baseline-default.log` | 1,395 passed; zero failed; nine ignored; 71.76 seconds |
| MVCC library suite | `/tmp/transaction-gc-completion-baseline-mvcc.log` | 1,534 passed; zero failed; nine ignored; 74.95 seconds |
| Existing formal models | `/tmp/transaction-gc-completion-baseline-tlc/report.json` | All 51 expected outcomes matched; current model/config hashes verified |

The durable [baseline evidence artifact](gc-evidence/2026-10-26-baseline.json)
records source/tool hashes, test summaries, commands, tool versions, and the
clean-checkout check. This closes baseline preservation/reproduction; milestone
1's full resource accounting remains in progress.

## Requirement tracking

The evidence column must point to executed checks, measurements, or implemented
code. A design or passing narrow test alone cannot close a broader requirement.

| Plan milestone | Required completion evidence | Current status |
| --- | --- | --- |
| 1. Preserve and measure baseline | Saved commit; clean-checkout tests; repeatable workload ledger; payload/physical-write and memory classifications | Commit saved and clean-checkout tests/formal checks passed; measurement harness and resource/write inventory in progress |
| 2. Incremental directory | Stable-key format; positive/negative formal gate before dependent code; zero replacement directory pages for unchanged entries; bounded changed-page writes; crash/reopen regression suite | Contract specified; independent 24-case gate passed and hashes verified; runtime implementation underway; new real-Store unchanged-write regression reproduces baseline failure |
| 3. Bounded metadata/recovery | Demand-loaded slots; bounded overlays/version tracking/reconstruction; measured fixed-working-set memory; pin/exhaustion behavior | Incomplete; allocation and slot-access inventory underway |
| 4. Sustained reclamation | Precise tail dependency tracking; remaining application checkpoints/retention; reserves/backpressure; bounded obsolete storage measurements | Incomplete |
| 5. Resumable cleaner | Durable or boundedly reconstructible cleanup positions; larger-record range copies; multiple regions; crash/reuse tests and repeated-work measurements | Incomplete |
| 6. Sequential writes | Complete write ledger; append-based metadata replacements; read/replay cost accounting; measured write/flush reduction | Incomplete; initial write-path inventory underway |
| 7. Qualification | Complete plan test matrix, resource measurements, final default/MVCC/formal gates, documented supported bounds | Incomplete |

## Execution rules

- Keep quiescent admission and existing identity/version guarantees throughout.
- All persistent GC records remain in the existing main-log durability path.
- Run new protocol gates before dependent implementation. Keep source hashes,
  expected negative controls, and actual execution evidence.
- Commit coherent verified increments. Existing upstream contribution policy
  remains in force; work here does not publish upstream contributions.
- Report unsupported measurements explicitly. File-size growth is not the same
  measurement as bytes written, and a cache reservation is not measured RSS.
- Keep the full seven-milestone objective active until requirement-by-requirement
  verification proves it complete.

## Instrumented baseline and incremental-directory verification

Commit `13a7ea3b952df7eca088624dd7b0574b6908a81b` adds the file-backed
I/O observer and deterministic measurement harness. A clean detached checkout
passed 1,397 default and 1,536 MVCC library tests (zero failures; ten ignored
in each configuration). Both measurement runs completed 36 GC rows and twelve
whole-scenario summaries. The [instrumented baseline artifact](gc-evidence/2026-10-26-instrumented-baseline.json)
records exact commands, hashes, storage location, and results.

The six measured scenarios cover unchanged heaps, few updates, root removal,
churn, large root sets, and large arrays, at sizes 32 and 128 for three rounds.
Sparse numeric identities are covered by directory correctness tests, not by
this public harness. The observer counts successful mapping writes and requested
flush coverage; those are not device-write bytes. Process RSS/high-water values
include application and JIT state and do not establish component memory bounds.
Live/obsolete/pinned byte classification and component peak accounting remain
open requirements for subsequent milestones.

The independent incremental-directory formal gate passed all 24 expected
outcomes before dependent runtime implementation. Its model/config hashes are
preserved in the [formal evidence](gc-evidence/2026-10-26-incremental-directory-tlc.json).
The prior relocation suite also passed all fourteen expectations using the
updated driver, whose terminal state-cache cleanup preserves logs and reports.

The new real-Store unchanged-directory regression failed against the old writer
(one replacement page, 424 payload bytes) and passes with stable-key reuse.
The focused command `cargo test -p wasmtime --lib --offline -j4 directory -- --test-threads=4`
passed **63 tests**, zero failed, in 2.18 seconds. Evidence:
`/tmp/transaction-gc-incremental-directory-targeted-2.log`.
Coverage includes fixed-path updates, sparse identities, constant-depth root
validation, format migration, shared-page preservation, obsolete/orphan page
retirement, actual chunk generation reuse, and reopening after physical removal.

Integration review caught a typed-membership bug: the cut-tree reader's unknown
format fallback would retain every obsolete version-two directory page. The
combined predicate now recognizes supported directory pages before falling
through to cut membership. A memory-store regression and real-file retirement
fixtures cover this behavior. The full default library suite subsequently passed **1,414 tests**, zero failed,
ten ignored, in 44.28 seconds (`/tmp/transaction-gc-incremental-directory-default.log`).
The MVCC suite and identical-workload comparisons remain required before closing
milestone 2.
