# Standalone Kotlin extraction verification

Checkpoint: 2026-10-15. This verifies source-package independence, preserves
the existing transactional Kotlin behavior, and executes actual restricted
Kotlin output on the unmodified OCaml interpreter. It does not claim arbitrary
Kotlin or durable `pglobal` compatibility with that interpreter.

## Extraction boundary

- Canonical Kotlin metadata, inspection, rewriting, and CLI modules moved here.
- Canonical SDK and annotated-global frontend moved here. The Wasmtime example
  build reuses these sources instead of maintaining another copy.
- The original tool crate keeps its public modules and binary entry point
  through source forwarding. Its Kotlin regression tests include the canonical
  tests from this package.
- The rewriter implementation itself is byte-identical to the pre-extraction
  file: SHA-256 `7cb1e5d262b59ec99ce5b8182f608cd7edd5f94f3a386bf96ae6ca8e2404d711`.
- Five patched Wasm tooling crates are local snapshots. Their licenses and
  provenance are included; no sibling workspace is used in the detached build.

## Executed checks

Counts below are scoped checks, not a sum of unique tests. Several regression
cases deliberately run through both standalone and compatibility entry points.

| Check | Result |
| --- | --- |
| Clean detached Cargo suite | 124 pass: 8 CLI, 19 metadata, 83 rewriting, 3 shape, 11 reference-profile tests; 3 external tests ignored by default |
| Detached reference integrations explicitly enabled | 3 pass: shared fixture, bounded entropy/rollback, actual compiled Kotlin |
| Package creation tests | 2 pass; repeatable archive, cache exclusion, unused-parent-patch removal, symlink exclusion |
| Extracted Kotlin frontend tests | 8 pass |
| Existing Wasmtime tool crate tests | 147 pass, including Rust-tool regressions |
| Kotlin integration suite including identical reference artifacts | 17 pass in each default and MVCC profile, with both WasmGC collectors inside the identical-binary test; the separate packaged persistent-artifact test is filtered |
| Default Wasmtime tmemory regression filter | 277 pass, 5 explicitly ignored, 965 unrelated tests filtered |
| MVCC Wasmtime tmemory regression filter | 284 pass, 5 explicitly ignored, 1097 unrelated tests filtered |
| Standalone contracts, default runtime | 2 pass, with the ignored artifact-dependent recovery test explicitly enabled |
| Standalone contracts, MVCC runtime | 2 pass, with the same artifact-dependent recovery test explicitly enabled |
| Detached Kotlin bank build | All source/frontend/SDK/compiler tasks complete successfully |
| Detached installation | `cargo install --path . --locked --offline --bin twasm-kotlin` succeeds |
| Wrapper-based build | Installed CLI uses bundled checksum-pinned wrapper and builds successfully |
| Persistent Kotlin artifact requested for reference target | Rejected, never downgraded to volatile roots |
| Detached reference Kotlin build/install/run | Fresh local Cargo target, locked offline install, bundled Gradle wrapper build, actual OCaml execution all pass |
| Formatting and tracked patch whitespace | Pass |

The ordinary Cargo suite explicitly ignores the three external reference
integrations. They were then run separately with `TWASM_REFERENCE_INTERPRETER`
and actual compiler-artifact paths set. The Wasmtime identical-binary test is
also explicitly enabled using the detached compiler's program and saved host.
The separate persistent packaged-artifact case was enabled in both runtime
profiles at the extraction checkpoint (the two standalone-contract rows).

The detached source archive was extracted outside both research checkouts.
The final Rust suite used a fresh explicit `CARGO_TARGET_DIR` to avoid a shared
machine-wide target directory reusing stale timestamp-based artifacts.
The bank was compiled from an independent extracted tree, not by following
links into the original examples. Runtime tests consume that compiled artifact.

The same 368-byte shared-subset binary was executed in OCaml and in both
Wasmtime profiles. Its SHA-256 is
`24127b46d49a1475358141a3f5062044128517988442f487deb12429fd93bc69`.
Both `run` and `abortAndRead` return 123. This fixture is compiler-shaped Wasm,
not a complete Kotlin executable or a durable-root test.

## Persistent Kotlin execution

The bundled Kotlin bank compiles to a module with one persistent root. Its
rewrite report selects 937 GC types, lowers 20 functions, and rewrites 3,641
object operations. Those counts include Kotlin's runtime representation under
`allModuleGcTypes`; they are not counts of durable objects.

The Wasmtime embedding test creates checked storage, instantiates the module,
and runs `_start`. Across three fresh Engines/Stores it verifies balances
1000 -> 900 -> 800, committed withdrawals, aborted replacement of the root with
`Account(999)`, aliases surviving GC, and stable recovered root identities.

Checked storage keeps its existing limitations: exact module bytes, supported
object roots, and one module instance per Store. This extraction adds neither
schema migration nor power-loss certification.

## Actual Kotlin reference profile

The actual OCaml checkout used is
`9a1151b41b21187f11feb4fbc561175f9ea751e0`. The executable already in that
checkout was stale (2024). The new checks use a fresh dune build from a clean
archive of this commit, with OCaml 5.4 and dune 3.20.2. No interpreter source
is modified.

