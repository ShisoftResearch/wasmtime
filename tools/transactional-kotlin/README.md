# Standalone transactional Kotlin toolchain

This source package builds Kotlin/Wasm applications and rewrites them into
experimental transactional WebAssembly. It contains the Kotlin SDK, annotated
global frontend, Rust rewriter, a persistent bank example, regression tests,
and snapshots of the patched Wasm parser, encoder, printer, and text parser.
No Wasmtime checkout or sibling `wasm-tools-transaction` checkout is needed to
build an extracted package. This is a source distribution, not a bundle of
Rust, Java, Gradle, Maven dependencies, or a runtime.

## Current runtime support

| Output | Our transaction-enabled Wasmtime | Unmodified simple-transactions OCaml interpreter |
| --- | --- | --- |
| Full Kotlin/Wasm bank with `pglobal` | Commit, abort, identity, and checked recovery are tested | Not supported |
| Actual Kotlin bank, restricted reference profile with `tglobal` | Same program and host binaries tested | Commit, abort, identity, and randomness tested |
| Shared transactional subset fixture with `tglobal` | Commit and abort are tested | Actual binary validation and execution are tested |

The reference interpreter at commit
`9a1151b41b21187f11feb4fbc561175f9ea751e0` has no `pglobal`, exception tags,
Kotlin exception instructions, or WASI host module. The explicit reference
profile below works around those gaps for a restricted, **non-durable** Kotlin
program. It never replaces a persistent root with a volatile root to obtain a
passing result. Durable Kotlin output remains Wasmtime-only.

The shared-subset fixture is a small hand-written compiler-shaped Wasm input,
not a claim that a complete Kotlin executable runs on OCaml. Decoding a module
with `check` does not execute it or certify persistence, host bindings, or all
runtime behavior. The separate reference integration test executes its commit
and abort assertions.

## Requirements

- Rust 1.96 or newer, including Cargo.
- A full JDK, not only a Java runtime. JDK 25 is the tested configuration.
- Internet access for the first Cargo/Gradle/Maven dependency resolution,
  or populated caches for offline builds.
- Our modified Wasmtime for running persistent output. Runtimes are separate
  from this compiler package.

Kotlin 2.4.0 and the Gradle 9.5.1 wrapper are pinned. The wrapper verifies its
distribution against a pinned SHA-256 checksum. Set `JAVA_HOME` to a full JDK.
The Rust `Cargo.lock` pins registry dependencies; the patched Wasm crates are
local to this package rather than resolved from sibling paths.

## Build and use

From this directory, or from an extracted archive:

```sh
cargo install --path . --locked --bin twasm-kotlin
twasm-kotlin --help

twasm-kotlin build kotlin \
  --module bank \
  --output dist/bank.txn.wasm \
  --wat dist/bank.txn.wat \
  --report dist/bank.build.json
```

Cargo installs the binary into its configured installation directory, normally
`~/.cargo/bin`; ensure that directory is on `PATH`.

The `build` command runs the project's Gradle wrapper, prepares annotated global
bindings, compiles Kotlin/Wasm, reads the generated sidecar, rewrites the module,
validates the result, and checks the chosen target before writing the Wasm.
Gradle output goes to stderr; the build summary is JSON on stdout. Use
`--gradle /path/to/gradle` for an existing installation and `--offline` for
Gradle dependency resolution from a populated cache. Use
`--mode production` for the production executable instead of development.

The `.txn.wasm` extension is descriptive; the file is a normal Wasm binary
containing experimental instruction and type extensions.

For a persistent host, enable WasmGC, function references, tail calls, and
`retain_wasm_bytecode(true)`, link WASI preview 1, and call
`Store::create_transaction_storage` or `Store::open_transaction_storage` before
instantiation. Run the Kotlin `_start` export after instantiation. Exact module
bytes are required for checked recovery. Do not run this file in Node or an
ordinary upstream Wasmtime and expect transaction support.

## Your application

Start with `kotlin/bank`. Replace its source and update
`kotlin/bank/twasm.kotlin.json` with the class layouts and `@TxnFunc` helper
names. The example reads a balance, withdraws an amount, returns the new balance,
and checks that an aborted root replacement preserves both identity and value.

