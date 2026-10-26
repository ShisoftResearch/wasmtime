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
1's measurement harness and full accounting remain in progress.

## Requirement tracking

The evidence column must point to executed checks, measurements, or implemented
code. A design or passing narrow test alone cannot close a broader requirement.

| Plan milestone | Required completion evidence | Current status |
| --- | --- | --- |
| 1. Preserve and measure baseline | Saved commit; clean-checkout tests; repeatable workload ledger; payload/physical-write and memory classifications | Commit saved and clean-checkout tests/formal checks passed; measurement harness and resource/write inventory in progress |
| 2. Incremental directory | Stable-key format; positive/negative formal gate before dependent code; zero replacement directory pages for unchanged entries; bounded changed-page writes; crash/reopen regression suite | Contract in preparation; formal worker active; runtime not implemented |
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
