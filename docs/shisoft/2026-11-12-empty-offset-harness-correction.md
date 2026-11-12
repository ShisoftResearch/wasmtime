# Empty offset harness correction

## Observed stop

The frozen `19e61eb2c9` Optane component campaign stopped after 3,170 passing
cases on `offset--offset-file-optane-transaction_offset_store-qualification`.
The library test executable exited successfully but ran zero tests, with no
filter. The campaign correctly rejected it. This was a planner/build-target
error, not a failed runtime assertion.

The terminal evidence is archived locally under
`/home/shisoft/.cache/wasmtime-moving-timing-full8836-terminal-20261111/`.
The original attempt, source freeze, binaries, operator and receipts are retained.

## Correction

Offset-store qualification selects the `collector` integration target for each
addressing policy and storage medium. Future builds use `--test collector`
instead of `--tests`, avoiding the empty library harness. The test validator
still requires at least one passing test.

Exactly four empty-library rows are removed: table/offset addressing crossed
with file-nvme/file-optane. The corrected plan has 9,484 rows: 8,832 executable
cases, 644 unsupported compositions and eight separate-PMem qualification
placeholders. The offset suite contains eight real cases: four relocation
examples and four integration-test qualifications.

## Verification

- All 41 Python tests in `test_remote_all_components`,
  `test_report_all_components` and `test_remote_pmem_final` passed.
- Compared the corrected plan with the archived `planned-cases.json`: exactly
  the four empty-library rows disappeared; all 9,484 surviving case definitions
  are identical, and no case was added.
- Regression coverage checks the real integration targets and explicit Cargo
  target selection. Existing coverage still rejects zero-test output.
- `git diff --check` passed.

Removing cases changes the deterministic shuffled execution order. A successor
campaign must record its own plan/operator identity. Only previously passing,
unchanged cases whose receipts and raw evidence verify may be imported, with
provenance. Failed or interrupted attempts remain in the original campaign and
are never promoted to passes. No remote rebuild is needed: the frozen build
already contains the collector integration binaries.

This correction does not benchmark the newer offset-forward-chain source.
Successor launch and completion evidence will be recorded separately.