The frontend automatically generates annotated-global bindings in
`bank/build/txnGlobals/twasm.kotlin.json`. Do not hand-write the `globals` list.
Class and function metadata is still partly manual: annotations alone do not
produce all metadata. Reusable Gradle-plugin publication, automatic layout
metadata generation, and an `init` command are future usability work.

The example's `allModuleGcTypes` policy also captures Kotlin runtime objects
needed by the selected representation. That does not make every captured
object durable: persistence follows reachability from committed `pglobal`
roots, not membership in the captured type set.

The build driver currently expects the same single-subproject `wasmWasi`
executable layout as the bundled template. It rejects missing or ambiguous
artifacts rather than selecting an arbitrary `.wasm` file. Nested transactions,
exception handling inside a transaction, and returns bypassing transaction
completion retain the rewriter's existing restrictions.

## Actual Kotlin on the OCaml interpreter

Build the interpreter from its pinned source, not an old executable left in
the checkout. We found an existing 2024 executable incompatible with the source
at the commit above. With OCaml and dune installed:

```sh
dune build --root /path/to/wasm-persistence/interpreter wasm.exe
export REFERENCE=/path/to/wasm-persistence/interpreter/_build/default/wasm.exe

twasm-kotlin build kotlin --module reference-bank \
  --target simple-transactions --interpreter "$REFERENCE" \
  --output dist/reference-bank.wasm --report dist/reference-bank.json

twasm-kotlin run-reference dist/reference-bank.wasm \
  --interpreter "$REFERENCE" \
  --script kotlin/reference-bank/assertions.wast \
  --host-output dist/reference-host.wasm
```

This compiles real Kotlin, not the hand-written shared fixture. The assertions
check 1000 -> 900 -> 850, scalar transaction results, zero-code and nonzero-code
abort rollback, root identity, and actual consumption of random bytes.
The JSON `executed: true` result means the interpreter ran every assertion;
`check` alone only decodes the binary.

The profile has an explicit, narrower contract:

- Use `@TxnGlobal` for volatile roots. `@TxnPersistent`/`pglobal` is rejected.
- Exported user entrypoints must already be `@TxnFunc` and listed in metadata.
  They run atomically. Put explicit `transaction { ... }` blocks in helpers;
  nested blocks do not provide independent nested rollback.
- The build passes `-PtwasmTarget=simple-transactions`; `reference-bank` uses it
  to enable Kotlin's `-Xwasm-use-traps-instead-of-exceptions`. Applications using
  another Gradle module must opt into that compiler option themselves. This is
  **not** Kotlin `try`/`catch` support: Kotlin exceptions become traps.
- The adapter converts compiler runtime globals, internal functions, scratch
  memory, and passive data to transactional entities. It currently requires
  table-free output, at most one linear memory, and no imported mutable state.
  Unsupported output fails validation rather than being advertised as working.
- Initialization is deferred to the exported `__twasm_initialize`, called once
  via `tinvoke` after instantiation and before `_start`. `run-reference` does this
  automatically. Do not call it again on an initialized instance.
- Direct exports are transactional and use WAST `tinvoke`. Generated ordinary
  `__twasm_try_<export>` wrappers use `invoke` and return **1 on commit, 0 on
  transactional failure**, including abort code 0. They discard successful
  values; direct exports retain their original return types. Traps are not
  converted into successful values or into transactional abort statuses.
- A pure-Wasm `twasm.reference.host` supplies shared transactional scratch
  memory and `random_get` from a bounded pool of real OS entropy. It validates
  unsigned memory bounds, returns EFAULT (21) or EAGAIN (6) on failure, and
  transactionally advances its cursor only on success. The default pool is
  64 KiB. Exhaustion requires a fresh harness/host; this is not a full WASI
  implementation or a production cryptographic randomness service. Aborts
  roll consumption back, so retries may receive the same bytes.

`--host-output` saves the exact entropy-bearing host binary for replay and
same-binary testing. Treat it as test data, not a secret randomness source.
On Wasmtime, link that host under `twasm.reference.host`, enable WasmGC/function
references/tail calls, and instantiate the program with an explicit
`TransactionModuleNamespace` (for example its fingerprint) so Kotlin's static
function references have registered identities. No persistent storage is
required for this volatile profile. Both engines run the same binaries without
modifying the OCaml interpreter's source.

