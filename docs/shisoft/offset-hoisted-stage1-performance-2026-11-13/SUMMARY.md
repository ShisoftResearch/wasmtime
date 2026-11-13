# Offset proof hoisting: matched native comparison

Candidate: `b0d5b2f6e70e52067d2e4971d36dbd96c8b2e265`. Baseline offsets and current object tables: `26223e7c3b3b9ab42319fefc8b5cc85b737d188f`.

The offset reader certifies the full immutable payload extent and shape during cold construction, authenticates adoption into the actual owning segment once, and projects through the admitted warm receiver. Live admission, context, staged-value priority, permissions and visibility/concurrency protocols remain required.

Validation: **10,395 passing native test invocations across 12 profiles**, **114 supplemental passing policy invocations**, and zero final failures. Native profiles reported 98 ignored invocations; policy checks reported 0. Counts include repeated invocations across feature profiles, not unique tests. All native/policy receipts match the exact candidate commit and source inventory used by the build. The policy matrix checks five dynamic witnesses and twelve borrowed tests under six nondefault single-version policies, plus borrowed tests under optimistic MVCC; it does not qualify every language suite under every policy.

The frozen pre-implementation model receipt passed **112 expected outcomes**: 46 safe, 48 intentional invariant-breaking controls, and 18 reachability witnesses. These finite component obligations are separate from native qualification and do not prove the composed Rust runtime.

**324/324 benchmark processes passed** their graph, values, alias, commit, collection and reopening oracles. Nine workloads × two visibility modes × three variants × six paired repetitions; CPU 14, 100 separate reads per path and 5,000 iterations per repeated batch. The build records matched guest/driver, compiler/sysroot and parser inputs. Measurements use a shared Linux host and local file-backed NVMe. The driver fixes the retained-graph collector and lock-based concurrency policy, with automatic GC disabled during timed reads. This is not an all-components performance matrix or an Optane/PMEM/device-I/O measurement.

Ratios are optimized-offset duration / comparison duration; lower is faster. Each range spans 18 workload/visibility paired medians, or 12 for nonzero-update totals. Trial min/max and cohort ranges are observed spreads, not confidence intervals or tail-latency guarantees.

| Operation | / baseline offset | / current object table |
|---|---:|---:|
| Warm scalar loop, one initial read cast | 0.883–1.032 | 1.569–2.381 |
| Reference-heavy alias loop | 0.933–0.984 | 0.817–2.999 |
| First alias after updates / seed control | 0.946–1.263 | 1.340–6.839 |
| Committed updates, native-call total | 0.992–1.022 | 1.150–1.214 |
| Store open before GC | 0.921–1.112 | 1.080–2.512 |
| Store open after GC | 0.973–1.027 | 0.535–1.551 |
| Warm scalar loop after reopening | 0.865–1.011 | 1.376–1.699 |
| Explicit GC, native-call total | 0.984–1.013 | 0.565–0.919 |

## Warm reads, visibility and alias paths

Single-version and MVCC are reported separately. Alias batches and first-use calls are distinct operations; a scalar-loop gain does not establish an all-path gain.

| Operation | Visibility | / baseline offset | / current object table | Slower cohorts (baseline / table) |
|---|---|---:|---:|---:|
| Warm scalar loop, one initial read cast | single | 0.983–1.032 | 1.569–1.765 | 1/9 / 9/9 |
| Warm scalar loop, one initial read cast | mvcc | 0.883–0.916 | 2.088–2.381 | 0/9 / 9/9 |
| Reference-heavy alias loop | single | 0.951–0.984 | 0.817–1.551 | 0/9 / 6/9 |
| Reference-heavy alias loop | mvcc | 0.933–0.960 | 2.498–2.999 | 0/9 / 9/9 |
| First alias after updates / seed control | single | 0.958–1.081 | 1.504–2.241 | 6/9 / 9/9 |
| First alias after updates / seed control | mvcc | 0.946–1.263 | 1.340–6.839 | 6/9 / 9/9 |
| Warm scalar loop after reopening | single | 0.979–1.011 | 1.552–1.699 | 2/9 / 9/9 |
| Warm scalar loop after reopening | mvcc | 0.865–0.918 | 1.376–1.467 | 0/9 / 9/9 |

