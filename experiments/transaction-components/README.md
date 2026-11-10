# Transaction component experiments

Isolated exploration based on `transaction` at `7e2af92ac6`. No production
runtime changes, configuration switches or durable-format changes are included.
The [Cargo policy modules and feature guide](../../docs/shisoft/2026-11-10-component-policy-feature-modules.md)
now define compile-time choices and comparison builds.

The new [file-backed policy tool](policy-store/README.md) does provide its own
experimental Zero/Redo/Undo and object-table On/Off switches. They are not
Wasmtime configuration options. Its
[comparison report](../../docs/shisoft/2026-11-10-switchable-logging-object-finding.md)
records the implementation and remaining integration work.
Visibility is treated as a transaction subcomponent in the accompanying
[findings and follow-up plan](../../docs/shisoft/2026-11-09-logging-addressing-exploration.md).

| Experiment | Variants | What it demonstrates |
| --- | --- | --- |
| [Logging](logging/notes.md) | Whole images / field deltas | Different bytes and predecessor dependencies under one publication protocol |
| [Resolution](addressing/notes.md) | Sparse tree / dense vector | Container substitution with the same logical names; high-ID limitations |
| [Naming](addressing/naming.rs) | Monotonic / generation-qualified slots | Distinct name policies, stale-name rejection and exhaustion without wrap |
| [TLA+](models/README.md) | Safe variants, fault controls and witnesses | Finite publication, relocation and name-reuse checks |
| [File-backed policies](policy-store/README.md) | Zero / Redo / Undo × object table On / Off | Actual file recovery, switching, process exits and read/write counters |

Reproduce with Python, Rust, Java and an existing TLC jar:

```sh
python3 experiments/transaction-components/verify.py \
  --jar /path/to/tla2tools.jar --output-dir /tmp/transaction-components-run
```

Use a fresh output directory outside the checkout. The runner freezes source
inputs, the real imported ObjectId module, formatting configuration, runner and
TLC jar. It compiles/tests the frozen probes and checks the frozen models.
Commands, tool versions, counts and hashes are saved to `validation.json`.
Generated executables stay outside the repository.

The [original evidence](evidence/README.md) records the historical 17-model gate
at `d60fc6b9c4`; current model inputs have since grown. The
[policy evidence](policy-store/evidence/README.md) records the pre-module run at
`b1823af6ed`. The [feature evidence](policy-store/feature-evidence/README.md) records
the current module/feature matrix. These probes are neither alternate Wasmtime implementations nor
runtime/hardware benchmarks.
The small byte formats and name bit splits are experimental fixtures.
