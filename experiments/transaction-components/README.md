# Transaction component experiments

This directory contains standalone logging, naming, addressing and GC
experiments. Their experimental formats and CLI choices do not configure the
Wasmtime runtime. The same worktree also includes core visibility/GC-admission
module refactoring and a strict-2PL semantic-version validation fix, documented
in [Wasmtime transaction component modules](../../docs/shisoft/2026-11-10-wasmtime-component-modules.md).
Those runtime changes have separate verification from the experiments below.

The [file-backed policy tool](policy-store/README.md) implements Zero, Redo and
Undo logging with indexed object finding. Indexed finding is its sole lookup
policy: the scan feature, table selectors and table-mode switches have been
removed. `--table off` and `--object-table off` fail before accessing storage.
Persistent offset addressing is implemented in the separate
[file-backed GC/addressing harness](offset-store/README.md), which compares direct
storage offsets with stable object-table names using actual file relocation and
reclamation. Its registered writable host roots let the collector rewrite aliases
and retained E roots during moving GC. Its [TLA+ sidecar](direct-offsets/README.md)
checks publication and root-rewrite ordering, including explicit fault controls.
The harness does not implement a production raw-Wasm pointer ABI or enumerate
real Wasm stack/register roots; those require further runtime integration.

| Experiment | Available variants | What it demonstrates |
| --- | --- | --- |
| [Logging](logging/notes.md) | Whole images / field deltas | Different bytes and predecessor dependencies under one publication protocol |
| [Resolution](addressing/notes.md) | Sparse tree / dense vector | Container substitution with the same logical names; high-ID limitations |
| [Naming](addressing/naming.rs) | Monotonic / generation-qualified slots | Distinct name policies, stale-name rejection and exhaustion without wrap |
| [TLA+](models/README.md) | Existing safety searches, fault controls and witnesses | Finite publication, relocation and name-reuse checks |
| [File-backed policies](policy-store/README.md) | Zero / Redo / Undo, all with indexed finding | File recovery, logging changes, process exits and read/write counters |
| [GC/addressing harness](offset-store/README.md) | Direct storage offsets / stable object-table names | Real file moving GC, registered host roots, retained E, relocation and reclamation |
| [Direct-offset TLA+ sidecar](direct-offsets/README.md) | Safety searches, fault controls and witnesses | Complete root publication, field/live-root rewriting, crash selection and nonmoving fallback |

The policy-store default compiles Zero logging and indexed finding. A specialized
build selects `logging-zero`, `logging-redo` or `logging-undo` together with
`object-table-indexed`. `comparison` enables all three logging policies and all
auxiliary probes. See the [active feature guide](policy-store/README.md#available-features)
for the full feature inventory and validation counts.

Use fresh store directories:

```sh
cargo run --manifest-path experiments/transaction-components/policy-store/Cargo.toml \
  --no-default-features --features logging-undo,object-table-indexed \
  -- run /tmp/new-undo-store --transactions 8

cargo run --manifest-path experiments/transaction-components/policy-store/Cargo.toml \
  --features comparison \
  -- compare /tmp/new-logging-comparison --transactions 8 --lookups 100
```

`run` keeps one logging policy for the workload. `demo` exercises the compiled
logging policies and recovery. `inspect` checks an existing store. `policies`
lists the compiled logging choices and `object-table=indexed`. Comparison emits
nine CSV rows: commit, lookup and abort for each of Zero, Redo and Undo. Commit
costs include index refresh; steady-state lookups perform checked direct reads
without scanning. Recovery and index construction still use streaming scans.

## Reproduce the current gate

With Python, Rust, Java and an existing TLC jar:

```sh
python3 experiments/transaction-components/verify.py \
  --jar /path/to/tla2tools.jar --output-dir /tmp/transaction-components-run
```

Use a fresh output directory outside the checkout. The runner freezes the
selected source files, current guides, imported ObjectId module, formatting
configuration, runners and TLC jar before testing. Generated executables and
Cargo homes/targets stay outside the repository. Commands, versions, counts and
hashes are saved to `validation.json`; detailed feature and model reports are
saved below `features/` and `tla/`.

The current gate checks the Rust probes, all three indexed CLI recipes, reopen,
logging demonstrations, refusal of removed selectors, the nine-row comparison,
and the 13-profile feature matrix. It also runs all 32 existing TLA+ outcomes:
11 complete safety searches, 16 injected fault controls and five reachability
witnesses. Deliberate controls must produce the specified invariant violation
and event sequence; parser failures, timeouts and unexpected violations fail the
gate. The existing models retain their abstract On/Off controls; those controls
do not advertise a scan option in the current executable. The completed offset
harness has a separate seven-profile verifier, and its TLA+ sidecar has a separate
21-outcome gate. Neither is included in this outer runner; their guides describe
their own scope and reproduction. Core runtime validation is documented in
[the runtime module report](../../docs/shisoft/2026-11-10-wasmtime-component-modules.md#verification).

## Historical evidence

The [original evidence](evidence/README.md) records the historical 17-model gate
at `d60fc6b9c4`. The [policy evidence](policy-store/evidence/README.md) records the
pre-module run at `b1823af6ed`. The [feature evidence](policy-store/feature-evidence/README.md)
records an earlier module/feature matrix, including retired scan recipes. These
frozen results remain unchanged and are not current option guides.

The earlier [comparison report](../../docs/shisoft/2026-11-10-switchable-logging-object-finding.md)
and [findings](../../docs/shisoft/2026-11-09-logging-addressing-exploration.md)
provide historical context. These small formats and name bit splits are
experimental fixtures, not runtime qualification or hardware benchmarks.
