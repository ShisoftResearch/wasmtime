# Direct offset comparison evidence

[Measured results and interpretation](REPORT.md) compare cascading publication
with the forwarding chain. The [chart](comparison.png) includes the minimum and
maximum paired ratios; they are observation ranges, not confidence intervals.

All 144 selected native observations passed correctness and contract validation.
The [verification receipt](verification.json) records scope and the rejected
validator mutations. [Summaries](summary.csv), [paired observations](pairs.csv)
and [input bindings](inputs.json) retain the numerical evidence behind the report.

The [native evidence archive](native-evidence.tar.gz) contains 788 files: commands,
build logs, source/binary hashes, frozen build and campaign scripts, raw native
outputs, oracle receipts, calibration outputs, and the earlier capacity failure.
Every member was read back and matched to its SHA-256 entry in the
[archive index](evidence-index.json). Binaries, Cargo targets and sparse storage
files are excluded. The original executable and store files remain under
`/home/shisoft/.cache/wasmtime-offset-chain-comparison-20261112/`.

The first 64-chunk attempt has six passing observations and one capacity failure;
none is used in the selected 512-chunk comparison. Its runner was reconstructed
and matched to the original recorded hash before archival. The selected runner
and original builder also match their recorded hashes exactly.

The native runtime source was unchanged during and after the comparison.
The old runtime is `19e61eb2c9`; the candidate runtime code is `75394fa3c1`.
Build revision `9034ba0cfc` adds only this benchmark package to the candidate.
The source package is
[offset-chain-comparison](../../../experiments/transaction-components/offset-chain-comparison/README.md).

This experiment does not modify the running Optane component matrix and makes
no native PMem, concurrency, moving-GC or power-loss performance claim.
