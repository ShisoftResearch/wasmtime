# Offset proof hoisting and post-only reads: matched native comparison

Candidate: `0826713fe1b2d37b250676705f8c2a36342b7e1b`. Baseline offsets and current object tables: `26223e7c3b3b9ab42319fefc8b5cc85b737d188f`.

The offset reader certifies the full immutable payload extent and shape during cold construction, authenticates adoption into the actual owning segment once, and projects through the admitted warm receiver. Live admission, context, staged-value priority, permissions and visibility/concurrency protocols remain required.

Phase 2 holds the speculative decoder Result until post-decode semantic validation. A valid saved witness accepts that held result. Otherwise canonical recertification must bind to the exact selected body version: no witness means strict fallback and discarding the speculative result, while canonical errors follow ordinary cleanup. A body-dependent decoder error cannot escape before this decision. Successful capture establishes a valid earlier linearization point even if its stamp changes before return; subsequent reads validate independently.

Cold frame insertion authenticates against the destination cache's actual collective, permit, nonce, source and raw key before a new entry or replacement. Standalone cached identity borrows the owner in place and samples live admission without granting child payload permission. The obsolete offset detached-cache helper and restoration counter are removed; the object-table implementation and its ownership machinery are untouched.

The [preserved first-stage report](../offset-hoisted-stage1-performance-2026-11-13/SUMMARY.md) recorded warm MVCC scalar batches taking approximately 8–12% less time than baseline offsets, while single-version scalar ratios were roughly flat at 0.983–1.032×. Its receipts and archive remain separate. The present results come from a fresh campaign against the same baseline offsets and current object tables. The two campaigns do not isolate the causal contribution of Phase 2 versus Phase 1; no phase-to-phase ratio is presented as a controlled optimization effect.

Validation: **10,422 passing native test invocations across 12 profiles**, **114 supplemental helper/view policy invocations**, plus **109 actual State protocol/identity checks under compiled policies**, for **10,645 passing invocations in total** and zero final failures. Native profiles reported 98 ignored invocations; helper/view policy checks reported 0, and actual State-path checks reported 0. Counts include repeated invocations across feature profiles, not unique tests. All native/policy/State-path receipts match the exact candidate commit and source inventory used by the build. The 114 helper/view checks cover five capture/witness helpers and twelve borrowed-view/factory tests under six nondefault single-version policies, plus borrowed tests under optimistic MVCC. A separate seven-case matrix reuses already compiled policy binaries to run the actual direct_mutator::tests State protocol and identity regressions: sixteen tests for each of the six single-version policies and thirteen under optimistic MVCC (109 invocations). This covers the new State post-validation/identity paths beyond the helper/view matrix; it does not qualify every language suite under every policy.

The two frozen pre-implementation model receipts passed **178 expected outcomes**: 76 safe, 65 intentional invariant-breaking controls, and 37 reachability witnesses. The initial offset_hoisted_view gate has 112 outcomes (46 safe, 48 negative, 18 witnesses) at `26223e7c3b3b9ab42319fefc8b5cc85b737d188f`; offset_post_only adds 66 (30 safe, 17 negative, 19 witnesses) at `b0d5b2f6e70e52067d2e4971d36dbd96c8b2e265`. Both receipts, raw logs and model/config/source hashes are verified. These finite component obligations are separate from native qualification and do not prove the composed Rust runtime.

**324/324 benchmark processes passed** their graph, values, alias, commit, collection and reopening oracles. Nine workloads × two visibility modes × three variants × six paired repetitions; CPU 14, 100 separate reads per path and 5,000 iterations per repeated batch. The build records matched guest/driver, compiler/sysroot and parser inputs. Measurements use a shared Linux host and local file-backed NVMe. The driver fixes the retained-graph collector and lock-based concurrency policy, with automatic GC disabled during timed reads. This is not an all-components performance matrix or an Optane/PMEM/device-I/O measurement.

Ratios are optimized-offset duration / comparison duration; lower is faster. Each range spans 18 workload/visibility paired medians, or 12 for nonzero-update totals. Trial min/max and cohort ranges are observed spreads, not confidence intervals or tail-latency guarantees.

| Operation | / baseline offset | / current object table |
|---|---:|---:|
| Warm scalar loop, one initial read cast | 0.708–0.927 | 1.432–2.369 |
| Reference-heavy alias loop | 0.911–0.997 | 0.810–2.997 |
| First alias after updates / seed control | 0.843–1.043 | 1.382–6.685 |
| Committed updates, native-call total | 0.989–1.016 | 1.135–1.213 |
| Store open before GC | 0.788–1.101 | 1.022–3.156 |
| Store open after GC | 0.958–1.015 | 0.556–1.541 |
| Warm scalar loop after reopening | 0.758–0.918 | 1.381–1.537 |
| Explicit GC, native-call total | 0.979–1.024 | 0.575–0.930 |

## Warm reads, visibility and alias paths

Single-version and MVCC are reported separately. Alias batches and first-use calls are distinct operations; a scalar-loop gain does not establish an all-path gain.

