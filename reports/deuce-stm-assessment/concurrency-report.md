# Transactional Kotlin concurrency results and fixes

## Result

**The concurrency matrix is green.** All 32 Kotlin scenario/collector/build
combinations pass. Each static-update case completes all 40,000 commits and
verifies all ten scalar/array/reference fields. Each parallel-abort case
completes exactly 90 commits and 10 explicit aborts. Retained aliases are checked
after GC in every scenario. Each Cargo matrix invocation reports **6 passed,
0 failed**.

| Check | Workload per run | Across four configurations and two collectors |
| --- | --- | --- |
| Kotlin root handoff | Bootstrap Store dropped; one worker, one increment | 8 passes |
| Kotlin forced conflict | Two workers read the same counter; reject and retry a conflict | 8 passes |
| Deuce ParallelAbortTest adaptation | Ten workers, ten operations each; final count 90 | 8 passes |
| Deuce StaticUpdate adaptation | Four workers, 10,000 increments each; all ten fields checked | 8 passes |
| Native shared-root control | Two workers, forced conflict, count 2 and aliases after GC | 8 passes |
| Native initializer/cold-child regression | Handoff and conflict; nested initializer children, a cycle and shared aliases after GC | 16 passes |
| Native commit-order regression | Four workers, 1,000 increments each; counters in two records agree after GC | 8 passes |

Configurations are default/development, default/production, MVCC/development,
and MVCC/production, each with Copying and DeferredReferenceCounting GC. Rust
hosts use release builds. Native fixtures are unchanged between Kotlin build
modes; their mode repetitions are repeated controls, not distinct guest builds.

Across the Kotlin matrix, 320,000 static updates, 720 capped-counter commits,
16 forced-conflict commits and eight handoff commits complete: **320,744 commits
and 80 intentional aborts**. Conflicts are retried, not counted as commits.
Every multi-worker case records all workers at its first-read rendezvous and
overlapping guest calls equal to its worker count.

The two original parallel methods now have passing ledger rows. The full Deuce
port remains **not all green**: static inheritance, bounds exception behavior,
the randomized index timeout and unsupported/partial contracts remain separately
accounted for in [report.md](report.md). There are **60 passing source methods
out of 83**, not 83 passing methods.

## Runtime defects and fixes

1. **Initializer children were not published.** Native objects allocated before
   a transaction could be persistent locally without having shared directory
   records. Reachable initializer graphs were enrolled only with checked-module
   layouts, so the unchecked shared Kotlin path published roots pointing to
   unpublished runtime metadata. Enrollment now applies to shared storage
   regardless of checked-module setup. The existing visited set and promotion
   map preserve cycles and aliases.
2. **Cold child references could not acquire local handles.** A valid shared
   object ID need not already have a slot in the reading Store. Promotion
   inspection and reference-handle creation now refresh the shared directory
   before requiring that slot. IDs without a directory record still fail; the
   fix does not turn dangling references into objects or grant permissions.
3. **Single-version commit released ownership before installing records.**
   Another worker could certify a new version while observing the previous
   payload. A diagnostic run observed numeric counters
   `[399, 400, 400, 400, 400, 400]` after 400 successful operations.
   Records are now installed after the durable commit LP but before version
   completion and ownership release, under the existing certification mechanism.
   Post-LP cleanup remains committed cleanup, not an abort of the durable decision.
4. **Shared MVCC globals contained Store-local handles.** Different Stores can
   use the same handle word for different objects. MVCC versions of transactional
   object globals now carry the promoted persistent `ObjectId`, including the
   predecessor value. Read and physical-install boundaries bind that ID to a
   handle in the receiving Store. Scalars/null retain their representation.
   A unit regression checks that the promoted ID, not the volatile source or
   raw handle, enters shared visibility.

The native initializer regression reproduced the dead-slot error before its fix.
Additional native regressions exposed the MVCC collision after the initial
Kotlin matrix became green; those now pass too. Original failing Kotlin records
and the ledger are preserved in `concurrency-before/`. Their artifact paths
describe that historical run; current rebuilt guest bytes are not historical
artifacts.

No permission rule, denied-type policy, assertion, worker count or workload loop
was weakened. No stack-frame rewriting or host lock around entire transactions
was added. The Kotlin fixture adds per-field diagnostic readout on invariant
failure without changing the original Boolean assertions.

## Worker model and limits

