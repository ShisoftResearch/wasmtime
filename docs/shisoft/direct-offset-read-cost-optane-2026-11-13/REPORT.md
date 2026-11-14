# Direct-offset read costs on the Optane server

These are measurements of the current implemented reader. No permission, visibility, GC, publication or storage algorithm was optimized by this campaign. The local AMD/NVMe results are exploratory and are not pooled with this server dataset.

## Scalar result

| One initial cast, 64 setup updates | Offsets ns/read | Table ns/read | Offset/table |
|---|---:|---:|---:|
| single, fresh | 251.03 | 195.68 | 1.283 |
| mvcc, fresh | 233.11 | 139.54 | 1.671 |
| single, recover | 234.37 | 192.44 | 1.218 |
| mvcc, recover | 232.81 | 194.19 | 1.199 |

Five-process medians, 65,536 reads/transaction and 16 calls/process. Loop/ABI work, cooperative polls/refills and transaction boundaries are included. The complete timing summary contains observed min-max ranges; these are not confidence intervals.

![Server scalar comparison](scalar-read-comparison.svg)

The table path amortizes object-table lookup using its receiver/segment cache. A warm hit is not a new hash lookup. Fresh MVCC table reads can reuse decoded Rust historical payloads, while offset reads use encoded mapped payloads. After recovery, table reads use mapped current-record payloads. This is a representation and runtime-path comparison, not a raw pointer-versus-hash latency test.

## Duration and counter-setup control

The primary fixed batches and two-second hardware windows initially gave different wall times per read. This additional matched experiment holds the same source, binaries, N=65,536, history64, warmup1 and JIT-map setting constant. No JIT capture occurs in any of its conditions. Three repetitions alternate fixed16 versus two-second batches and bare versus perf-stat execution. No governor is changed.

| Variant | Fixed16 bare ns/get | Two-second bare ns/get | Fixed16 stat ns/get | Two-second stat ns/get |
|---|---:|---:|---:|---:|
| offset-single | 250.00 | 153.42 | 250.10 | 151.92 |
| table-single | 195.77 | 122.24 | 196.16 | 123.33 |
| offset-mvcc | 233.92 | 141.58 | 233.23 | 142.14 |
| table-mvcc | 139.54 | 81.35 | 141.20 | 82.45 |

| Stat condition | Fixed cycles/get | Duration cycles/get | Fixed instructions/get | Duration instructions/get | Fixed cycles/ref-cycle | Duration cycles/ref-cycle |
|---|---:|---:|---:|---:|---:|---:|
| offset-single | 548.538 | 548.089 | 1205.447 | 1205.446 | 0.999 | 1.643 |
| table-single | 430.475 | 429.487 | 1081.912 | 1081.911 | 1.000 | 1.586 |
| offset-mvcc | 511.550 | 512.414 | 1151.707 | 1151.332 | 1.000 | 1.642 |
| table-mvcc | 309.450 | 312.017 | 892.623 | 892.619 | 0.999 | 1.715 |

cycles/ref-cycles is retained as a frequency-related ratio, not converted into verified GHz. Boundary frequency readings alone are insufficient to establish the frequency throughout a window. Differences can involve duration, PMU/FIFO setup and warm state. These observations do not by themselves isolate one cause. The two-second uninstrumented cells describe sustained warm reads; the primary five-repeat table describes bounded batches. Neither is silently substituted for the other, and sampled shares are not multiplied by another window’s ns/read to invent a component bill.

For single-version offsets, the measured stat conditions perform 1205.45 versus 1205.45 instructions/get and 548.54 versus 548.09 cycles/get, while cycles/ref-cycles changes from 0.999 to 1.643. This strongly supports CPU frequency as the main explanation for the wall-time change in this matched control; it does not indicate fewer read checks.

![Matched duration control](duration-control.svg)

## Exclusive CPU sample attribution

| Offset scalar group | Single-version | MVCC |
|---|---:|---:|
| Direct cached-read orchestration (combined) | 12.7% | 14.3% |
| Builtin dispatch / return marshalling | 9.7% | 13.3% |
| Value codec / ABI validation | 17.7% | 20.0% |
| Mapped-source access / locking | 5.6% | 3.3% |
| Cold frame / geometry / block certification | 5.1% | 2.6% |
| CC / semantic version authority | 2.6% | 0.3% |
| Direct cache / segment management | 1.9% | 2.2% |

These are selected exclusive sample-weight shares; profiles.json retains the complete partition, including guest work and other/unresolved samples. Orchestration combines inlined context/TLS, staged priority, permissions, cache/selection keys and result construction. Builtin dispatch similarly includes return marshalling. Ordinary cycle sampling can skid; there is no exact ns charge for each inlined check. Inclusive stacks are preserved separately and are not added to exclusive shares.