Observed remaining slowdowns (paired median > 1, without a significance claim):

- single versus baseline-offset: Warm scalar loop, one initial read cast: 1/9 cohorts, worst 1.032×; First alias after updates / seed control: 6/9 cohorts, worst 1.081×; Committed updates, native-call total: 4/6 cohorts, worst 1.014×; Store open before GC: 5/9 cohorts, worst 1.079×; Store open after GC: 4/9 cohorts, worst 1.013×; Warm scalar loop after reopening: 2/9 cohorts, worst 1.011×; Explicit GC, native-call total: 3/9 cohorts, worst 1.013×.
- mvcc versus baseline-offset: First alias after updates / seed control: 6/9 cohorts, worst 1.263×; Committed updates, native-call total: 3/6 cohorts, worst 1.022×; Store open before GC: 5/9 cohorts, worst 1.112×; Store open after GC: 7/9 cohorts, worst 1.027×; Explicit GC, native-call total: 3/9 cohorts, worst 1.008×.
- single versus object-table: Warm scalar loop, one initial read cast: 9/9 cohorts, worst 1.765×; Reference-heavy alias loop: 6/9 cohorts, worst 1.551×; First alias after updates / seed control: 9/9 cohorts, worst 2.241×; Committed updates, native-call total: 6/6 cohorts, worst 1.214×; Store open before GC: 9/9 cohorts, worst 1.924×; Store open after GC: 3/9 cohorts, worst 1.551×; Warm scalar loop after reopening: 9/9 cohorts, worst 1.699×.
- mvcc versus object-table: Warm scalar loop, one initial read cast: 9/9 cohorts, worst 2.381×; Reference-heavy alias loop: 9/9 cohorts, worst 2.999×; First alias after updates / seed control: 9/9 cohorts, worst 6.839×; Committed updates, native-call total: 6/6 cohorts, worst 1.182×; Store open before GC: 9/9 cohorts, worst 2.512×; Store open after GC: 4/9 cohorts, worst 1.534×; Warm scalar loop after reopening: 9/9 cohorts, worst 1.467×.

## Scope and tradeoffs

Cold first use now scans the full payload extent: work is linear in the number of payload blocks (plus cold shape/selection work), trading additional first-use certification for cheaper admitted projections. The campaign has small object/array fixtures and does not establish first-use scaling for large payloads. The first-alias row measures its whole guest operation, not an isolated full-scan cost.

Current object-table MVCC can read an existing decoded historical payload in RAM; direct offsets project the encoded physical representation retained by a native mapping. The table comparison therefore includes representation/history and runtime costs beyond address translation.

Scalar batches include one cast, guest arithmetic/control flow, transaction boundaries and amortized polls. They are not raw CPU field-load latency. Alias batches also include root/array work, permission casts and reference conversion. Recovery opens reuse the compiled module and do not evict the OS cache. Explicit-GC totals sum quiescent native calls and do not describe transaction-pause distributions.

Representative 128-parent / 64-update scalar results below divide the median whole batch by 5,000 checked iterations, in microseconds per iteration; this is an amortized batch measure.

| Visibility | Baseline offset | Optimized offset | Current object table |
|---|---:|---:|---:|
| single | 0.096283 | 0.095367 | 0.055288 |
| mvcc | 0.088889 | 0.081523 | 0.036469 |

![Warm scalar comparison](scalar-read-comparison.png)

Source and scope: [model gate](../2026-11-13-offset-hoisted-model.md), [implementation](../2026-11-13-offset-hoisted-implementation.md). Full cohort results: [REPORT.md](REPORT.md), [pairs.json](pairs.json), [observations.csv](observations.csv), [headline.json](headline.json). Build and campaign receipts: [build.json](build.json), [completion.json](completion.json), [plan.json](plan.json), [host.json](host.json). Raw native/policy and measurement receipts/logs remain in the cache evidence directories recorded by this generator.

Reproduce from the frozen receipts with:

```sh
/home/shisoft/.cache/wasmtime-offset-chain-comparison-20261112/plot-venv/bin/python /home/shisoft/.cache/wasmtime-offset-hoisted-comparison-20261113/make_report.py
```

The output directory must be fresh. Generator/input hashes and Matplotlib version are recorded in headline.json; final normalized output hashes are printed after generation.