## Lower-level commands

```sh
twasm-kotlin inspect --metadata generated/twasm.kotlin.json --wasm input.wasm
twasm-kotlin rewrite input.wasm --metadata generated/twasm.kotlin.json \
  --output output.txn.wasm --report rewrite.json
twasm-kotlin print output.txn.wasm --output output.wat
twasm-kotlin check output.txn.wasm --target wasmtime
twasm-kotlin check output.txn.wasm --target simple-transactions \
  --interpreter "$REFERENCE"
```

These examples assume the binary is on `PATH`. `rewrite --report` preserves
the original rewrite-report schema. `build --report` additionally includes
artifact paths and target-check results. A failed target check leaves any
existing output Wasm unchanged. A Wasmtime target check uses the packaged Wasm
validator, not an independently invoked runtime.

## Verification

```sh
cargo test --locked -p twasm-kotlin

TWASM_REFERENCE_INTERPRETER="$REFERENCE" \
  TWASM_SHARED_OUTPUT=/tmp/shared-subset.wasm \
  cargo test --locked -p twasm-kotlin --test reference -- --ignored

TWASM_REFERENCE_INTERPRETER="$REFERENCE" \
TWASM_REFERENCE_KOTLIN_WASM=kotlin/reference-bank/build/compileSync/wasmWasi/main/developmentExecutable/kotlin/transactional-kotlin-reference-bank.wasm \
TWASM_REFERENCE_KOTLIN_METADATA=kotlin/reference-bank/build/txnGlobals/twasm.kotlin.json \
TWASM_REFERENCE_OUTPUT=/tmp/reference-bank.wasm \
  cargo test --locked -p twasm-kotlin --test reference_kotlin -- --ignored

./kotlin/gradlew -p kotlin/buildSrc test
python3 scripts/test_package.py
```

The normal Rust suite includes the extracted metadata, rewriting, and shape
regressions plus CLI tests. The reference test is explicitly ignored by default
because the interpreter is not bundled; invoking it without its environment
variable fails rather than silently skipping.

Wasmtime embedding checks remain in the Wasmtime repository's
`tests/transaction_kotlin_toolset.rs`. They include
`kotlin_standalone_shared_subset_matches_reference_contract` and the explicit
artifact-dependent test `kotlin_standalone_package_recovers_persistent_bank`.
Set `TWASM_STANDALONE_SHARED_WASM=/tmp/shared-subset.wasm` in the Wasmtime
test run to execute the exact bytes produced and executed by the reference
test, rather than regenerating the same fixture with the compatibility shim.
To run the latter in that checkout, point `TWASM_STANDALONE_KOTLIN_WASM` at the
output from this package and pass `--ignored` to Cargo's test runner. It checks
three fresh Stores/Engines, balances 1000 -> 900 -> 800, abort rollback, GC, and
stable recovered root identities.

## Source distribution

```sh
python3 scripts/package.py --output dist/transactional-kotlin-0.1.0.tar.gz
```

The archive includes source, licenses, lockfile, wrapper, SDK, frontend, example,
and tests. Build outputs and caches are excluded. Copy it to another directory,
extract it, and use the commands above without either research checkout.
Archive entries are sorted and timestamps normalized for repeatable packaging.
Local parent-workspace `patch.unused` lockfile entries are removed from the
archive, without changing any resolved dependency. When working inside the
Wasmtime tree, use an extracted archive for the independent `--locked` release
check: Cargo otherwise inherits any parent `.cargo/config.toml` overrides.

This package remains in-tree for now. The old Wasmtime tool crate forwards to
these source modules so the two entry points do not acquire separate rewriters.
Vendor provenance and license details are in `vendor/PROVENANCE.md`.

## Remaining limits

General Kotlin exception handling, additional host imports, tables, and durable
roots on OCaml remain unsupported. The reference profile is intentionally
separate from the persistent Wasmtime profile; it does not emulate persistence
with volatile globals. See `VERIFICATION.md` for executed checks and scope.