## Mechanisms per scalar read

| Counted event | Offset single | Offset MVCC |
|---|---:|---:|
| BorrowedHit | 0.984361 | 0.984361 |
| ManagedCold | 0.015639 | 0.015639 |
| MutatorPoll | 0.015626 | 0.015626 |
| ImmutablePin | 0.015639 | 0.015639 |
| SourceLease | 0.000046 | 0.000061 |
| ForwardHop | 0.015639 | 0.000000 |
| PredecessorHop | 0.000000 | 0.000000 |
| CanonicalCapture | 0.015639 | 0.000000 |
| WitnessCheck | 0.984361 | 0.000000 |
| ReadPermissionCheck | 1.000000 | 1.000000 |
| ActiveCheck | 1.031584 | 1.062817 |

Counts come from separate instrumented binaries with the same long scalar loop/call counts. Borrowed hits reuse a selected immutable view and avoid repeating chain selection or mapping pinning. Refills include first encounter and cooperative handoffs. SourceLease counts only the leased branch in DirectUserReadScope::resolve, not every registry acquisition. EncodedBytes counts projected slot bytes, not all metadata/storage traffic. Zero counters do not imply zero cost for empty checks.

## Table representation control

| Table MVCC events/field | Fresh | Reopened |
|---|---:|---:|
| TableHitHistorical | 0.984361 | 0.000000 |
| TableHitCurrent | 0.000000 | 0.984361 |

The observed cache route distinguishes decoded historical payload reuse from current mapped record reuse. These are representation controls, not isolated object-table hash timings.

## Root fetches, casts and reference-heavy reads

| Median ns/fixture iteration | Offset single | Table single | Offset MVCC | Table MVCC |
|---|---:|---:|---:|
| scalar_precast | 251.03 | 195.68 | 233.11 | 139.54 |
| scalar_cast | 1688.03 | 1693.17 | 2273.53 | 935.56 |
| alias | 9822.52 | 5204.82 | 9573.00 | 3121.14 |
| host_alias | 1779.27 | 2774.12 | 1190.96 | 1182.52 |
| round_robin | 7994.72 | 3665.69 | 8248.30 | 2333.78 |
| array_scalar | 1758.53 | 1870.81 | 2342.83 | 968.60 |
| own_write | 2637.51 | 1439.63 | 3928.65 | 1278.13 |
| volatile | 696.28 | 803.21 | 795.70 | 901.97 |
| cold_transactions | 23630.12 | 7639.97 | 23238.12 | 6805.05 |

The cast-each fixture executes tglobal.get every iteration as well as its cast and field read. It is not a cast-only benchmark. In offset MVCC, root materialization converts a logical selected object back into a raw offset through source metadata and physical framing. The following counts measure this route independently of field-hit frequency:

| Offset MVCC cast-each, events/field | Rate |
|---|---:|
| BorrowedHit | 0.984344 |
| SourceLease | 1.000092 |
| UserAdmission | 1.015778 |
| FrameResolve | 1.015747 |
| CanonicalCapture | 0.000000 |

An alias iteration performs three gets and three casts; host_alias performs two gets and two casts. Round-robin exceeds eight receivers. Own-write includes an actual staged update and commit; volatile uses volatile object storage. These bundle costs cannot be subtracted to infer an isolated cast or cache-miss latency.

## Hot scalar helper kernels

| Same offset-feature binary | Median ns/operation | Min-max |
|---|---:|---:|
| raw_i64 | 2.644 | 2.617-2.671 |
| decoded_projection | 9.488 | 9.409-9.529 |
| abi_decode | 22.854 | 22.707-23.253 |
| table_decode | 23.494 | 23.002-24.839 |
| direct_decode | 31.177 | 31.028-31.497 |

Seven repeats; 64 hot inputs, 10 million operations/batch and four batches/process. Helpers include their own opaque-input loop, validation and scalar extraction. Raw i64 is a throughput control, not physical load latency. Decoded projection reads a Rust payload; encoded decoders validate tags/canonical values and construct results. Helpers are nonadditive and do not represent complete Wasm reads. Their batch lengths also differ under schedutil; the kernel numbers are workload throughput, not a frequency-controlled instruction-cost ranking. The table-feature helper results remain in kernels-summary.json.

## Protected physical helpers and old snapshots

| Helper with a real retained permit | Median ns/operation |
|---|---:|
| admission | 4.65 |
| resolve | 1383.46 |
| project | 220.35 |

