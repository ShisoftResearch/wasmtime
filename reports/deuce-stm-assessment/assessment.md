# DeuceSTM port assessment for transactional Kotlin

The useful port is Deuce's application workloads and observable transaction tests,
not its JVM bytecode agent or its STM implementation. **The complete-suite follow-up
is not all green.** See [the current report](report.md) and [complete ledger](ledger.md)
for the expanded execution results, original Java baseline, failures, and unsupported
contracts. The 25-export results below describe an earlier green snapshot only.

Assessment date: October 7, 2026. Deuce source revision:
`02736869b9c159869b4946cdf3bbefbf9dca7970`. Target: the current modified research
workspace, based on Wasmtime revision `aec3e5725f6027ac50db5c0064ee7363e45980f9`.
Results depend on these local transactional-runtime and Kotlin-toolchain changes,
not upstream Wasmtime alone.

## What all tests means

Deuce combines an ASM Java instrumentation agent, several STM algorithms, JUnit
tests, and application benchmarks. The Kotlin frontend and native transaction
runtime replace the first two components; translating them would duplicate our
existing infrastructure. See the [upstream repository](https://github.com/DeuceSTM/DeuceSTM).

The source inventory in [inventory.json](inventory.json) contains:

| Inventory | Count |
| --- | ---: |
| Java files under `src/test`, including benchmarks and helpers | 326 |
| JUnit `TestCase` subclasses under `org/deuce/utest` | 30 |
| Declared public `test...()` methods in those subclasses | 76 |
| Additional JUnit4 STMBench7 IndexTest methods | 7 |
| Total inventoried JUnit methods | 83 |
| Classes selected by Ant's filename rule and unconditional exclusions | 20 |
| Declared methods in those selected classes | 58 |

These are lexical source counts, not executed test results. Ant selects
`**/*Test.class`, excludes `StaticFieldInheritanceTest`, and varies additional
exclusions by STM backend. Ten source test classes containing eighteen methods
are outside that base selection. Benchmarks and their correctness drivers require
separate inventory; 326 source files does not mean 326 tests.

The `Tests` target runs the selected group under NOrec, TL2, TL2CM, and LSA.
Its additional global-mode invocation excludes `org/deuce/**` from the same
selection. The default `ant` invocation builds the agent; the repository's Travis
configuration invokes that default rather than `ant Tests`.
See [build.xml](https://github.com/DeuceSTM/DeuceSTM/blob/02736869b9c159869b4946cdf3bbefbf9dca7970/build.xml)
and [.travis.yml](https://github.com/DeuceSTM/DeuceSTM/blob/02736869b9c159869b4946cdf3bbefbf9dca7970/.travis.yml).

The follow-up runs all 31 inventoried classes on Temurin JDK 8 with downloaded Ant
1.10.15, including classes excluded by the original filename/backend selections.
All four Java STM backends were attempted. See the current report for assertion
failures and bounded TL2CM hangs; an Ant build-success message is not a test pass.

## Portability by feature

| Source area | Kotlin disposition | Remaining condition |
| --- | --- | --- |
| Serial field reads and writes | Object cases pass | Remaining source variants still need explicit mappings |
| Bank transfer | Field-based and interface/subclass dispatch cases pass | Larger application behavior and concurrent transfers remain |
| Linked-list IntSet | Serial operations, ordering, model, and rollback cases pass | Reserved sentinel-key behavior and concurrent invariants remain |
| Static fields and initialization | Ordinary-global object wrappers pass | Direct JVM static-field representation is deliberately adapted; durability is separate |
| Arrays and strings | Int/Long/Double, object, and string updates/rollback pass | Bounds exceptions, nested BooleanArray, and wider source variants remain |
| Enums, inheritance, private inner classes | Actual Kotlin layouts and selected dispatch paths pass | This does not establish every source layout or JVM representation |
| Retry and abort tests | Partial only | Distinguish retryable conflict from explicit abort and implement a bounded policy |
| Ordinary exceptions inside atomic methods | Contract mismatch | Decide and implement the supported exception behavior before porting these assertions |
| Unsafe and irrevocable execution | Outside the current Kotlin contract | Do not silently substitute normal transactional helpers |
| Parallel update and abort tests | Require a new execution harness | Genuine workers, shared transactional state, synchronization, and retries |
| Agent reflection and JVM field offsets | Not literal Wasm tests | Replace with separately labelled frontend/instrumentation tests |
| BloomFilter and IgnoreTree utility tests | Independently portable algorithms | Their success would not establish transaction correctness |
| JSTAMP and STMBENCH7 | Later workload ports | Collections, file inputs, threading, interfaces, and original correctness checks |

Deuce's volatile STM does not imply durability. The pilot uses no persistent root
and no file-backed storage. `@TxnClass` supplies transactional object layouts;
root reachability determines durable publication in our system. Adding
`@TxnPersistent` everywhere would change the application contract rather than merely
translate its syntax. Kotlin scalar globals currently need object wrapping for
the typed-root frontend.

### Retry and exception differences

Deuce's generated atomic wrapper retries transaction failures up to its configured
bound. A user `AbortTransactionException` rolls back and escapes without retry.
Other application exceptions follow a different path: the wrapper attempts to
commit, then rethrows after a successful commit. This is not a universal
rollback-on-exception contract.
See [AtomicMethod.java](https://github.com/DeuceSTM/DeuceSTM/blob/02736869b9c159869b4946cdf3bbefbf9dca7970/src/java/org/deuce/transform/asm/method/AtomicMethod.java).

For example, `AbortTest` expects five rolled-back retry attempts with five
nontransactional counter increments, followed by one explicit-abort attempt that
raises the counter to six. Preserving only the rolled-back field value does not
port this test.
See [AbortTest.java](https://github.com/DeuceSTM/DeuceSTM/blob/02736869b9c159869b4946cdf3bbefbf9dca7970/src/test/org/deuce/utest/basic/AbortTest.java).

Our [Kotlin transaction implementation](../../examples/transaction-kotlin/sdk/src/wasmWasiMain/kotlin/twasm/TransactionMarkers.kt)
performs one attempt. Its end marker reports a Boolean, and
`TransactionAbortedException` does not expose a retry reason. Catching that
exception and always retrying would incorrectly retry explicit aborts. The
[rewriter](../../crates/transaction-tools/src/kotlin/rewrite.rs) also rejects
nested source transaction blocks and unsupported exception handling/throw paths
inside transactions. Joined `@TxnFunc` helpers are not independent nested
transactions.

### Unsafe execution and concurrency differences

Deuce's `@Unsafe` suspends the transaction for a method. Its tests require some
effects to survive rollback and an atomic method called from unsafe execution to
run independently. `@Irrevocable` and native-call handling introduce additional
exclusion guarantees. These are not equivalents of `@TxnFunc` or ordinary calls.
See [UnsafewTest.java](https://github.com/DeuceSTM/DeuceSTM/blob/02736869b9c159869b4946cdf3bbefbf9dca7970/src/test/org/deuce/utest/basic/UnsafewTest.java)
and [IrrevocableContextTest.java](https://github.com/DeuceSTM/DeuceSTM/blob/02736869b9c159869b4946cdf3bbefbf9dca7970/src/test/org/deuce/utest/basic/IrrevocableContextTest.java).
Do not introduce off-proposal Wasm features just to label these tests passed.

`ParallelAbortTest` uses ten real Java threads, interleaves reads and writes with
sleep, and expects a final count of ninety plus ten explicit aborts. A sequential
Kotlin loop would remove the condition under test.
See [ParallelAbortTest.java](https://github.com/DeuceSTM/DeuceSTM/blob/02736869b9c159869b4946cdf3bbefbf9dca7970/src/test/org/deuce/utest/parallel/ParallelAbortTest.java).
Our runtime has concurrency tests, but that does not supply a Kotlin guest-worker
harness. The port must establish shared storage and object/type identities across
workers without sharing raw Store-bound handles.

### JVM tests that need replacement

`AgentTest` checks reflective access to methods and constructors with injected
`Context` parameters. `AddressUtilTest` asserts literal JVM field offsets such as
8, 12, and 336. Runtime annotation reflection and thread-local context replacement
also test Java instrumentation mechanisms, not portable transaction semantics.
See [AgentTest.java](https://github.com/DeuceSTM/DeuceSTM/blob/02736869b9c159869b4946cdf3bbefbf9dca7970/src/test/org/deuce/utest/agent/AgentTest.java)
and [AddressUtilTest.java](https://github.com/DeuceSTM/DeuceSTM/blob/02736869b9c159869b4946cdf3bbefbf9dca7970/src/test/org/deuce/utest/reflection/AddressUtilTest.java).

Suitable replacements inspect emitted transaction operators, helper signatures,
field layouts, root metadata, and execution behavior. Such replacements must be
reported as target-specific tests, not as passing the original JVM assertions.

## Executable pilot results

Sources: [Main.kt](pilot/workloads/src/wasmWasiMain/kotlin/Main.kt),
[Updates.kt](pilot/workloads/src/wasmWasiMain/kotlin/Updates.kt),
[Layouts.kt](pilot/workloads/src/wasmWasiMain/kotlin/Layouts.kt),
[BankDispatch.kt](pilot/workloads/src/wasmWasiMain/kotlin/BankDispatch.kt), and
[ListChecks.kt](pilot/workloads/src/wasmWasiMain/kotlin/ListChecks.kt).
Harness: [transaction_deuce_pilot.rs](../../tests/transaction_deuce_pilot.rs).
The executable [case manifest](pilot/cases.json) records source-method mappings,
preserved assertions, additional checks, and adaptations. It drives the harness;
a separate test rejects unknown source methods, duplicate names, and mismatches
between the manifest and Kotlin export declarations.

The initial seven cases remain:

| Export | Relationship to upstream |
| --- | --- |
| `serialSingleRead` | Adapts `basic/SerialTest.testSingleRead` |
| `serialMultiRead` | Adapts `testMultiRead`, adding a sum assertion |
| `serialSingleWrite` | Adapts `testSingleWrite`; verifies in a subsequent transaction |
| `serialMultiWrite` | Adapts `testMultiWrite`, adding explicit field assertions |
| `bankTransfer` | Preserves the two balance assertions from `AccountTest`; simplifies Java scaffolding and adds alias equality |
| `linkedListSet` | New serial driver for the linked-list add/remove/contains algorithm; also checks a detached reference survives |
| `explicitAbortRollback` | Checks compatible explicit-abort rollback only; **not** the full retry/counter behavior of `AbortTest` |

The linked-list algorithm follows
[IntSetLinkedList.java](https://github.com/DeuceSTM/DeuceSTM/blob/02736869b9c159869b4946cdf3bbefbf9dca7970/src/test/org/deuce/benchmark/intset/IntSetLinkedList.java).

Eighteen added cases expand coverage as follows:

| Added exports | Coverage |
| --- | --- |
| `arraysSimpleAdd`, `arraysAddAndDec` | All ten scalar/array assertions from the corresponding `basic/SingleUpdate` methods |
| `arraysAbortRollback`, `arraysAliasEscape` | Additional rollback, escaped-array aliasing, and object detachment checks |
| `inheritedFields` | Base-typed write yields 2; derived write yields inherited 3 and own 4; alias equality |
| `enumSwitch` | Actual enum switch with additional assertions for both variants |
| `privateInnerConstruction`, `privateInnerAccess` | Upstream outer-construction scenario plus actual private inner allocation, token identity, and captured-owner identity |
| `staticSingleRead`, `staticMultiRead`, `staticSingleWrite`, `staticMultiWrite`, `staticBlock` | Adapted static state through ordinary global object references; original field assertions and additional sum/write assertions |
| `bankInterfaceTransfer` | Interface-typed accounts, subclass override, superclass fields, super call, and virtual/interface dispatch |
| `linkedListOrdering` | Six unsorted insertions, exact sorted contents, and near-sentinel ordinary keys |
| `linkedListAbortInsert`, `linkedListAbortRemove` | Rollback of graph edits, original-node identity, and continued use after abort |
| `linkedListModel` | 180 separately committed operations checked against an independent scalar bitset oracle and final exact sorted contents |

The manifest contains **25 exports: 16 adapted cases mapping to 15 distinct
upstream JUnit methods, eight additional cases, and one partial abort case**.
Both Bank exports map to the same source method, so they do not count as two
ported upstream methods. Adapted cases preserve their documented source
assertions but are not literal executions of the Java tests.

Both Kotlin 2.4.0 development and production executables compiled successfully
using the shared SDK. The harness rewrites actual compiler output, checks that
transactional helper and object operations were emitted, registers module function
identities, and executes exports through Wasmtime/WASI.

| Kotlin artifact | Runtime profile | Collectors | Repetitions per export | Export invocations | Result |
| --- | --- | --- | ---: | ---: | --- |
| Development | Default | Copying and Deferred Reference Counting | 3 | 150 | Pass |
| Development | MVCC | Copying and Deferred Reference Counting | 3 | 150 | Pass |
| Production | Default | Copying and Deferred Reference Counting | 3 | 150 | Pass |
| Production | MVCC | Copying and Deferred Reference Counting | 3 | 150 | Pass |

**All 600 export invocations pass**, with GC between invocations. Each of the four
Rust runs also passes the manifest check. The rewriter regression suite passes
all 80 tests, including the new validation-error diagnostic test. Repetitions,
build modes, and collectors are not distinct upstream tests. These serial
executions do not demonstrate concurrent conflict behavior, durability, full JVM
compatibility, or full proposal conformance.

The harness is explicitly ignored in ordinary test runs because it requires an
external compiled artifact. Invoking it explicitly without the artifact variable
fails rather than counting missing execution as a pass.

### Remaining serial boundaries

Compiler-inlined GC array allocation outside a transaction in a mixed
ordinary/transactional function is a known frontend gap. The added diagnostic
regression reproduces `array.new_data` before an inline transaction and requires
the error to identify its function, including after marker imports are stripped.
The positive fixtures allocate array literals inside transactions rather than
claiming transparent support for this rejected path. This is not a runtime
permission relaxation or a change to the transaction specification.

`SingleUpdate.testArrayOutofBoundAccess`, static/inner-class update variants,
nested BooleanArray cases, interface constants, static inheritance, and the
remaining inventory methods are not marked covered by the case manifest. The
partial abort case does not satisfy the upstream retry/counter assertions.
The `parallel/Serial*` source classes also need explicit mappings; despite their
directory, those methods are serial, not a concurrency harness.

## Reproduce the pilot

From the workspace root, with JDK and Gradle available:

```sh
cd reports/deuce-stm-assessment/pilot
gradle :workloads:compileDevelopmentExecutableKotlinWasmWasi :workloads:compileProductionExecutableKotlinWasmWasi --no-daemon
cd ../../..
for mode in development production; do
  export TWASM_DEUCE_PILOT_WASM="$PWD/reports/deuce-stm-assessment/pilot/workloads/build/compileSync/wasmWasi/main/${mode}Executable/kotlin/deuce-kotlin-pilot-workloads.wasm"
  cargo test --offline --features transaction --test transaction_deuce_pilot deuce_semantic_pilot -- --ignored --nocapture
  cargo test --offline --features transaction,transaction-mvcc --test transaction_deuce_pilot deuce_semantic_pilot -- --ignored --nocapture
done
cargo test --offline -p wasmtime-transaction-tools --test kotlin_rewrite
```

Both features must be enabled for the second command: `transaction-mvcc` alone
does not enable this root package's `transaction` test configuration.
Drop Cargo's `--offline` if its dependencies are not already cached.

This machine's successful Gradle invocation used
`JAVA_HOME=/tmp/transaction-jdk/usr/lib/jvm/java-25-openjdk-amd64`,
`GRADLE_USER_HOME=/tmp/transaction-gradle-home`, and
`/tmp/transaction-gradle/gradle-9.5.1/bin/gradle`, with `--offline`.
Current logs are local artifacts: `gradle-serial-expanded.log`,
`serial-default-development.log`, `serial-mvcc-development.log`,
`serial-default-production.log`, `serial-mvcc-production.log`, and
`serial-rewriter-regressions.log`. Earlier seven-case pilot logs remain separate.
The upstream checkout and generated build outputs are excluded from version
control by the assessment's `.gitignore`.

## Recommended implementation order

1. **Freeze the compatibility checklist and baseline.** Record every source test
   assertion as portable, adapted, target-specific replacement, or out of scope.
   Run the original Java suite on a suitable legacy JVM and record backend-specific
   results. Do not count exclusions or replacements as original test passes.
2. **Complete the serial semantic suite.** Start with fields, Bank, and linked-list
   IntSet; then cover actual arrays, strings, inheritance, enum, and initialization
   layouts. Keep upstream assertions and name additional identity/lifetime checks
   separately. This is the next bounded milestone.
3. **Set the retry and exception contract.** Add discriminated outcomes and a
   bounded retry policy only after agreeing on explicit abort, conflicts, ordinary
   exceptions, and nontransactional side effects. Test attempt counts and final
   state; do not assume all failed transactions are retryable.
4. **Build a real concurrent workload harness.** Run shared-state Bank and IntSet
   first, then the parallel counter/abort assertions. Preserve concurrency rather
   than replacing workers with serial calls.
5. **Expand to benchmark families after the gates above.** Port one JSTAMP or
   STMBENCH7 workload with its original input and invariant checks before expanding
   coverage. Keep persistent-root/reopen tests separate from Deuce compatibility.

The local simple-transactions proposal and our runtime also differ on the state
of freshly allocated objects after abort: the proposal retains fresh-object
state, while current runtime tests expect invalidation. That existing contract
issue needs its own resolution; this pilot neither covers nor resolves it. See
the [identity and lifetime document](../../docs/shisoft/transaction-object-identity-and-lifetimes.md).

**Decision:** proceed with a labelled portable semantic suite and application
ports. Do not promise a wholesale Deuce translation or a literal all-original-tests
pass, and do not extend the specification merely to emulate JVM-only features.
