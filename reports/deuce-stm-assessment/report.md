# DeuceSTM complete-suite test report

Assessment: October 7, 2026, with execution continuing into October 8 UTC.
Upstream: `02736869b9c159869b4946cdf3bbefbf9dca7970`.
Target: this modified research workspace, based on Wasmtime
`aec3e5725f6027ac50db5c0064ee7363e45980f9`, not upstream Wasmtime alone.

## Result

**The suite is not all green.** Every discovered JUnit method has a ledger row,
and every original test class was attempted under all four Java STM backends.
Portable Kotlin cases were executed in all four configurations. JVM-specific and
unsupported transaction contracts were not replaced with weaker passing tests.

| Kotlin disposition, per original source method | Count |
| --- | ---: |
| Adapted behavioral checks pass in all four configurations | 60 |
| Assertion failure: static inheritance sequence | 1 |
| Runtime trap: expected catchable array-bounds exceptions | 1 |
| Timed out: full-sized randomized index workload | 1 |
| Partial: rollback covered, Deuce retry/counter contract not covered | 1 |
| JVM-specific agent/reflection/offset tests, not literal Wasm ports | 13 |
| Unsupported unsafe/irrevocable contract | 6 |
| **Total source methods** | **83** |

Of the 60 passing methods, **22 are utility behavior checks**, not STM correctness
tests. The other 38 cover adapted transaction/application behavior, including
the two parallel methods. Eight extra
Kotlin exports cover linked-list, rollback, or alias checks without inflating the
original-source method count.

The complete row-by-row results are in [ledger.md](ledger.md), with adaptations,
raw-result links, collector/repetition outcomes, and Java failure details in
[ledger.json](ledger.json). [ledger.csv](ledger.csv) is the spreadsheet-friendly
version. [inventory.json](inventory.json) and [pilot/cases.json](pilot/cases.json)
identify the source universe and main Kotlin mappings.

## Executed matrices

The main serial matrix was rerun in all four configurations after the concurrency
fixes, with unchanged outcomes. Bounds/index probes retain the earlier assessment
results and were not rerun in this follow-up. The separate
[concurrency report](concurrency-report.md) records **32 passing Kotlin cases**,
including eight completed 40,000-update workloads and exact 90-commit/10-abort
outcomes. These are separate from the per-export call totals below.

All Kotlin configurations use both Copying and DeferredReferenceCounting GC:
default/development, default/production, MVCC/development, and MVCC/production.
The main suite uses three calls per export per collector, with GC between calls.
The index random workload uses one full-sized call per collector; other probes
use three. A fresh Store/Instance isolates each export.

| Transactional Kotlin group | Exports | Calls across four configurations | Pass | Assertion failure | Runtime error | Timeout |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Main serial/layout/array/utility suite | 49 | 1,176 | 1,152 | 24 | 0 | 0 |
| Array bounds, negative and upper-bound indices | 2 | 48 | 0 | 0 | 48 | 0 |
| Ordered index, including randomized workload | 7 | 152 | 144 | 0 | 0 | 8 |
| **Total** | **58** | **1,376** | **1,296** | **24** | **48** | **8** |

Each configuration has the same outcomes: main 288 passes/6 assertion failures;
bounds 12 runtime errors; index 36 passes/2 timeouts. Two additional **ordinary,
unrewritten** Kotlin bounds controls, development and production, each produce 12
runtime errors. These 24 controls are not included in the transactional totals.
Their transaction marker imports are no-op host bindings, so they are compiler
controls, not transaction implementations.

The rerun main matrix uses a Rust release host. Probes use a Rust release host
and a 30-second epoch-interruption guard **per guest call**. The random workload
retains three loops of 10,000 operations and an independent Rust `BTreeMap` oracle.
No loop was shortened to turn a timeout into a pass. Its Kotlin implementation
is a mutable-map/sorted-key facade with a deterministic seed, not a port of
Deuce's Java tree implementation. Its oracle imports have ordinary host effects;
these utility tests do not establish transactional rollback of host operations.

### Original Java baseline

All 326 Java files under `src/test` compiled. The full JUnit inventory contains
30 JUnit3 classes with 76 methods, plus the previously missed JUnit4 STMBench7
`IndexTest` with seven methods. This is broader than the original Ant selection:
20 classes/58 methods before backend-specific exclusions. The original global-mode
invocation selects no classes because it excludes `org/deuce/**` from its
`org/deuce/utest/**/*Test.class` inclusion; it is not another executed suite.

| Java backend | Pass | Assertion failure | Timeout record | No reported method completion after class timeout | Total ledger rows |
| --- | ---: | ---: | ---: | ---: | ---: |
| NOrec | 76 | 7 | 0 | 0 | 83 |
| TL2 | 76 | 7 | 0 | 0 | 83 |
| TL2CM | 57 | 7 | 11 | 8 | 83 |
| LSA | 76 | 7 | 0 | 0 | 83 |

Tools: Temurin JDK `1.8.0_504-b01`, Ant `1.10.15`; JUnit `4.13.2` and Hamcrest
`1.3` for the additional JUnit4 adapter. Ant runner classes are excluded from
instrumentation to avoid an unrelated runner `VerifyError`. For IndexTest,
the JUnit adapter and test driver are also excluded to keep generated Context
overloads from breaking JUnit discovery. Application/backend classes remain
available for instrumentation; the original IndexTest selects its default
`BackendFactoryImpl`, so seven Java index passes are not seven contention tests.
The source checkout was not patched.