Admission tests the real fast-admission primitive. Resolve tests physical frame/identity resolution. Project uses an already-selected safe record and includes normal mapped access/decode; it is not the endpoint borrowed-view reader. Permit/scope setup and project preselection are outside batch timers; outer totals retain them. These estimates cannot be summed with endpoint costs.

| Committed updates | Old registered cut, full select+read ns | Current cut, full select+read ns |
|---:|---:|---:|
| 0 | 2628.66 | 2629.33 |
| 1 | 6729.74 | 4755.22 |
| 8 | 14505.95 | 4719.60 |
| 64 | 63603.18 | 2253.21 |

The old snapshot is genuinely registered before updates; both old/current registrations remain alive during each batch. Every select operation deliberately redoes resolve/selection/projection rather than reuse the endpoint memo. Normal forward shortening is warmed outside the timer. Exact counters validate H predecessor hops/old selection versus zero/current selection. Old value remains 7; current is 7+history. History-zero cuts are identical, so their dispersion is variation, not semantic difference. See SNAPSHOT.md and snapshot-observations.csv.

## Hardware work per scalar read

| Fresh scalar | Cycles/get | Instructions/get | Branches/get | Branch misses/get |
|---|---:|---:|---:|---:|
| offset, single | 549.124 | 1205.446 | 220.757 | 0.082 |
| table, single | 429.353 | 1081.911 | 219.630 | 0.050 |
| offset, mvcc | 511.346 | 1151.706 | 215.350 | 0.046 |
| table, mvcc | 306.030 | 892.619 | 178.643 | 0.017 |

| Fresh scalar, separate windows | L1 load events/get | L1 miss events/get | dTLB miss events/get | Generic cache references/get | Generic cache misses/get |
|---|---:|---:|---:|---:|---:|
| offset, single | 346.067956 | 0.312041 | 0.001306 | 0.001085 | 0.000030 |
| table, single | 288.740707 | 0.003541 | 0.004402 | 0.000502 | 0.000018 |
| offset, mvcc | 331.257943 | 0.194035 | 0.000008 | 0.000975 | 0.000033 |
| table, mvcc | 252.164771 | 0.004255 | 0.000007 | 0.000329 | 0.000015 |

Each hardware group is one separate two-second window per configuration. Counters include loop, wrapper, transaction and refill work in that window. PMU events are not source-level load counts; generic cache events are not assigned a portable cache-level definition. Core/memory/cache cycles are not added together. Kernel activity is excluded by the user-space event domain; user-filtered scheduler/software counts do not establish total scheduling overhead.

## Complete endpoint ledger

| Case / history / parents / phase / iterations per call | Offset single | Table single | Offset MVCC | Table MVCC |
|---|---:|---:|---:|---:|
| scalar_precast/0/16/fresh/1 | 181621.00 | 139686.00 | 180196.00 | 73042.00 |
| empty/0/16/fresh/1000000 | 4.79 | 4.47 | 4.61 | 4.30 |
| scalar_precast/0/16/fresh/65536 | 240.20 | 206.62 | 240.10 | 151.70 |
| scalar_precast/1/16/fresh/65536 | 254.45 | 204.45 | 239.54 | 145.12 |
| scalar_precast/64/16/recover/65536 | 234.37 | 192.44 | 232.81 | 194.19 |
| scalar_precast/64/16/fresh/65536 | 251.03 | 195.68 | 233.11 | 139.54 |
| scalar_precast/8/16/fresh/65536 | 254.23 | 200.28 | 234.62 | 142.34 |
| array_large/0/16/fresh/1 | 26134.95 | 9049.55 | 26902.54 | 7401.57 |
| alias/64/16/fresh/2048 | 9822.52 | 5204.82 | 9573.00 | 3121.14 |
| alias/64/1/fresh/2048 | 3695.69 | 4711.27 | 4337.48 | 2343.55 |
| round_robin/64/16/fresh/2048 | 7994.72 | 3665.69 | 8248.30 | 2333.78 |
| cold_transactions/64/16/fresh/1 | 23630.12 | 7639.97 | 23238.12 | 6805.05 |
| array_large/0/16/fresh/32768 | 249.05 | 214.84 | 254.78 | 163.33 |
| array_scalar/64/16/fresh/32768 | 1758.53 | 1870.81 | 2342.83 | 968.60 |
| host_alias/64/16/fresh/16384 | 1779.27 | 2774.12 | 1190.96 | 1182.52 |
| own_write/0/16/fresh/8192 | 2637.51 | 1439.63 | 3928.65 | 1278.13 |
| scalar_cast/0/16/fresh/32768 | 1751.82 | 1641.20 | 2413.48 | 967.12 |
| scalar_cast/64/16/fresh/32768 | 1688.03 | 1693.17 | 2273.53 | 935.56 |
| volatile/0/16/fresh/32768 | 696.28 | 803.21 | 795.70 | 901.97 |

