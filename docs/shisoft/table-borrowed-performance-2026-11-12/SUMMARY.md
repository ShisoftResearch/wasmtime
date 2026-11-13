# Borrowed object-table reads: measured comparison

Runtime source: `7d49e789a34ba2651419104555022a47894ae12b`. Control table and completed offset reader: `71e68482ebf84dc7ee2631ebf7ae90e59a0b024a`.

Object-table reads now select and protect a body once per bounded execution segment. Warm field accesses borrow that selected immutable mapping or existing MVCC payload. The object table remains the resolver; no table forwarding chain is introduced. This adapts the interval-local translation/protection idea from [Alaska, sections 4.1–4.2](https://users.cs.northwestern.edu/~simonec/files/Research/papers/MODERN_AR_2024.pdf).

Validation: **10,386 passing native invocations across 12 profiles**, plus **69 supplemental policy checks**, zero final failures. There are 98 existing ignored subprocess-entry invocations. Supplemental checks exercise the authority helper and real compiled warm-read/poll/host/async boundaries under all six nondefault single-version policies, plus the borrowed path under optimistic MVCC; they are not full language suites for every policy. The two model gates completed 104 expected outcomes (25 safe, 45 negative, 34 reachability); finite component checks are not a full-runtime proof.

**324/324 benchmark processes passed** all graph, value, alias, commit, collection and reopening oracles. Nine workloads × two visibility modes × three runtime variants × six paired repetitions; identical guest/driver, parser, compiler and sysroot. Runs use CPU 14 on a shared Linux host, local file-backed NVMe, 100 separate reads per path and 5,000 iterations per repeated batch. The timed harness fixes the retained-graph collector and lock-based concurrency policy; it is not an all-components performance matrix. Automatic GC is disabled during timed reads. No Optane/PMEM or physical device-I/O claim is made.

The [first iteration](../table-borrowed-stage1-performance-2026-11-12/SUMMARY.md) retained the warm-read gain but regressed single-version mixed alias loops by 40–49%. This iteration backs off the optimization after the first failed authority witness, preserving the original semantic reader. The bit belongs to the transaction workspace, survives host/poll/staged-workspace boundaries and is reset for a new transaction. The [backoff model gate](../2026-11-13-table-borrowed-backoff-model.md) precedes the implementation. No read grant is elided.

Ratios below are optimized-table duration / comparison duration: lower is faster. Each range spans the 18 workload/visibility paired medians (12 for nonzero update cohorts). It is neither a confidence interval nor a latency-tail guarantee.

| Operation | / previous table | / completed offset reader |
|---|---:|---:|
| Warm scalar loop, one initial read cast | 0.248–0.272 | 0.388–0.594 |
| Reference-heavy alias loop | 0.703–1.212 | 0.334–1.124 |
| First alias call after updates / seed control | 0.886–1.477 | 0.145–0.767 |
| Committed updates, native-call total | 0.987–1.024 | 0.823–0.886 |
| Store open before GC | 0.790–1.054 | 0.314–0.912 |
| Store open after GC | 0.984–1.040 | 0.648–1.820 |
| Warm scalar loop after reopening | 0.248–0.269 | 0.534–0.663 |
| Explicit GC, native-call total | 0.978–1.026 | 1.076–1.719 |

The warm scalar batches take 72.8–75.2% less time than the previous table reader, and 40.6–61.2% less than the completed offset reader. The backoff mitigation reduces the single-version mixed-alias regression from 40–49% in the first campaign to 15–21% here; it does not eliminate it. MVCC mixed-alias cohorts improve by 7–30%. First-alias single-version calls remain 17–48% slower than the previous table. These are separate operations: the warm scalar gain is not an all-path speedup claim.

The scalar loop includes guest arithmetic/control flow, its initial cast, transaction boundaries and amortized polls. It is not raw CPU field-load latency. Mixed alias loops additionally perform root/array accesses, permission casts and reference conversion; their results must be assessed separately. Recovery opens reuse the compiled module and do not evict the OS cache. GC figures are sums of quiescent native GC call durations, not transaction-pause distributions.

Representative 128-parent / 64-update scalar loops: median whole-batch time divided by 5,000 iterations, microseconds per checked iteration.

| Visibility | Previous table | Optimized table | Completed offset reader |
|---|---:|---:|---:|
| single | 0.222015 | 0.056637 | 0.107913 |
| mvcc | 0.139113 | 0.037137 | 0.089516 |

![Warm scalar comparison](scalar-read-comparison.png)

Source and research ledger: [implementation](../2026-11-12-table-borrowed-implementation.md), [model gate](../2026-11-12-table-borrowed-model.md). Detailed paired rows and trial observations: [pairs.json](pairs.json), [observations.csv](observations.csv). Build and native process identities are in [build.json](build.json). Raw receipts/logs and executable identities are retained in the evidence archive/index delivered with this report.
