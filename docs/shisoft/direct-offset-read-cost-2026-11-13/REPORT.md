# Direct-offset read cost: current implementation

Measured on 2026-11-13. This is an implementation diagnosis; the segment-owned redesign is still a proposal. All numbers below come from successful native runs with value, alias, recovery and operation-count oracles.

## Main result

The remaining cost spans cached-read orchestration, return marshalling, scalar codec work and periodic refill/certification. It cannot be assigned to one atomic read barrier. Repeated persistent-global materialization is a separate, much larger cost in the MVCC cast-each workload.

| Scalar workload (one initial cast) | Direct offsets, ns/read | Object table, ns/read | Offset / table |
|---|---:|---:|---:|
| single, fresh | 82.94 | 54.60 | 1.519 |
| mvcc, fresh | 79.28 | 35.10 | 2.258 |
| single, recover | 76.83 | 53.28 | 1.442 |
| mvcc, recover | 78.94 | 54.27 | 1.454 |

These are five-repeat medians for 65,536 reads per transaction, 16 calls per process and 64 committed setup updates. Guest loop/control work, periodic polls/refills, builtin wrappers and transaction boundaries are included. Min–max spreads are in [timing-summary.json](timing-summary.json); they are descriptive ranges, not confidence intervals.

![Scalar endpoint comparison](scalar-read-comparison.svg)

The MVCC table control uses decoded historical Rust payloads while fresh. Its measured mechanism count is 98.44% historical-cache hits; after reopening, it uses mapped current-record reads instead. The offset endpoint remains encoded/mapped in both cases. This comparison demonstrates a representation difference as well as addressing; it is not raw pointer-versus-hash latency.

## Where CPU samples land

Exclusive hardware samples from the matched fresh scalar workload. Percentages are shares of CPU sample weight, not independently timed wall-clock stages. The orchestration bin contains inlined context/TLS, cache, staged/permission and selection-key checks plus result construction; these checks cannot be safely separated by the available line information. The builtin bin similarly combines dispatch, context checks and return marshalling. Full function/source/IP data remain available.

| Offset CPU sample group | Single-version | MVCC |
|---|---:|---:|
| Direct cached-read orchestration (combined) | 27.5% | 27.6% |
| Builtin dispatch / return marshalling | 22.1% | 26.1% |
| Value codec / ABI validation | 16.1% | 21.5% |
| Mapped-source access / locking | 7.9% | 5.3% |
| Cold frame / geometry / block certification | 4.3% | 2.0% |
| CC / semantic version authority | 3.5% | 0.0% |
| Direct cache / segment management | 2.5% | 3.2% |

The table includes selected groups; [profile-categories.csv](profile-categories.csv) contains the complete exclusive partition, including guest work and every other/unresolved category. Inclusive stack traces are preserved separately and are not added to exclusive shares. PMU precise-IP sampling is unsupported on this setup; ordinary cycle samples can skid. No exact nanoseconds are assigned to individual inlined checks.

## Actual mechanisms and refill frequency

| Fresh scalar loop, per field read | Offset single | Offset MVCC |
|---|---:|---:|
| BorrowedHit | 0.98436 | 0.98436 |
| ManagedCold | 0.01564 | 0.01564 |
| MutatorPoll | 0.01563 | 0.01563 |
| ImmutablePin | 0.01564 | 0.01564 |
| ForwardHop | 0.01564 | 0.00000 |
| PredecessorHop | 0.00000 | 0.00000 |
| CanonicalCapture | 0.01564 | 0.00000 |
| WitnessCheck | 0.98436 | 0.00000 |
| ReadPermissionCheck | 1.00000 | 1.00000 |
| ActiveCheck | 1.03158 | 1.06282 |

The separate diagnostic run uses 16 transactions of 65,536 iterations, matched to the primary scalar workload; the broad counter matrix additionally uses four transactions of 1,024 iterations. About 98.44% are borrowed hits; the rest include each transaction's first load and the existing 64-loop-check cooperative handoffs. Whole-range proof, pin, framing and selection work belongs to those refills. A warm borrowed scalar hit does not walk the version chain or acquire a mapping pin. A cache miss and a cold CPU/page cache are different conditions; OS caches were not evicted.

`SourceLease` counts the leased branch in `DirectUserReadScope::resolve`, not all possible registry acquisitions. `EncodedBytes` counts the borrowed projection's selected slot bytes, not metadata reads or total storage traffic. `SegmentSuspend` counts attempts, while `CacheClearWithOwner` distinguishes release of a retained owner. All counter definitions and sites are in the frozen source inventory.