All values are ns/fixture iteration. Empty performs no gets and has no ns/get denominator. First-touch one-call and one-read-per-transaction cases are distinct. The large array has 262,144 encoded 20-byte slots (5,242,880 payload bytes), spanning ten 512-KiB allocator blocks before headers. Range certification checks allocation/block metadata; it is not a whole-payload scan per warm get. No OS page-cache eviction is requested.

## Observer overhead

| Workload and build | Bare median ns/iteration | Counted median | Counted/bare |
|---|---:|---:|---:|
| scalar_precast, offset-single | 410.50 | 464.68 | 1.132 |
| scalar_precast, table-single | 347.73 | 425.05 | 1.222 |
| scalar_precast, offset-mvcc | 382.80 | 449.92 | 1.175 |
| scalar_precast, table-mvcc | 208.48 | 256.19 | 1.229 |
| alias, offset-single | 7971.46 | 8171.41 | 1.025 |
| alias, table-single | 5134.99 | 5186.05 | 1.010 |
| alias, offset-mvcc | 7882.91 | 8016.24 | 1.017 |
| alias, table-mvcc | 3072.07 | 3244.22 | 1.056 |
| round_robin, offset-single | 7106.85 | 7347.07 | 1.034 |
| round_robin, table-single | 3627.93 | 3655.25 | 1.008 |
| round_robin, offset-mvcc | 7321.37 | 7227.12 | 0.987 |
| round_robin, table-mvcc | 2343.01 | 2390.03 | 1.020 |

Three matched process repetitions per mode, history1, 16,384 iterations and four calls. Counting-build timing is diagnostic and is never used as primary endpoint latency. Bare/count order alternates. A ratio below1 does not demonstrate an optimization; compiled-layout and run/frequency-state variation remain possible contributors. No per-read clock was added.

## Host, provenance and limits

Host: shisoft-selene, Xeon Platinum 8276M; CPU14, NUMA0, SMT sibling70; orchestrator CPU2. Existing schedutil governor and SMT remain enabled. Real child CPU affinity and NUMA binding policies were checked at every readiness gate. Raw numa_maps are retained: sampled private heap/stack pages are on node0, while existing shared/file-backed code pages can remain on node1; membind does not relocate already resident shared pages. Builds finished before measurements. Results and build output are on server NVMe; native data is on /dev/pmem0 XFS fsdax, independently checked for effective STATX_ATTR_DAX and matched by per-case st_dev.

The actual storage API is checked FileBacked on Optane/DAX, not native CLWB/SFENCE. These warm read measurements do not establish cold Optane media latency, cache-line flush performance, or crash/power-failure durability. One LockBased concurrency policy is used, with RetainedGraph auto GC disabled; no writer/collector runs concurrently with reads.

Validation accepted 723 qualified main cases, 105 main smoke cases, 182 snapshot cases and 48 duration-control cases. Final profiling has 36 configurations and 121,162 samples, with no lost/throttle/unthrottle records. Every qualified hardware event reports 100% availability. Core, memory/cache event groups and flat/stack profiles remain separate. Hardware event counts are single windows, not repeated causal phase estimates; generic cache events retain platform-specific meaning.

Source/compiler/feature commands, binary hashes, input inventories, actual placement and storage receipts accompany the evidence. Runtime source: 969209e770b93249c3f44f55bd35e1ad6634f7c4. Runner-only patches: 5911ceafe0, d81bb628ef, db38f483a3 and 8955e58f43. Parser: 048b5f89b4a1801ce24a7c2b470cc15d48d9ec2c. Compiler: Rust1.100.0-nightly, 5db7f4be8. Release opt3, no LTO, 16 CGUs, line-tables-only. No forced inlining or read-safety check removal was used. The initial launch rejected child CPU14 because numactl parsed the inherited CPU2 affinity; --all fixed that before timing. The failed launch is preserved under development-placement-v1. Perf6.8 source-line decoding later timed out in addr2line; raw leaf symbols/IPs were collected without srcline and demangled offline with c++filt. User-only DWARF callchains explicitly use --user-callchains under paranoid2. Both excluded partial hardware attempts are preserved; all qualified hardware rows use the final collection path.

Unexercised active slow paths include pending tmemory flush, traps/aborts/publication races, real host reentry, null/i31-specific endpoints, concurrent writers/collectors and other CC/storage policies. Context/permission/cache/result checks are combined when source sampling cannot separate them; unexercised work is not assigned zero cost. See ASPECTS.md for all phase dispositions and EVIDENCE.md for raw files, failures and reproduction.
