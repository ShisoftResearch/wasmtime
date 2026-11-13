# Borrowed object-table reads: measured comparison

Runtime source: `b6f31214376ba6b2b15e6abf98680cd76aee2890`. Control table and completed offset reader: `71e68482ebf84dc7ee2631ebf7ae90e59a0b024a`.

Object-table reads now select and protect a body once per bounded execution segment. Warm field accesses borrow that selected immutable mapping or existing MVCC payload. The object table remains the resolver; no table forwarding chain is introduced. This adapts the interval-local translation/protection idea from [Alaska, sections 4.1–4.2](https://users.cs.northwestern.edu/~simonec/files/Research/papers/MODERN_AR_2024.pdf).

Validation: **10,382 passing native invocations across 12 profiles**, plus **63 supplemental policy checks**, zero final failures. There are 98 existing ignored subprocess-entry invocations. Supplemental checks exercise the authority helper and real compiled warm-read/poll/host/async boundaries under all six nondefault single-version policies, plus the borrowed path under optimistic MVCC; they are not full language suites for every policy. The model gate completed 73 expected outcomes (18 safe, 35 negative, 20 reachability); finite component checks are not a full-runtime proof.

**324/324 benchmark processes passed** all graph, value, alias, commit, collection and reopening oracles. Nine workloads × two visibility modes × three runtime variants × six paired repetitions; identical guest/driver, parser, compiler and sysroot. Runs use CPU 14 on a shared Linux host, local file-backed NVMe, 100 separate reads per path and 5,000 iterations per repeated batch. The timed harness fixes the retained-graph collector and lock-based concurrency policy; it is not an all-components performance matrix. Automatic GC is disabled during timed reads. No Optane/PMEM or physical device-I/O claim is made.

Ratios below are optimized-table duration / comparison duration: lower is faster. Each range spans the 18 workload/visibility paired medians (12 for nonzero update cohorts). It is neither a confidence interval nor a latency-tail guarantee.

| Operation | / previous table | / completed offset reader |
|---|---:|---:|
| Warm scalar loop, one initial read cast | 0.247–0.278 | 0.396–0.598 |
| Reference-heavy alias loop | 0.714–1.489 | 0.336–1.404 |
| First alias call after updates / seed control | 0.810–1.452 | 0.165–0.769 |
| Committed updates, native-call total | 0.983–1.085 | 0.798–0.875 |
| Store open before GC | 0.808–1.048 | 0.308–0.915 |
| Store open after GC | 0.969–1.034 | 0.648–1.826 |
| Warm scalar loop after reopening | 0.245–0.269 | 0.565–0.671 |
| Explicit GC, native-call total | 0.941–1.021 | 1.072–1.750 |

The scalar loop includes guest arithmetic/control flow, its initial cast, transaction boundaries and amortized polls. It is not raw CPU field-load latency. Mixed alias loops additionally perform root/array accesses, permission casts and reference conversion; their results must be assessed separately. Recovery opens reuse the compiled module and do not evict the OS cache. GC figures are sums of quiescent native GC call durations, not transaction-pause distributions.

Representative 128-parent / 64-update scalar loops: median whole-batch time divided by 5,000 iterations, microseconds per checked iteration.

| Visibility | Previous table | Optimized table | Completed offset reader |
|---|---:|---:|---:|
| single | 0.214620 | 0.054175 | 0.096145 |
| mvcc | 0.135286 | 0.037139 | 0.092586 |

![Warm scalar comparison](scalar-read-comparison.png)

Source and research ledger: [implementation](../2026-11-12-table-borrowed-implementation.md), [model gate](../2026-11-12-table-borrowed-model.md). Detailed paired rows and trial observations: [pairs.json](pairs.json), [observations.csv](observations.csv). Build and native process identities are in [build.json](build.json). Raw receipts/logs and executable identities are retained in the evidence archive/index delivered with this report.
