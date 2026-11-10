# Policy modules and compile-time selection

Historical report for `69faf64c43`. Live scan lookup has since been removed;
see the [current policy package](../../experiments/transaction-components/policy-store/README.md)
and [direct offset collector harness](../../experiments/transaction-components/offset-store/README.md).
The frozen results below describe the earlier implementation.

Implementation committed as `69faf64c43` in
`explore/logging-addressing-2026-11-09`, on top of `b1823af6ed`.
The exploration backend is now an independent, dependency-free Cargo package.
Each implemented policy has its own source module and feature gate. This work
does not integrate the experimental backend into Wasmtime or change the
production Wasmtime GC/storage algorithms.

## Component inventory

Paths below are relative to `experiments/transaction-components/`.

| Component | Policy modules | Cargo features | Scope |
| --- | --- | --- | --- |
| Logging and recovery | `policy-store/engine/logging/zero.rs`, `redo.rs`, `undo.rs` | `logging-zero`, `logging-redo`, `logging-undo` | Real file-backed policy backend |
| Object finding | `policy-store/finder/indexed.rs`, `scan.rs` | `object-table-indexed`, `object-table-scan` | Real file-backed policy backend |
| Naming | `addressing/naming/monotonic.rs`, `qualified.rs` | `naming-monotonic`, `naming-qualified` | Bounded naming model |
| Resolver representation | `addressing/resolver/sparse.rs`, `dense.rs` | `resolver-sparse`, `resolver-dense` | Resident-container model |
| Publication encoding | `logging/encoding/whole.rs`, `delta.rs` | `encoding-whole`, `encoding-delta` | Encoding/crash-image model |

Naming/resolver/encoding features select the existing auxiliary probes. They do
not silently change the backend's durable ObjectId representation, its index
container or its image format. `probe-policies` explicitly enables those targets;
requesting their features without that marker is a compile error.

Wasmtime's existing seven CC policy modules and its visibility build selection
remain in the Wasmtime crate. The retained-graph collector and storage adapters
retain their existing implementation boundaries; this package invents no second
collector or additional media implementation just to populate a feature list.

## Building a chosen implementation

The manifest is
[`experiments/transaction-components/policy-store/Cargo.toml`](../../experiments/transaction-components/policy-store/Cargo.toml).
Its own workspace and lockfile keep dependency resolution separate from the
enclosing Wasmtime workspace. It has no third-party dependencies.

Default: compile **Zero logging and indexed object finding only**.

```sh
cargo build --manifest-path experiments/transaction-components/policy-store/Cargo.toml
```

Undo with no object table:

```sh
cargo build --manifest-path experiments/transaction-components/policy-store/Cargo.toml \
  --no-default-features --features logging-undo,object-table-scan
```

Redo with an object table:

```sh
cargo build --manifest-path experiments/transaction-components/policy-store/Cargo.toml \
  --no-default-features --features logging-redo,object-table-indexed
```

An explicit comparison build includes all policies and auxiliary tests:

```sh
cargo test --manifest-path experiments/transaction-components/policy-store/Cargo.toml \
  --no-default-features --features comparison
```

The binary's `policies` command reports what is actually compiled. A specialized
build uses its compiled choices as CLI defaults. Runtime flags can only select
compiled implementations; they cannot enable an excluded module.

Exactly one policy per enabled component is required outside `comparison`.
Missing policies and conflicting features produce compile errors. To replace
default Zero with Undo, use `--no-default-features` rather than accidentally
combining both. `comparison` explicitly permits multiple implementations and
retains Off/On switching at host boundaries.

For a specialized auxiliary configuration:

```sh
cargo test --manifest-path experiments/transaction-components/policy-store/Cargo.toml \
  --no-default-features \
  --features logging-zero,object-table-indexed,probe-policies,naming-qualified,resolver-dense,encoding-delta
```

The package is independent of workspace membership, but Cargo still inherits
configuration from its invocation directory. This research checkout has local
Wasmtime dependency patches in an ancestor `.cargo/config.toml`. The verification
runner invokes Cargo outside that ancestry with an isolated Cargo home, avoiding
those irrelevant patches and keeping the one-package lockfile unchanged.

## Ownership of protocol behavior

The internal
[`LoggingPolicy`](../../experiments/transaction-components/policy-store/engine/logging/mod.rs)
contract covers transaction execution, image completeness/validation and repair.
Each policy module owns those implementations, including its persistence order
and rollback/replay behavior. The shared engine owns framing, file operations,
accepted-transaction accounting, E snapshots and the journal scanner. Static
enum dispatch selects only compiled implementations; no dynamic policy plugin
registry was added.

The record-mode enum still identifies all wire tags so an excluded mode can be
diagnosed. Keeping an identifying tag is not compiling its implementation.
Common transaction-zero bootstrap is handled explicitly and does not require
the Zero user-policy module. Redo-only and Undo-only stores therefore create and
reopen without compiling Zero.

Recovery checks all complete journal frames in its existing validation pass
before truncation or repair; no additional full-journal pass is required.
Any user transaction using an uncompiled logging scheme causes refusal, even if
it is already finished. No disabled recovery implementation is retained as a
fallback reader. Mixed histories require a build containing every recorded
scheme, normally `comparison`. Tests attach a partial tail to foreign histories
and verify refusal leaves both files byte-for-byte unchanged.

Indexed and scan policies live in separate modules. A shared streaming-selection
helper validates selected versions during index construction as well as scan
lookup. Thus an indexed build can use scan primitives without compiling the
scan **policy**, and a scan-only build compiles no indexed map implementation.
Registered IDs, source validation, quiescence and post-commit refresh obligations
are unchanged.

## Qualification

The frozen
[verification ledger](../../experiments/transaction-components/policy-store/feature-evidence/validation.json)
ties commands and inputs to outputs. The
[feature matrix](../../experiments/transaction-components/policy-store/feature_matrix.py)
checks:

- Default and comparison builds, all six logging/finder specializations, and all
  eight auxiliary naming/resolver/encoding combinations: **16 profiles**.
- Each profile's tests, optimized build, compiled-policy listing and fixed-recipe
  run. The comparison profile retains the full crash/recovery and switching suite.
- Compiler dependency files: selected policy source files are present; excluded
  policy files are absent. This checks source exclusion, not binary strings or
  just a configuration enum value.
- Ten invalid compile-time selections and eighteen unavailable CLI choices:
  **28 expected refusals**, with no files created for unavailable CLI choices.
- Eighteen foreign/mixed-history refusals, including partial tails, with no
  persistent mutation; six matching-history reopens succeed across finder builds.

The comparison configuration has 40 passing Rust tests across four harnesses,
plus two ignored subprocess entry points. The combined runner also repeats all
six CLI recipes/demos, the 18-row I/O comparison and all 32 expected TLA+ outcomes.
These test counts describe a configuration, not a sum of independent tests across
all repeated profile executions.

No new transaction protocol or GC algorithm was introduced, so this work makes
no new model-theorem claim. The existing finite models are regression checks;
module exclusion and unsupported-build admission are tested on compiled binaries.
An initial raw-rustc qualification attempt omitted `cfg(test)` from its explicit
check-cfg allowlist. The driver was corrected and the complete frozen run repeated;
the successful Cargo matrix did not require any policy change for that issue.

Historical evidence under `policy-store/evidence/` describes the pre-extraction
source at `b1823af6ed`. The new feature evidence belongs to this module layout.
The original `transaction` checkout and its pending edits remain separate.