| Operation | Visibility | / baseline offset | / current object table | Slower cohorts (baseline / table) |
|---|---|---:|---:|---:|
| Warm scalar loop, one initial read cast | single | 0.708–0.885 | 1.432–1.631 | 0/9 / 9/9 |
| Warm scalar loop, one initial read cast | mvcc | 0.892–0.927 | 2.125–2.369 | 0/9 / 9/9 |
| Reference-heavy alias loop | single | 0.911–0.971 | 0.810–1.549 | 0/9 / 6/9 |
| Reference-heavy alias loop | mvcc | 0.965–0.997 | 2.520–2.997 | 0/9 / 9/9 |
| First alias after updates / seed control | single | 0.843–1.043 | 1.389–2.470 | 4/9 / 9/9 |
| First alias after updates / seed control | mvcc | 0.955–1.036 | 1.382–6.685 | 5/9 / 9/9 |
| Warm scalar loop after reopening | single | 0.758–0.874 | 1.428–1.537 | 0/9 / 9/9 |
| Warm scalar loop after reopening | mvcc | 0.886–0.918 | 1.381–1.471 | 0/9 / 9/9 |

Observed remaining slowdowns (paired median > 1, without a significance claim):

- single versus baseline-offset: First alias after updates / seed control: 4/9 cohorts, worst 1.043×; Committed updates, native-call total: 5/6 cohorts, worst 1.016×; Store open before GC: 2/9 cohorts, worst 1.101×; Store open after GC: 5/9 cohorts, worst 1.014×; Explicit GC, native-call total: 3/9 cohorts, worst 1.009×.
- mvcc versus baseline-offset: First alias after updates / seed control: 5/9 cohorts, worst 1.036×; Committed updates, native-call total: 2/6 cohorts, worst 1.007×; Store open before GC: 3/9 cohorts, worst 1.037×; Store open after GC: 3/9 cohorts, worst 1.015×; Explicit GC, native-call total: 7/9 cohorts, worst 1.024×.
- single versus object-table: Warm scalar loop, one initial read cast: 9/9 cohorts, worst 1.631×; Reference-heavy alias loop: 6/9 cohorts, worst 1.549×; First alias after updates / seed control: 9/9 cohorts, worst 2.470×; Committed updates, native-call total: 6/6 cohorts, worst 1.213×; Store open before GC: 9/9 cohorts, worst 2.724×; Store open after GC: 4/9 cohorts, worst 1.541×; Warm scalar loop after reopening: 9/9 cohorts, worst 1.537×.
- mvcc versus object-table: Warm scalar loop, one initial read cast: 9/9 cohorts, worst 2.369×; Reference-heavy alias loop: 9/9 cohorts, worst 2.997×; First alias after updates / seed control: 9/9 cohorts, worst 6.685×; Committed updates, native-call total: 6/6 cohorts, worst 1.175×; Store open before GC: 9/9 cohorts, worst 3.156×; Store open after GC: 4/9 cohorts, worst 1.520×; Warm scalar loop after reopening: 9/9 cohorts, worst 1.471×.

## Scope and tradeoffs

Cold first use now scans the full payload extent: work is linear in the number of payload blocks (plus cold shape/selection work), trading additional first-use certification for cheaper admitted projections. The campaign has small object/array fixtures and does not establish first-use scaling for large payloads. The first-alias row measures its whole guest operation, not an isolated full-scan cost.

Current object-table MVCC can read an existing decoded historical payload in RAM; direct offsets project the encoded physical representation retained by a native mapping. The table comparison therefore includes representation/history and runtime costs beyond address translation.

Scalar batches include one cast, guest arithmetic/control flow, transaction boundaries and amortized polls. They are not raw CPU field-load latency. Alias batches also include root/array work, permission casts and reference conversion. Recovery opens reuse the compiled module and do not evict the OS cache. Explicit-GC totals sum quiescent native calls and do not describe transaction-pause distributions.

Representative 128-parent / 64-update scalar results below divide the median whole batch by 5,000 checked iterations, in microseconds per iteration; this is an amortized batch measure.

| Visibility | Baseline offset | Optimized offset | Current object table |
|---|---:|---:|---:|
| single | 0.124216 | 0.087899 | 0.057032 |
| mvcc | 0.090684 | 0.082738 | 0.038693 |

![Warm scalar comparison](scalar-read-comparison.png)

Source and scope: [model gate](../2026-11-13-offset-hoisted-model.md), [post-only model gate](../2026-11-13-offset-post-only-model.md), [implementation](../2026-11-13-offset-hoisted-implementation.md). Full cohort results: [REPORT.md](REPORT.md), [pairs.json](pairs.json), [observations.csv](observations.csv), [headline.json](headline.json). Build and campaign receipts: [build.json](build.json), [completion.json](completion.json), [plan.json](plan.json), [host.json](host.json). Raw native/policy and measurement receipts/logs remain in the cache evidence directories recorded by this generator.

Reproduce from the frozen receipts with:

```sh
/home/shisoft/.cache/wasmtime-offset-chain-comparison-20261112/plot-venv/bin/python /home/shisoft/.cache/wasmtime-offset-hoisted-comparison-20261113/make_report-v2.py
```

The output directory must be fresh. Generator/input hashes and Matplotlib version are recorded in headline.json; final normalized output hashes are printed after generation.
