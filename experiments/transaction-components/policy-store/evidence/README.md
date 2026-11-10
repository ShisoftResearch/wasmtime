# Qualified switchable-policy experiment

Frozen run:

```text
/home/shisoft/.cache/wasmtime-component-policies/2026-11-10-final
```

`validation.json` records every command, probe count, CLI result, comparison row,
recovery sample and source fingerprint. `freeze.json` includes the actual Rust
module inputs and baseline commit. `tla-report.json` / `tla-freeze.json` identify
the complete 32-case model run. Compressed log hashes refer to the uncompressed
bytes. `artifact-hashes.json` covers the saved evidence files themselves.

| Check | Result |
| --- | --- |
| Prior resolver/naming/encoding probes | 20 passed |
| File-backed policy/finder/coordinator tests | 16 passed; 2 ignored subprocess entry points |
| Warnings-denied compilation and formatting | Passed |
| CLI fixed recipes | All six passed, keeping the selected table/log mode |
| CLI switching demos | All six passed |
| CSV comparison | All six recipes × commit/lookup/abort phases |
| TLA+ | All 32 expected outcomes matched |
| Integrated crash matrix | 74 commit exits, 124 recovery exits, 74 uninterrupted recovery oracle samples |

Engine tests additionally enumerate abort, capture and recovery boundaries.
Those extra process exits are not included in the integrated 74/124 counts.
The accepted-commit/index-refresh fault test verifies that reads and mode changes
remain blocked until reopen, and that the accepted update survives.

`comparison.csv` contains the fixed two-object/8-transaction/100-lookup run.
`recovery.csv` contains one full reopen of a copy of each integrated crashed
store, before the original copy undergoes repeated recovery interruption.
The journal's E snapshot copying is common setup and reset out of the per-write
counters. This is not an optimized comparison of production E-preservation costs.

These are a standalone backend's real filesystem operations, not Wasmtime
runtime or hardware power-loss qualification. Cache, framing, full index refresh,
unretired histories and the tiny workload limit performance conclusions.

Earlier source windows are retained externally as `2026-11-10-pilot` and
`2026-11-10-qualified`. The final run adds fixed-recipe CLI commands and uses
the strengthened actual-repair model witnesses. Historical evidence in
`../../evidence/` belongs to `d60fc6b9c4`, before these additions.
