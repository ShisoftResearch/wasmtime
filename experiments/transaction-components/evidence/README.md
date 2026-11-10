# Evidence for component feasibility experiments

The frozen combined run is:

```text
/home/shisoft/.cache/wasmtime-gc-tlc/logging-addressing-final-2026-11-09
```

`validation.json` and `freeze.json` identify exact source inputs, commands,
tool versions, results and hashes. `tla-report.json` / `tla-freeze.json` identify
all model cases and each TLC log. Compressed probe/TLC logs preserve the bytes
whose uncompressed hashes appear in the ledgers. `artifact-hashes.json` covers
the saved evidence files. The jar itself and frozen source copies remain in the
external run directory; supply a TLC jar explicitly when reproducing elsewhere.

| Final check | Result |
| --- | --- |
| Resolver probe, importing real ObjectId | 5 passed |
| Naming probe, including real ObjectId baseline | 6 passed |
| Logging encoding and crash-image probe | 9 passed |
| Rust formatting and warnings-denied test compilation | Passed for all three probes |
| TLA+ complete safety searches | 5 matched |
| TLA+ injected fault controls | 9 expected violations matched |
| TLA+ positive reachability witnesses | 3 expected negated-property violations matched |

The logging initial-prefix sweep covers 74 possible crash images across both
encodings. Other tests add abort/later-commit and lost-reply cases; 74 is not a
total crash count for all tests. Cells/decisions are atomic model units, with
stronger provisional-entry fencing than the runtime's batched object path.
No hardware crash/durability result or runtime performance result is inferred.

Initial model iterations are retained outside the checkout:

- `logging-addressing-exploration-2026-11-09`: unconstrained Boolean assignment.
- `logging-addressing-exploration-fixed-2026-11-09`: corrected first twelve cases.
- `logging-addressing-naming-2026-11-09`: mixed string/record empty-name sentinel.
- `logging-addressing-naming-qualified-2026-11-09`: subsequent sentinel edit also
  changed a fault-label literal, rejected by semantic analysis.

Those invalid runs were not accepted as fault controls. Representative logs
and their reports are included as `superseded-*` artifacts. The final frozen
run corrects both model issues and reruns every probe and all seventeen cases.

No production source changed. The original transaction checkout's pending
changes were kept separate and its tracked diff was verified unchanged.