## Repeated roots and casts

| Workload, ns/iteration | Offset single | Table single | Offset MVCC | Table MVCC |
|---|---:|---:|---:|---:|
| scalar_precast | 82.94 | 54.60 | 79.28 | 35.10 |
| scalar_cast | 573.08 | 531.96 | 985.35 | 270.16 |

The cast-each fixture also executes `tglobal.get` every iteration. It is not an isolated permission-cast benchmark, and subtracting the two rows would not yield a pure cast cost.

In offset MVCC, that loop records about 1.0001 scope-source leases, 1.0158 User admissions and 1.0157 frame resolutions per field, despite 98.44% borrowed field hits. The source route is `transaction_tglobal_get` / snapshot materialization → `transaction_ref_handle_for_object_id_avoiding` → `persistent_record_source` → a new User scope and physical frame resolution. It converts a selected logical object value back into a raw offset. The profile corroborates this: mapped-source access, geometry refresh/checks and the source-lease registry appear prominently. This is root/reference materialization work outside the borrowed field reader.

In single-version cast-each reads, canonical exact-version capture occurs once per field and the saved witness never passes its fast check. The cast/authority traffic invalidates it; the reader then recertifies under canonical authority. This is a measured normal path, not evidence that a forward chain is chased on every field hit.

## Standalone scalar components

Hot 64-slot inputs, seven repeated processes, 10 million operations per batch and four batches per process. The same offset-feature binary provides this table. These are helper-throughput estimates, including opaque-input loop and scalar extraction; they are not additive contributions to the endpoint.

| Kernel | Median ns/operation | Observed min–max |
|---|---:|---:|
| raw_i64 | 0.386 | 0.383–0.393 |
| decoded_projection | 2.281 | 2.261–2.293 |
| abi_decode | 11.833 | 11.818–11.937 |
| table_decode | 12.224 | 12.206–12.276 |
| direct_decode | 17.020 | 16.987–17.486 |

![Standalone scalar component comparison](scalar-component-kernels.svg)

The raw-load kernel is a hot load/throughput control, not persistent-memory or SSD latency. The encoded decoders perform current tag/canonical-value validation and construct owned Rust results. The direct helper additionally handles physical-reference encoding and scalar extraction. The decoded projection kernel reads an existing Rust payload. The table-feature build's corresponding decoder/projector results are retained separately in [kernels-summary.json](kernels-summary.json). No per-read timer, unsafe check removal, or forced inlining was used.

## Hardware work per scalar read

Absolute counters divided by executed field gets, from separate two-second read windows. They include loop, wrapper, polls/refills and transaction work inside those windows.

| Fresh scalar | Cycles/read | Instructions/read | Branches/read | Branch misses/read |
|---|---:|---:|---:|---:|
| offset, single | 438.209 | 1185.409 | 218.515 | 0.032 |
| table, single | 288.858 | 1081.896 | 219.628 | 0.020 |
| offset, mvcc | 408.901 | 1133.830 | 213.313 | 0.034 |
| table, mvcc | 183.084 | 892.606 | 178.642 | 0.016 |

| Fresh scalar, separate counter windows | L1 load events/read | L1 miss events/read | dTLB miss events/read | Cache reference events/read | Cache miss events/read |
|---|---:|---:|---:|---:|---:|
| offset, single | 663.086619 | 1.216604 | 0.000401 | 13.265516 | 0.002674 |
| table, single | 492.760808 | 0.001770 | 0.000191 | 2.686755 | 0.000730 |
| offset, mvcc | 646.883346 | 0.012230 | 0.000347 | 11.293440 | 0.005131 |
| table, mvcc | 422.953945 | 0.002098 | 0.000147 | 0.078782 | 0.000275 |

These are platform PMU events from one window per configuration, not source-level load counts or five-repeat timing estimates. The generic cache events are not interpreted as a portable cache-level definition. Memory and cache groups run separately; their cycles are not added to the core group. Offset single-version L1 misses are 1.22 events/read here versus 0.012 for offset MVCC; this difference warrants a focused repeat before assigning a stable cache-miss cause. Tiny dTLB/cache-miss counts do not explain the general instruction/orchestration gap.

All qualified hardware events ran at 100% reported availability. The original six-event memory group multiplexed; its 28 counter runs are excluded and replaced by 56 smaller-group runs. L1/dTLB/cache events, faults, context switches and migrations are in [hardware-observations.csv](hardware-observations.csv). Read windows use warm native/storage mappings; these results do not isolate an individual physical load latency or establish Optane/PMEM behavior.

