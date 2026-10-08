# Complete DeuceSTM test ledger

See [report](report.md) for scope, limitations, and reproduction.

83 declared JUnit methods in 31 classes; one row per method.

`passed` means an adapted behavioral port passed all four Kotlin configurations, not unchanged JVM implementation equivalence.
`partial` means only part of the source contract is covered. Utility passes do not establish STM correctness.
`concurrency_failure` means real worker execution or final invariants failed. See [concurrency report](concurrency-report.md).
`not_run_class_timeout` means no method completion was reported before its class process was terminated.

| Source method (`src/test/org/deuce/` prefix omitted) | Kotlin | NOrec | TL2 | TL2CM | LSA |
| --- | --- | --- | --- | --- | --- |
| `benchmark/stmbench7/test/backend/IndexTest.java#testPut` | passed | passed | passed | passed | passed |
| `benchmark/stmbench7/test/backend/IndexTest.java#testPutIfAbsent` | passed | passed | passed | passed | passed |
| `benchmark/stmbench7/test/backend/IndexTest.java#testGet` | passed | passed | passed | passed | passed |
| `benchmark/stmbench7/test/backend/IndexTest.java#testGetRange` | passed | passed | passed | passed | passed |
| `benchmark/stmbench7/test/backend/IndexTest.java#testRemove` | passed | passed | passed | passed | passed |
| `benchmark/stmbench7/test/backend/IndexTest.java#testIterator` | passed | passed | passed | passed | passed |
| `benchmark/stmbench7/test/backend/IndexTest.java#randomTest` | timeout | passed | passed | passed | passed |
| `utest/agent/AgentTest.java#testCreateMethod` | jvm_specific | passed | passed | passed | passed |
| `utest/agent/AgentTest.java#testCreateConstructor` | jvm_specific | passed | passed | passed | passed |
| `utest/agent/AgentTest.java#testCreateMethodWithCode` | jvm_specific | passed | passed | passed | passed |
| `utest/bank/AccountTest.java#testTransfer` | passed | passed | passed | timeout | passed |
| `utest/basic/AbortTest.java#testAbort` | partial | passed | passed | passed | passed |
| `utest/basic/AtomicBlockIDTest.java#testAbort` | jvm_specific | passed | passed | passed | passed |
| `utest/basic/EnumTest.java#testInheritanceAccess` | passed | passed | passed | passed | passed |
| `utest/basic/FieldsInheritanceTest.java#testInheritanceAccess` | passed | passed | passed | passed | passed |
| `utest/basic/InterfaceConstant.java#testAccessConstant` | passed | passed | passed | passed | passed |
| `utest/basic/IrrevocableContextTest.java#testIrrevocableCalled` | unsupported_contract | passed | passed | passed | passed |
| `utest/basic/IrrevocableTest.java#testIrrevocableCalled` | unsupported_contract | passed | passed | passed | passed |
| `utest/basic/PrivateInnerClassTest.java#testPrivateInner` | passed | passed | passed | passed | passed |
| `utest/basic/SerialStaticTest.java#testSingleRead` | passed | passed | passed | passed | passed |
| `utest/basic/SerialStaticTest.java#testMultiRead` | passed | passed | passed | passed | passed |
| `utest/basic/SerialStaticTest.java#testSingleWrite` | passed | passed | passed | passed | passed |
| `utest/basic/SerialStaticTest.java#testMultiWrite` | passed | passed | passed | passed | passed |
| `utest/basic/SerialTest.java#testSingleRead` | passed | passed | passed | passed | passed |
| `utest/basic/SerialTest.java#testMultiRead` | passed | passed | passed | passed | passed |
| `utest/basic/SerialTest.java#testSingleWrite` | passed | passed | passed | passed | passed |
| `utest/basic/SerialTest.java#testMultiWrite` | passed | passed | passed | passed | passed |
| `utest/basic/SingleStaticUpdate.java#testSimpleAdd` | passed | passed | passed | not_run_class_timeout | passed |
| `utest/basic/SingleStaticUpdate.java#testSimpleAddAndDec` | passed | passed | passed | timeout | passed |
| `utest/basic/SingleStaticUpdateInnerClass.java#testSimpleAdd` | passed | passed | passed | timeout | passed |
| `utest/basic/SingleStaticUpdateInnerClass.java#testSimpleAddAndDec` | passed | passed | passed | not_run_class_timeout | passed |
| `utest/basic/SingleUpdate.java#testSimpleAdd` | passed | passed | passed | not_run_class_timeout | passed |
| `utest/basic/SingleUpdate.java#testSimpleAddAndDec` | passed | passed | passed | timeout | passed |
| `utest/basic/SingleUpdate.java#testArrayOutofBoundAccess` | runtime_error | passed | passed | not_run_class_timeout | passed |
| `utest/basic/SingleUpdateInnerClass.java#testSimpleAdd` | passed | passed | passed | timeout | passed |
| `utest/basic/SingleUpdateInnerClass.java#testSimpleAddAndDec` | passed | passed | passed | not_run_class_timeout | passed |
| `utest/basic/StaticBlockTest.java#teststaticBlock` | passed | passed | passed | timeout | passed |
| `utest/basic/StaticFieldInheritanceTest.java#testInheritanceAccess` | assertion_failure | assertion_failure | assertion_failure | assertion_failure | assertion_failure |
| `utest/basic/UnsafewTest.java#testUnsafeWrite` | unsupported_contract | passed | passed | passed | passed |
| `utest/basic/UnsafewTest.java#testUnsafeWithAtomic` | unsupported_contract | passed | passed | passed | passed |
| `utest/basic/UnsafewTest.java#testRepeatUnsafe` | unsupported_contract | passed | passed | passed | passed |
| `utest/basic/UnsafewTest.java#testAtomicUnsafe` | unsupported_contract | passed | passed | passed | passed |
| `utest/parallel/ParallelAbortTest.java#testPrallelAbort` | passed | passed | passed | timeout | passed |
| `utest/parallel/SerialStaticTest.java#testSingleRead` | passed | passed | passed | passed | passed |
| `utest/parallel/SerialStaticTest.java#testMultiRead` | passed | passed | passed | passed | passed |
| `utest/parallel/SerialStaticTest.java#testSingleWrite` | passed | passed | passed | passed | passed |
| `utest/parallel/SerialStaticTest.java#testMultiWrite` | passed | passed | passed | passed | passed |
| `utest/parallel/SerialTest.java#testSingleRead` | passed | passed | passed | passed | passed |
| `utest/parallel/SerialTest.java#testMultiRead` | passed | passed | passed | passed | passed |
| `utest/parallel/SerialTest.java#testSingleWrite` | passed | passed | passed | passed | passed |
| `utest/parallel/SerialTest.java#testMultiWrite` | passed | passed | passed | passed | passed |
| `utest/parallel/SingleStaticUpdateInnerClass.java#testSimpleAdd` | passed | passed | passed | not_run_class_timeout | passed |
| `utest/parallel/SingleStaticUpdateInnerClass.java#testSimpleAddAndDec` | passed | passed | passed | timeout | passed |
| `utest/parallel/SingleUpdate.java#testSimpleAdd` | passed | passed | passed | timeout | passed |
| `utest/parallel/SingleUpdate.java#testSimpleAddAndDec` | passed | passed | passed | not_run_class_timeout | passed |
| `utest/parallel/SingleUpdateInnerClass.java#testSimpleAdd` | passed | passed | passed | timeout | passed |
| `utest/parallel/SingleUpdateInnerClass.java#testSimpleAddAndDec` | passed | passed | passed | not_run_class_timeout | passed |
| `utest/parallel/StaticUpdate.java#testSimpleAdd` | passed | passed | passed | timeout | passed |
| `utest/reflection/AddressUtilTest.java#testGetAddress` | jvm_specific | assertion_failure | assertion_failure | assertion_failure | assertion_failure |
| `utest/reflection/AddressUtilTest.java#testGetInheritAddress` | jvm_specific | assertion_failure | assertion_failure | assertion_failure | assertion_failure |
| `utest/reflection/AddressUtilTest.java#testGetExtendAddress` | jvm_specific | assertion_failure | assertion_failure | assertion_failure | assertion_failure |
| `utest/reflection/AddressUtilTest.java#testGetStaticAddress` | jvm_specific | assertion_failure | assertion_failure | assertion_failure | assertion_failure |
| `utest/reflection/AddressUtilTest.java#testGetStaticInheritAddress` | jvm_specific | assertion_failure | assertion_failure | assertion_failure | assertion_failure |
| `utest/reflection/AddressUtilTest.java#testGetStaticExtendAddress` | jvm_specific | assertion_failure | assertion_failure | assertion_failure | assertion_failure |
| `utest/reflection/AddressUtilTest.java#testFailonFieldNotFound` | jvm_specific | passed | passed | passed | passed |
| `utest/reflection/AddressUtilTest.java#testFailonWrongAccessType` | jvm_specific | passed | passed | passed | passed |
| `utest/reflection/AnnotationTest.java#testAnnotation` | jvm_specific | passed | passed | passed | passed |
| `utest/transform/util/BloomFilterTest.java#testCheckInFilter` | passed | passed | passed | passed | passed |
| `utest/transform/util/BloomFilterTest.java#testCheckNotInFilter` | passed | passed | passed | passed | passed |
| `utest/transform/util/BloomFilterTest.java#testCheckClearFilter` | passed | passed | passed | passed | passed |
| `utest/transform/util/BloomFilterTest.java#testCheckManyInFilter` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckContainsAll` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckContainsAllJava` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckContainsAllJavaStar` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckContains` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckContainsClass` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckContainsFewClass` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckContainsFewPackages` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckContainsFewPackagesAndClasses` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckContainsFewPackagesAndContainsClasses` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckNotContains` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckNotContainsAll` | passed | passed | passed | passed | passed |
| `utest/transform/util/IgnoreTreeTest.java#testCheckNotContainsClass` | passed | passed | passed | passed | passed |