A bootstrap Store initializes annotated roots and is dropped. Each OS worker
constructs its own Store on that worker thread, adopting one explicit shared
file-backed transaction authority. A test-only helper rebinds committed root IDs
before Kotlin startup. Foreign Store-local GC pointers are not copied.

Setup is serialized; transaction execution is not. A cancellable rendezvous
makes all workers read shared state before writing. Conflicts have bounded
backoff/retries; a host callback marks intentional aborts, which end the logical
operation without retry. Other traps are terminal. Errors cancel waiting workers,
all threads are joined, and epoch interruption bounds guest execution.
Final values and aliases are verified after completion and GC.

The fixture shares one identical module, instance topology and Engine. Root
binding is quiescent setup, not arbitrary module topology or concurrent root
replacement. The helper remains `_internal`, not a supported public embedding
API; public checked storage APIs still require exclusive file access.

Deuce static fields are adapted to persistent Kotlin objects; JVM-agent retry
instrumentation is replaced by explicit harness handling. The abort-intent flag
is diagnostic and nontransactional, not proof of rollback for host side effects.
These tests do not certify arbitrary ordinary-GC references, function/extern
globals or transactional tables between Stores, concurrent root replacement,
process restart, every identity route or the entire WebAssembly proposal.
This is correctness testing, not a scalability benchmark.

## Validation

| Test group | Default | MVCC |
| --- | ---: | ---: |
| Core transaction unit tests (`runtime::transaction::tests`) | 599 passed | 686 passed |
| Call frames, lifetime stress, meeting contracts, reference boundaries and checked reopen | 31 passed | 31 passed |
| Kotlin toolset with configured Gradle and actual guest builds | 14 passed | 14 passed |
| Full concurrency target, per Kotlin build mode | 6 passed | 6 passed |

The full `wasmtime-transaction-tools` package additionally passes **147 tests**,
including **83 Kotlin rewrite tests**. The main serial matrix was rerun with
the final code in all four configurations: each records 288 passes and the same
six known static-inheritance assertion failures across 294 calls. Earlier
bounds/index probes and the Java baseline were not rerun in this follow-up.

The three native concurrency tests additionally pass five repetitions per
profile: ten invocations and **30 test passes**, including 80,000 further
multi-record stress commits. These repetitions are separate from the matrix
counts and the original-source method ledger.

Rust formatting, shell syntax, ledger uniqueness/workload checks and whitespace
checks pass. The upstream Deuce checkout remains unmodified. Raw Kotlin results
are in `results-concurrency-{default,mvcc}-{development,production}.json`;
matching `concurrency-*.log` files include native controls. Runtime, integration
and toolset logs use `concurrency-runtime-unit-*`, `concurrency-integration-*`
and `concurrency-kotlin-toolset-*`. Ledger hashes cover only the evidence used,
not obsolete diagnostic smoke runs.

## Reproduction

Use the configured Kotlin JDK and Gradle (local assessment uses JDK 25 and
Gradle 9.5.1) to build both guest modes:

```sh
gradle -p examples/transaction-kotlin --offline --no-daemon \
  :concurrency-test:compileDevelopmentExecutableKotlinWasmWasi \
  :concurrency-test:compileProductionExecutableKotlinWasmWasi
```

Run development/default with both collectors:

```sh
TWASM_DEUCE_CONCURRENCY_WASM="$PWD/examples/transaction-kotlin/concurrency-test/build/compileSync/wasmWasi/main/developmentExecutable/kotlin/transaction-kotlin-concurrency-test.wasm" \
TWASM_DEUCE_RESULTS="$PWD/reports/deuce-stm-assessment/results-concurrency-default-development.json" \
TWASM_DEUCE_CONCURRENCY_ROUNDS=10000 \
cargo test --offline --release --features transaction \
  --test transaction_deuce_concurrency -- --include-ignored --nocapture
```

Use `transaction,transaction-mvcc` for MVCC and `productionExecutable` for
optimized Kotlin. All four commands now exit successfully. The Kotlin test is
ignored by default because it needs built guest artifacts; five native/host
tests run without them. Reduced rounds are diagnostic, not accepted by the ledger
as source workload coverage.

`run_matrix.sh` includes full concurrency and main-serial matrices. It was
syntax-checked; its Cargo commands were run directly. The complete assessment
wrapper still exits nonzero for unrelated known failures and unsupported contracts.