## Registered history and protected primitive helpers

A separate fixture registers a genuine old MVCC snapshot immediately after its seed commit, performs real updates, then retains both old/current registrations and an actual User/collective permit during native reads. It does not invent an old timestamp or access mapped bytes without source protection. These helpers sit below the complete Wasm permission/CC endpoint.

| Protected helper | Median ns/operation | What is inside the batch |
|---|---:|---|
| admission | 1.06 | Actual fast-admission validation with a real permit; loop/oracle included |
| resolve | 245.18 | Initial physical frame resolution and identity check; no version selection |
| project | 45.65 | Already selected record's safe projection, mapping access, decode and value check |

The protected projection helper is the safe selected-record path; it is not the endpoint's cached immutable-view reader. Admission and scope setup are outside batch timers. For project, preselection is outside its batch timer and counts, while outer totals still include it. Do not add these estimates to the endpoint or subtract them from each other.

| Setup updates | Old registered cut, ns/selection+read | Current cut, ns/selection+read | Old predecessor hops/operation |
|---:|---:|---:|---:|
| 0 | 405.97 | 509.77 | 0 |
| 1 | 1049.62 | 722.71 | 1 |
| 8 | 3348.70 | 839.62 | 8 |
| 64 | 21446.77 | 862.79 | 64 |

These full-selection batches deliberately resolve/select/project on every iteration rather than use a borrowed selection memo. Normal authenticated forward shortening is warmed outside the batch. At 64 updates, the current cut follows one forward hop while the old cut additionally traverses 64 predecessors. The counts independently establish those hops and the repeated certificate/outcome work. The old value remains 7 and the current value is 7+history. At history zero the cuts are identical; their timing difference is run variation, not a semantic distinction.

All 80 native smoke cases, 320 corrupted-oracle rejections, 70 bare timing runs, 32 counts cohorts and the perf NUL-ACK test passed. Source/binary hashes were rechecked. [SNAPSHOT.md](SNAPSHOT.md) contains all ranges and exact counter audits. There is no concurrent writer or collector during these read batches; old/current is snapshot selection, not simultaneous execution.

## Full endpoint ledger

All cells are median ns per fixture iteration; an alias iteration performs three gets, and a host-alias iteration performs two. Root/cast/store/transaction work is included when the fixture specifies it. The empty fixture performs no object gets and has no ns/get denominator. One-read first-touch and one-read-per-transaction cohorts are distinct.

| Workload | Offset single | Table single | Offset MVCC | Table MVCC |
|---|---:|---:|---:|---:|
| scalar_precast / one read per call / history 0 | 30,430.00 | 20,940.00 | 31,830.00 | 13,160.00 |
| empty / history 0 | 0.71 | 0.72 | 0.71 | 0.71 |
| scalar_precast / history 0 | 77.24 | 52.85 | 78.13 | 35.34 |
| scalar_precast / history 1 | 82.72 | 53.08 | 78.39 | 35.33 |
| scalar_precast / reopened / history 64 | 76.83 | 53.28 | 78.94 | 54.27 |
| scalar_precast / history 64 | 82.94 | 54.60 | 79.28 | 35.10 |
| scalar_precast / history 8 | 82.29 | 53.04 | 78.91 | 35.20 |
| array_large / one read per call / history 0 | 7,100.03 | 2,268.98 | 7,583.82 | 1,763.59 |
| alias / 16 parents / history 64 | 3,149.06 | 1,621.96 | 3,154.36 | 891.88 |
| alias / 1 parents / history 64 | 1,160.89 | 1,503.38 | 1,384.44 | 658.08 |
| round_robin / history 64 | 2,615.03 | 1,117.88 | 2,714.43 | 667.20 |
| cold_transactions / one read per call / history 64 | 6,388.35 | 2,153.58 | 6,406.73 | 1,621.47 |
| array_large / history 0 | 85.75 | 55.70 | 85.70 | 38.87 |
| array_scalar / history 64 | 610.95 | 578.74 | 1,040.69 | 288.91 |
| host_alias / history 64 | 570.21 | 884.75 | 363.63 | 333.45 |
| own_write / history 0 | 2,378.31 | 1,614.04 | 2,830.45 | 1,576.95 |
| scalar_cast / history 0 | 552.89 | 519.74 | 976.00 | 269.17 |
| scalar_cast / history 64 | 573.08 | 531.96 | 985.35 | 270.16 |
| volatile / history 0 | 175.27 | 228.37 | 183.19 | 227.76 |

