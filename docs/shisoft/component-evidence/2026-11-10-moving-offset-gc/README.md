# Moving-offset GC qualification evidence

The [runtime report](../../2026-11-10-moving-offset-gc.md) describes the feature,
results, review fixes, and limits. The final run passed all thirteen rows.

- Implementation: `8bfbbbff37`.
- Runner and final source baseline: `f3879cc25cb971217d2561f7f8c64e56a359fbf3`.
- Model and initial evidence: `ddc2239757`.
- Frozen source-input SHA-256:
  `105e8f7862fb726fe0582949917edcff70d219ae1651088a80fb3bdab91f6528`.

## Contents

[final/report.json](final/report.json) records every exact command, return code,
test count, raw-log checksum, and before/after input hash. Each boundary matches
the initial input hash. It covers the full default and table-MVCC library
suites, selected supported offset/moving suites, native-file integrations, and
compiler stack maps. It does not qualify every offset test or policy combination.

Files named `*.log.gz` contain the unmodified command output. Manifest paths in
the report have `.gz` appended in this archive; decompress them to inspect the
exact before/after source inventories. `qualify.py.gz` is the runner used.
Checksums in the report refer to uncompressed bytes. The original run directory
was `/tmp/wasmtime-moving-qualification-final-r1`.

The source manifests include 3,086 entries across the Wasmtime worktree, the
external patched wasm-tools repository, and inherited build/toolchain settings.
Rust sources, Cargo manifests/locks, toolchain/configuration files, and the
runner are hashed. Documentation and reports are excluded. Hashes are checked
at row boundaries; no filesystem lock or full hardware/compiler proof is claimed.

[development/index.json](development/index.json) preserves failed development
logs and the later passing native regression. These mutable-source checkpoints
are diagnostic history, not pinned final qualification. They retain the
exclusion-transfer, mapped-wrapper identity, shared-root authority, and fixture
failures that were corrected before the final run.

The [model evidence](../../../../experiments/transaction-components/direct-offsets/moving-epoch/evidence/report.json)
separately records both safe TLC runs and sixteen expected counterexamples.

## Reproduce

Run from this repository with the recorded toolchain and external path patches
available. The output directory must be new and outside the input checkouts.

```sh
python3 experiments/transaction-components/direct-offsets/moving-epoch/qualify.py \
  --output-dir /absolute/path/outside-checkout/new-moving-qualification
```

`--list` prints the embedded thirteen-row matrix without executing Cargo.
The runner uses offline, locked Cargo invocations, runs rows sequentially,
retains failures, and returns nonzero for failed/empty tests or input drift.
Ignored subprocess entry tests are invoked explicitly by their parent crash
tests; they are not silently counted as passed.
