# Wasmtime transaction component modules

The real Wasmtime runtime now keeps single-version and MVCC visibility in
separate source files, and selects the matching persistent-GC admission module
at compilation. The subsequent [offset ABI integration](2026-11-10-offset-addressing-integration.md)
adds compile-selected persistent addressing and reports it through
`TransactionBuildComponents`; its restricted native profile has separate evidence.
Its seven concurrency-control policies already had independent
feature-gated modules. Storage remains a setup-time choice. These runtime
components are separate from the standalone logging/addressing exploration
package described in [the policy package guide](2026-11-10-component-policy-feature-modules.md).

## Build choices

All paths in this table are relative to
`crates/wasmtime/src/runtime/transaction/`.

| Component | Implementation files | Selection |
| --- | --- | --- |
| Concurrency control | `concurrency/lock_based.rs`, `no_wait_abort.rs`, `optimistic_validation.rs`, `strict_2pl.rs`, `timestamp_ordering.rs`, `wait_die.rs`, `wound_wait.rs` | Exactly one corresponding `transaction-cc-*` feature |
| Single-version visibility | `visibility/single_version.rs` | Absence of `transaction-mvcc` |
| MVCC visibility | `mvcc/visibility.rs` and supporting `mvcc/` modules | `transaction-mvcc` |
| Single-version GC admission | `state/gc_admission_single_version.rs` | Absence of `transaction-mvcc` |
| MVCC GC admission | `state/gc_admission_mvcc.rs` | `transaction-mvcc` |

The concurrency feature names are:

```text
transaction-cc-lockbased
transaction-cc-nowait-abort
transaction-cc-optimistic-validation
transaction-cc-strict-2pl
transaction-cc-timestamp-ordering
transaction-cc-wait-die
transaction-cc-wound-wait
```

`transaction` requires exactly one concurrency policy. Each policy feature
already enables `transaction`. `transaction-mvcc` also enables `transaction`,
but does not choose a concurrency policy. Cargo features are additive: replacing
the default lock-based choice requires `--no-default-features` and an explicit
set of the other required Wasmtime capabilities.

For example, a runtime library using Cranelift, strict two-phase locking and
MVCC can be built with:

```sh
cargo build -p wasmtime --lib --no-default-features \
  --features std,runtime,cranelift,gc,gc-null,wat,transaction-cc-strict-2pl,transaction-mvcc
```

Omit `transaction-mvcc` to select single-version visibility. With default
features retained, `cargo build -p wasmtime --lib --features transaction-mvcc`
selects the default lock-based policy plus MVCC.

The transactional module-type recovery path also needs `Module::signatures()`.
Its feature guard now includes `transaction`, so the example builds with only
`gc-null` and without enabling the component model or another native collector.

`TransactionBuildComponents::compiled()` reports the linked concurrency and
visibility choices. `TransactionComponentConfig` checks that requested build
choices match that library; it does not switch implementations at runtime.

## Shared contracts and collector behavior

[`concurrency/mod.rs`](../../crates/wasmtime/src/runtime/transaction/concurrency/mod.rs)
retains `TransactionConcurrencyControl` and the selected type.
[`visibility.rs`](../../crates/wasmtime/src/runtime/transaction/visibility.rs)
retains `TransactionVisibility`, snapshot types and the selected visibility type.
[`object_gc.rs`](../../crates/wasmtime/src/runtime/transaction/object_gc.rs) retains
`TransactionPersistentGc` and `TransactionMvccGcView`.
`state.rs` retains the shared persistent-GC operation wrapper,
while the selected leaf owns admission and dispatch.

MVCC admission still obtains its MVCC barrier before shared admission, retires
pending undo cleanup, selects the policy once, completes the full rebase, and
then invokes the collector with the appropriate metadata. Single-version
admission retains shared admission, cleanup and policy selection, and passes no
MVCC metadata. Permit declaration and drop order are unchanged.

These are two admission adapters for the existing retained-graph collector.
`CurrentStatePersistentGc` remains shared and available in both builds. Exclusive
and interleaved marking remain modes of the same collector.

MVCC visibility stays in the `mvcc` module so its existing Rust privacy boundary
and internal `mvcc::MvccVisibility` reexport remain intact. Normal MVCC libraries
exclude the single-version policy file. MVCC unit-test builds also include it to
keep the existing typed-read tests.

## Setup choices

`TransactionStorageConfig` chooses volatile or checked file-backed storage during
setup. The internal memory backends retain their existing setup selection; no
new compile-time storage selection is introduced here. The experimental Zero,
Redo, Undo and indexed addressing features still belong to the independent policy
package and are not Wasmtime runtime features.

Wasmtime's original `gc-drc`, `gc-copying` and `gc-null` implementations already
have feature/module boundaries. Their algorithms are unchanged.

## Verification

`scripts/transaction-component-modules-check.py` runs the two full library
suites, then builds and runs transaction tests for every concurrency policy with
both visibility modes. It checks normal-library compiler dependency files to
verify that each selected policy file is included and the other policy files
are excluded. The shared optimistic-certification helper is allowed where
required; it is not an additional selected concurrency policy.

The runner also checks the existing compile errors for missing and conflicting
concurrency features, preserves the lockfile, and hashes its input files.

```sh
python3 scripts/transaction-component-modules-check.py \
  --output-dir /tmp/wasmtime-component-results \
  --target-dir /tmp/wasmtime-component-target --jobs 4
```

Use a fresh output directory outside the repository. This workspace uses local
transactional wasm-tools patches inherited from `.cargo/config.toml`; the
runner uses the workspace's resolved dependencies with `--offline --locked`.

## Results

The [final runtime ledger](component-evidence/2026-11-10-runtime-modules/report.json)
binds its inputs to implementation commit `058431a1e2` and passed both full library suites: 2,059 tests
(17 ignored) with default features and 2,198 tests (18 ignored) with MVCC.
All 14 concurrency/visibility profiles passed their transaction suites and
normal-library source-exclusion checks. Missing and conflicting CC selections
were rejected as expected. The lockfile and recorded policy inputs remained
unchanged during the final run.

The broader matrix exposed failures already reproducible on the pre-refactor
commit. Strict 2PL used directory metadata revisions as object payload versions,
so first-time unchanged promotion invalidated a suspended reader. Shared
single-version object validation now uses semantic write versions for strict
2PL too; a real payload write advances that version. The regression checks both
unchanged promotion and a subsequent changed payload.

Several existing fixtures were also corrected: snapshot reads use a transactional
function context; recovery fixtures publish durable roots; ownerless policies
are allowed to read unchanged committed values; and timestamp-ordering tests
choose transaction order and gates that exercise their intended conflict point.
These changes retain exact value, conflict-handler and cleanup assertions.

The smaller strict-2PL builds with only `gc-null` pass with and without MVCC,
as does the matching transaction-disabled build. The accessor guard correction
is independent of the original native GC algorithms.