TL2CM class processes are bounded at 15 seconds; LSA uses the same guard.
NOrec/TL2 completed without timeouts under the initial 90-second guard. Ant can
say `BUILD SUCCESSFUL` despite failing tests: the ledger parses XML test outcomes,
not Ant's exit status. Missing method results after a class timeout are not passes
and are not attributed to a specific assertion that never completed.

## Findings requiring attention

1. **Static inheritance is not a green test.** The original Java baseline fails
   the inherited-field assertion, expecting 3 and reading 2. Independently, the
   source calls `atomicMethodB` twice and never calls `atomicMethodBb`, but later
   expects the separate `b` field to be 4. The Kotlin object-wrapper adaptation
   reaches this latter assertion and fails. Both issues remain visible; neither
   assertions nor expected results were changed. An advisor-approved correction
   should be a separately labelled corrected case, not a silent replacement.
2. **Array bounds do not match the Java exception contract.** Both `-1` and
   `values.size` trigger `wasm trap: out of bounds array access` in
   `kotlin.LongArray.set`, escaping the Kotlin `IndexOutOfBoundsException` catch.
   The unrewritten controls reproduce this, so rewriting is not necessary to
   produce the mismatch. Decide the supported exception contract before changing
   the frontend; catching a trap in the Rust host would not satisfy the source
   test's Kotlin catch behavior. This evidence does not establish rollback after
   the trap or every exception path.
3. **Index randomTest is inconclusive, not passed.** All eight full-sized calls
   hit the 30-second guard, including optimized Kotlin and Rust release runs.
   Profile allocation/map/transaction overhead or rerun with an explicitly larger
   budget before claiming correctness for this workload. Six smaller index
   methods pass; that does not certify the unfinished randomized method.
4. **The Java baseline itself has platform/backend limitations.** Six
   `AddressUtilTest` methods assert hardcoded JVM field offsets and fail on this
   64-bit JDK. TL2CM additionally times out in 11 class processes. These are
   baseline findings, not automatically Kotlin runtime defects.
5. **Remaining Kotlin contracts must not be invented.** `AbortTest` still lacks
   Deuce's bounded retry/nontransactional-attempt-counter semantics. Six unsafe/
   irrevocable methods lack a supported equivalent.
6. **The concurrency failures were runtime bugs, now fixed.** Initializer graph
   publication, cold-reference binding, single-version commit installation order,
   and shared MVCC global identity transport were corrected. Both adapted
   parallel methods pass in all four configurations and both collectors, with
   real worker overlap, complete original loop counts, and aliases checked after
   GC. Native regressions also pass. This does not remove the separate findings
   above or make the entire Deuce port green. See
   [concurrency-report.md](concurrency-report.md).

The earlier serial pilot is volatile and has no file-backed root publication.
The concurrency fixture uses an internal shared file-backed runtime, but does
not reopen it after process restart. These tests do not prove restart durability,
all identity/lifetime routes, or the
entire WebAssembly proposal. No transaction specification or permission rule was
relaxed for this assessment.

## Validation and reproduction

- Main case/source/export manifest check: **1 passed**.
- Entire `wasmtime-transaction-tools` package after concurrency frontend changes:
  **147 passed**, including all **83** Kotlin rewrite regression tests.
- Core transaction unit tests: **599 passed** under default and **686 passed**
  under MVCC. Identity/lifetime/permission/call-frame/reopen integration targets:
  **31 passed per profile**. Kotlin toolset: **14 passed per profile**, with
  Gradle available and guest builds actually executed.
- Fresh main serial matrix: **288 passes and 6 known static-inheritance assertion
  failures per configuration**, matching the earlier outcomes.
- Ledger generator verifies every source method against comment-stripped source
  discovery, every expected collector/repetition result, and unique ledger rows.
- The edited Rust harness passes `rustfmt`; the matrix runner passes `bash -n`.
  Repository-wide formatting has unrelated existing differences and was not
  applied to other files.

Raw per-call evidence is saved as `results-*.json`; artifact SHA-256 hashes are
recorded in the machine-readable ledger. Java XML remains locally available in
`baseline/{backend}/`; build/run logs are local ignored artifacts.

To regenerate just the ledger after execution:

```sh
python3 reports/deuce-stm-assessment/generate_ledger.py
```

To rebuild and rerun the whole assessment on this machine:

```sh
bash reports/deuce-stm-assessment/run_matrix.sh
```

The runner continues collecting results after test failures, generates the
ledger, and exits nonzero for a non-green or incomplete port. Its individual
commands were executed for this report; the wrapper itself was syntax-checked.
It expects the pinned upstream checkout, cached Cargo/Gradle dependencies, and
the downloaded baseline tools. Paths can be overridden with
`DEUCE_BASELINE_TOOLS`, `DEUCE_BASELINE_JAVA_HOME`, `DEUCE_KOTLIN_JAVA_HOME`, and
`DEUCE_GRADLE`. The baseline tools directory needs the Ant jars, `junit4.jar`, and
`hamcrest.jar`; defaults point to `/tmp/deuce-baseline-tools`. Kotlin builds use
the local JDK 25 installation, Gradle 9.5.1, and Kotlin 2.4.0.

Full JSTAMP/STMBench7 benchmarks, invariant drivers, and manual `main` programs
are **not** fully translated or executed. The ledger appendix explicitly lists
23 discovered entry points and 16 invariant/opacity correctness helpers as
compiled-only or unrun workloads.
They require input/configuration and broader collection/threading support; 326
Java source files must not be presented as 326 passing tests.