The round-robin case exceeds the eight-receiver budget. Its miss/eviction counts are measured, not inferred from the fixture name. The large array contains 262,144 encoded 20-byte slots (5,242,880 payload bytes), spanning ten 512-KiB allocator blocks before headers. Its cold proof checks block/allocation metadata across the whole range; this is not a five-MiB payload scan on every field read. Own-write fixtures also include a real staged update and commit; volatile fixtures take the ordinary volatile-object path.

See [ASPECTS.md](ASPECTS.md) and [aspects.csv](aspects.csv) for the complete phase disposition ledger.

## Measurement quality and limits

The primary timing build has all counting events compiled out. Counts use a separate opt-in TLS build. The 72 matched perturbation runs preserve the same workload/calls and show their slowdown separately in [perturbation-summary.json](perturbation-summary.json); counting-run elapsed times are never used as the primary latency estimate.

Sampling was also separate. The final 36 profiles contain 189,955 leaf samples. Every parsed sample matches a raw `PERF_RECORD_SAMPLE`; there are zero lost/throttle/unthrottle records in the qualified profiles. A 2,000,003-cycle period stays below the host's 6,000-samples/sec cap. An earlier 100,003-cycle pilot throttled and is explicitly excluded. All raw samples, stacks, JIT maps/code captures, event records and their hashes are preserved.

There is one concurrency policy (LockBased), one persistent collector (RetainedGraph, with automatic GC disabled), and one local file-backed NVMe host. CPU 14 is pinned; setup, source hashing, module compilation, persistence/recovery setup, full oracles and perf ACK waits are outside read timers. The system governor is powersave and the desktop host is shared. Five-run ranges describe observed variation. There is no concurrent-writer/collector pause or page-cache-cold/storage-latency claim.

Errors, aborted/pending publication races, mixed pending tmemory stores, real host callback reentry, null/i31-specific endpoints and all CC/backends are not timed by these successful-read fixtures. Their empty-path checks can be included in shared sampled bundles; zero mechanism counts do not mean those features have zero cost. The aspect ledger states measured, combined or unexercised status explicitly.

## Research trail and reproduction

The main binaries match exact source tree `ed16ca0ee0a2cc18774887c4924a7c3a4896d219` across 2,354 recorded compile inputs. Build launch metadata names its parent because the ACK-only fix was committed while compilation was finishing; the full hash inventory establishes the exact tree. The snapshot/helper supplement was built from clean commit `69536461fd362ea8424bbf4fa213ad33927c1051`. The parser revision is `048b5f89b4a1801ce24a7c2b470cc15d48d9ec2c`. [EVIDENCE.md](EVIDENCE.md) identifies the raw archive and independent validation receipt.

The native read implementation is the previously qualified offset/table reader, plus gated diagnostics. No read permission, visibility, publication, stack-map, GC or storage algorithm was optimized in this campaign. Build metadata records exact source inventories, compiler, parser revision, features, lockfile, commands, logs and executable hashes. Frozen copies are outside the report archive; all are rehashed during execution and verification.

Preserved developmental attempts: the first harness build exposed two error-conversion mismatches; a counter originally named ManagedCold was moved after borrowed-hit detection; trailing fixture whitespace was removed before final builds; local perf ACKs were observed as `ack\n\0` and handled without weakening the exact ACK line. A binary-inspection command rewrote metadata in early ELF copies; the binary-hash gate rejected them before timing, and final build-v5 copies were rebuilt cleanly. The six-event memory-counter group multiplexed and was replaced by separate four-event memory and three-event cache groups. Its 28 original rows are preserved but excluded. Earlier failed builds/pilots never enter qualified tables.

Reproduction uses the tracked harness/lockfile and frozen source commits, the recorded build commands, then separate timing/count/hardware/kernel campaigns. `measure.py` accepts `WASMTIME_READ_COST_ROOT` and `WASMTIME_READ_COST_CACHE` overrides; its manifest paths identify the exact build. `summarize.py` revalidates JSON, operation denominators and coverage. Hardware core/memory/cache groups and flat/stack sampling modes are kept separate. The analysis initially combined distinct counter/sampling groups; a grouping regression check now prevents that. Full evidence and verification receipts accompany this report.

The measured next targets are preserving raw offsets through root materialization, reducing cached-read/result/ABI orchestration, reducing scalar codec work with a justified typed format, and reducing refill/certification work. Each needs its own model/native gates before changing semantics. The data do not support blaming the gap on one atomic barrier or on a chain walk at every warm hit.