`kotlin/reference-bank` is real Kotlin 2.4.0 compiler output with two explicitly
volatile `@TxnGlobal` bindings, not the shared hand-written fixture. The
reference build selects traps instead of Kotlin exception handling. A separate
adapter converts compiler globals/functions/scratch memory/data into a closed
transactional profile, remaps merged global and data namespaces, and preserves
the distinction between ordinary external references and transactional identity
operations. Persistent roots are rejected, never silently made volatile.

The generated `__twasm_initialize` is explicitly called after instantiation.
Public Kotlin entrypoints must already be `@TxnFunc`; ordinary status wrappers
catch transaction failure at the host boundary, returning 1 on commit or 0 on
abort without inventing successful return values. Nested reference transactions
are flattened: this is not independent nested rollback or Kotlin try/catch.

The pure-Wasm bounded entropy host shares transactional memory with the
program, copies real OS entropy, and exposes evidence that randomness was used.
Separate interpreter assertions test EFAULT, unsigned pointer bounds, pool
exhaustion/EAGAIN, exact byte delivery, and rollback of both bytes and cursor.
It is not a general WASI implementation or a production randomness service.

The bank assertion script checks initialization, 1000 -> 900 -> 850, scalar
transaction results, zero-code root replacement abort, nonzero field-write
abort, identity, runtime string conversion/constant data, and random-byte
consumption and successful status-wrapper return. There are 15 `assert_return`
checks plus `_start` invocation.

The detached build selects 940 GC types, lowers 28 functions and 3,639 object
operations, and has two volatile roots and zero persistent globals. These are
compiler representation counts, not counts of persistent objects. Its program
SHA-256 is `60dc68ebfba06e387b57cc30c163fc40d9b26de6a340931d952b742565628877`.
The saved replay host SHA-256 is
`f24724f54e4c6704262d4a226c994b440db0109f26145f975bbdabd9d9594ae8`;
new runs intentionally generate different host bytes from fresh OS entropy.

The same program and saved entropy-host binaries are consumed by the Wasmtime
embedding test with both Copying and DeferredReferenceCounting collectors,
including an explicit GC between operations. The Wasmtime path registers an
explicit module namespace for Kotlin's static function-reference identities.

This uncovered a single-version Wasmtime `tmemory.grow` bug: accesses used
committed rather than transaction-visible bounds, and bulk writes were applied
before staged growth. The fix supplies zero snapshots for new pages, retains
version registration before copying existing bytes, and applies committed
growth before granule writeback. A focused regression exercises shared imported
memory, zero-initialization, staged write readback, committed bytes, abort
rollback, and out-of-bounds rollback. This is a runtime fix, not an entropy-host
workaround that preallocates memory.

Full persistent Kotlin remains Wasmtime-only. OCaml still lacks `pglobal`,
exception tags/instructions, and general WASI. The reference profile rejects
unsupported host/state/table arrangements and requires actual decoder checks.
Execution tests, not decoder-only results, establish the support described here.

## Environment and evidence

Executed on Linux with Rust 1.100.0-nightly, JDK 25.0.4.1, Gradle 9.5.1, and
Kotlin 2.4.0. The manifest's Rust 1.96 minimum is declared, not separately
verified with that exact compiler. A full JDK was provisioned under `/tmp` for
the build; a Java runtime without `javac` is insufficient.

Local evidence logs are outside the source distribution:

- `/tmp/standalone-kotlin-final-tests.log`
- `/tmp/standalone-kotlin-final-reference.log`
- `/tmp/standalone-kotlin-detached-build.log`
- `/tmp/standalone-kotlin-install.log`
- `/tmp/standalone-kotlin-wrapper-build.log`
- `/tmp/standalone-kotlin-frontend.log`
- `/tmp/standalone-kotlin-legacy-final.log`
- `/tmp/standalone-kotlin-full-wasmtime.log`
- `/tmp/standalone-kotlin-identical-default.log`
- `/tmp/standalone-kotlin-identical-mvcc.log`
- `/tmp/standalone-kotlin-detached-compatibility.json`
- `/tmp/reference-kotlin-build.log`
- `/tmp/reference-kotlin-build.json`
- `/tmp/reference-kotlin-run.log`
- `/tmp/reference-profile-external.log`
- `/tmp/reference-profile-tests.log`
- `/tmp/reference-kotlin-integration.log`
- `/tmp/reference-kotlin-wasmtime.log`
- `/tmp/reference-kotlin-mvcc.log`
- `/tmp/reference-kotlin-memory-regressions.log`
- `/tmp/reference-kotlin-memory-mvcc.log`
- `/tmp/reference-kotlin-legacy-final.log`
- `/tmp/reference-kotlin-detached-tests.log`
- `/tmp/reference-kotlin-detached-install.log`
- `/tmp/reference-kotlin-detached-build.json`
- `/tmp/reference-kotlin-detached-run.log`
- `/tmp/reference-kotlin-detached-external.log`
- `/tmp/reference-kotlin-wasmtime-final.log`
- `/tmp/reference-kotlin-mvcc-final.log`

Caches and raw logs are not distributed. The source archive includes all
reproduction inputs, the lockfile, the Gradle wrapper, and package tests.