## Non-JUnit workload drivers

These were compiled in the original Java build, not run as complete workloads. The linked-list Kotlin probes are narrower, separately labelled checks.

| Source | Kind | Status |
| --- | --- | --- |
| `src/test/jstamp/KMeans/KMeans.java` | main_driver | not_run_as_full_workload |
| `src/test/jstamp/Labyrinth3D/Labyrinth.java` | main_driver | not_run_as_full_workload |
| `src/test/jstamp/Labyrinth3D/List_t.java` | main_driver | not_run_as_full_workload |
| `src/test/jstamp/Labyrinth3D/SmallTest.java` | main_driver | not_run_as_full_workload |
| `src/test/jstamp/genome/Genome.java` | main_driver | not_run_as_full_workload |
| `src/test/jstamp/intruder/Intruder.java` | main_driver | not_run_as_full_workload |
| `src/test/jstamp/matrixmultiply/MatrixMultiply.java` | main_driver | not_run_as_full_workload |
| `src/test/jstamp/ssca2/SSCA2.java` | main_driver | not_run_as_full_workload |
| `src/test/jstamp/vacation/Vacation.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/benchmark/Driver.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/benchmark/lee/LeeRouterDeuceSTM.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/benchmark/lee/LeeRouterGlobalLock.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/benchmark/stmbench7/Benchmark.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/AssemblyTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/AtomicPartTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/BaseAssemblyTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/CheckInvariantsOperation.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/ComplexAssemblyTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/CompositePartTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/ConnectionTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/DesignObjTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/DocumentationTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/IndexTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/InvariantTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/ManualTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/ModuleTest.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/invariants/TraversedObjects.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/opacity/SequentialReplayThread.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/benchmark/stmbench7/correctness/opacity/StructureComparisonOperation.java` | correctness_helper | compiled_only |
| `src/test/org/deuce/test/main/Main.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/test/nojunit/NoStaticPrallel.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/test/nojunit/NoStaticSerial.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/test/nojunit/StaticPrallel.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/test/nojunit/StaticSerial.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/test/queue/QueueTest.java` | main_driver | not_run_as_full_workload |
| `src/test/org/deuce/utest/parallel/StaticUpdate2.java` | main_driver | not_run_as_full_workload |
| `src/test/test/CountersTest.java` | main_driver | not_run_as_full_workload |
| `src/test/test/Main.java` | main_driver | not_run_as_full_workload |
| `src/test/test/Prallel.java` | main_driver | not_run_as_full_workload |
