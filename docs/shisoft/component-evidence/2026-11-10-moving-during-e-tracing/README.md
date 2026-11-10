# Unfinished-E relocation qualification

See the [runtime report](../../2026-11-10-moving-during-e-tracing.md) for the API,
protocol, review, test counts and limits.

- Implementation: `8127905262`.
- Final source baseline: `f4c69c127726d1fb998bb41013a0bf4cf8cb89ff`.
- Model/evidence: `639586679f`.
- Final source-input SHA-256:
  `756b476d5aee7f6ff31e987677f0f14dce070e5f0ef9772bc16cf403e487449c`.

## Final evidence

[final/report.json](final/report.json) records all thirteen passing commands,
return codes, test counts, raw-log hashes, and unchanged before/after source
hashes. Logs, manifests, the runner, and the driver output are compressed with
gzip. Append `.gz` to the uncompressed log/manifest paths in the report to find
their archived bytes. Log checksums refer to decompressed content.

The manifests freeze 3,090 inputs across the Wasmtime worktree, external patched
wasm-tools source, and inherited build/toolchain settings. Rust sources, Cargo
manifests/locks, toolchain/configuration, and the runner are checked at every row
boundary. Documentation and reports are excluded. This is not a filesystem
lock or a full compiler/storage-hardware proof.

The final run directory was `/tmp/wasmtime-overlap-e-qualification-final-r2`.
The full default/table-MVCC suites passed 2,079/2,219 tests; the selected moving
SV/MVCC suites passed 176/183 tests. Ignored child entries are invoked explicitly
by crash tests, not counted as ordinary passes. Existing full-offset-suite
limitations remain documented in the earlier integration report.

## Preserved failures

[failed-qualification-r1/report.json](failed-qualification-r1/report.json)
preserves the first frozen thirteen-row run. Its two moving-library rows each
failed one older in-place crash fixture: the fixture called the public moving
strategy and could no longer observe its expected pre-bootstrap seal cut.
`f4c69c1277` makes that fixture call the shared in-place phase directly, matching
its other helper and retaining all four original cuts. The actual public moving
and unfinished-E crash matrices remain separate and passed.

[development/index.json](development/index.json) retains mutable development
compile/test logs, including a zero-test selection attempt; these are not final
qualification. The focused four-cut regression after correction is also in
`development/wasmtime-overlap-e-inplace-crash-fixture-r1.log.gz`.

The [model evidence](../../../../experiments/transaction-components/direct-offsets/moving-epoch/overlap-e/README.md)
separately archives the safe model checked before runtime coding, the final
fourteen fault witnesses, and a nonzero-cursor relocation coverage witness.

## Reproduce

With the recorded toolchain and external path dependencies available, use a new
directory outside the input checkouts:

```sh
python3 experiments/transaction-components/direct-offsets/moving-epoch/qualify.py \
  --output-dir /absolute/path/outside-checkout/new-overlap-qualification
```

`--list` prints the thirteen embedded rows. The runner uses offline, locked,
sequential Cargo commands and returns nonzero on failures, empty test runs, or
source drift. It does not suppress failed rows.
