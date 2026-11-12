# Scoped offset-read optimization results

The scoped reader substantially reduces read cost while retaining the physical-reference checks. Object-table addressing remains faster in these warm workloads.

Across all 18 visibility/workload groups, the median matched repeated-alias duration is **76.6–77.9% lower** than the already-shortened offset baseline. Zero-update current-child controls improve **74.1–76.0%**. These ranges compare group medians; they are not confidence intervals.

## Representative results

128 parents; microseconds per loop iteration. Each value is a median of six trials, each containing 5,000 iterations in one transaction. This includes guest casts, permission/runtime work, loads and loop/checksum work.

| Read | Visibility | Updates | Baseline offset | Optimized offset | Object table | Matched optimized / table |
|---|---|---:|---:|---:|---:|---:|
| Current child | MVCC | 0 | 9.769 | 2.532 | 0.391 | 6.466× |
| Current child | Single version | 0 | 8.312 | 2.001 | 0.451 | 4.412× |
| Persistent alias | MVCC | 64 | 41.086 | 9.280 | 1.580 | 5.831× |
| Persistent alias | Single version | 64 | 37.743 | 8.542 | 2.059 | 4.159× |

The zero-update graph has one published child version. Its pointer is current, so the remaining gap cannot be explained solely by stale-version forwarding. These are warm seeded-version controls, not cold-storage loads.

[Full tables, spreads, accounting and scope](REPORT.md). [Machine-readable paired comparisons](pairwise_summary.csv).

![Native comparison](comparison.png)

## What changed

- Cache the native source adapter for the immutable backend lifetime of a durable log; keep published geometry fresh for every read scope and refresh complete extents after supported growth.
- Borrow actual User admission and retain a source lease while reading each record. Reuse immutable framing, auxiliary metadata and exact membership certificates only within that protected scope.
- Validate every newly touched native block after pinning; retain four exact block facts per record. Wider reads validate missing blocks, and eviction causes revalidation.
- Use fixed stack buffers for small headers, words and value slots. Pass the initially resolved record into selection rather than resolving it again.
- Load forward cells and shared commit decisions fresh. Reacquire native mapped-byte locks for every copy; cache no raw mmap pointers.

The strict GC/retained-pin read API, durable format, reference ABI and component selection remain unchanged. This adds no ObjectId-to-address directory, global payload cache or persistent metadata. The original conditional forwarding-hint protocol still applies.

## Validation

**66 focused model checks** passed their expected outcomes before implementation. Astra reviewed actual model sources and hashed results, then reviewed the implementation. The native result is **10,150 passed, zero failed** across eight profiles, with 98 existing ignored cases unchanged:

| Profile | Passed | Failed | Existing ignored |
|---|---:|---:|---:|
| library-offset-mvcc | 2734 | 0 | 25 |
| library-offset-single | 2566 | 0 | 24 |
| library-table-mvcc | 2476 | 0 | 25 |
| library-table-single | 2332 | 0 | 24 |
| native-nonmoving-single | 10 | 0 | 0 |
| native-nonmoving-mvcc | 12 | 0 | 0 |
| native-moving-single | 9 | 0 | 0 |
| native-moving-mvcc | 11 | 0 | 0 |

Native regressions cover exact session identity, foreign admission, stale generation, cached-ID mismatch, object/auxiliary bounds, canonical geometry, source rebinding, complete durable tails, newly touched corrupt blocks, cache eviction/revisit, real mapping growth, fresh forward cells, old snapshots and a maximum of three navigation leases. Existing permissions, identity, GC and recovery suites also pass.

All **324 benchmark processes** passed full graph/field validation, host-alias checks, repeated-read checksums, GC completion and two reopen stages. Zero-update rows have no timed update samples or fabricated write latencies. The common harness also passed its synthetic validator/overlay tests.

The ledger preserves early fixture failures and the discarded first build freeze in the evidence archive. The production review found a canonical-geometry validation gap, which was fixed before qualification. See the [implementation ledger](../2026-11-12-offset-read-fastpath.md).

## Profiling and remaining cost

A separate matched read-heavy MVCC profile used 128 parents, one update, 100 separate read calls and 100,000 repeat iterations per path, through the same frozen common harness. Both native contracts passed and both profiles reported zero lost samples. The baseline has about 2,000 samples and the optimized run 456; these are approximate whole-process self-sample shares, not isolated field-load costs or precise attribution percentages.

| Self-sample group | Baseline | Optimized |
|---|---:|---:|
| Mapped GC read/block-metadata routines | 23.65% | 0.21% |
| Mapped-slice callback | 16.50% | 12.71% |
| malloc/free | 9.46% | 1.54% |
| Source-lease acquisition | 3.94% | 15.42% |

The lease percentage is a share of a much smaller run; its larger percentage does not establish an increase in absolute lease cost. The old mapped-GC read path and tiny allocation traffic cease to dominate User reads. Physical admission/leases, mapped-byte access, fresh geometry and record authentication remain significant.

The table path selects `slot.current_record` and projects using admitted record framing (`ObjectTable::current_read_snapshot`, `TxObjectHeap::read` / `with_record_range`). It can still borrow payload bytes from a persistent mapping; this is not evidence that every table payload is copied into RAM. The offset path authenticates a physical reference for each scoped runtime operation and then performs visibility/navigation checks. Even a current pointer pays that authentication cost. The remaining difference is therefore a complete-runtime read-path difference, not a measurement of address arithmetic alone.

A further optimization direction is sharing a validated read operation across adjacent permission-cast/load helpers. Extending proof lifetime across those boundaries needs its own GC/lifetime argument; this batch does not weaken physical checks to obtain a lower timing.

## Writes, measurement limits and reproducibility

Matched update-duration medians range from 0.976 to 1.022 times baseline (-2.4% to +2.2%). Update spreads are wide; this batch establishes a read improvement, not a durable-write speedup. Linux process write accounting is retained in the full report and is not physical PMEM traffic or a count of cache-line writes.

Baseline source: `025987b94eb02aeccfe15a88aff9ccd4fc9756cc`. Optimized and table source: `cda1f346c368e7737be2b3fe2d5324cf800f0232`. All six binaries use identical locked harness/guest inputs and the same parser checkout. The controller verifies source and common-input guards.

The campaign covers `1:0, 1:1, 1:64, 128:0, 128:1, 128:8, 128:64, 1024:0, 1024:8` parents/updates, both visibility modes and all three variants, with six matched repetitions and rotating/reversed variant order. It uses file-backed local NVMe storage, CPU 14 pinned but not reserved, 512 native blocks (256 MiB) per Store, automatic GC disabled, and quiescent nonmoving RetainedGraph GC for the performance stage. Other collector/relocation combinations are covered by correctness profiles, not claimed as measured GC-performance matrices here. This is separate from the Optane campaign.

Astra independently recomputed the final paired medians, verified all 324 case evidence hashes and qualification totals, and reviewed the source explanation and profiling caveats. No claim blocker remained. Archive packaging is verified separately against every embedded member hash.

The [native evidence index](native-evidence-index.json) binds compressed native logs, raw benchmark JSON, exact inputs, model evidence, profile commands and all result hashes. Large binaries, stores and `perf.data` remain in the cache with binary/profile hashes; the evidence archive excludes those large artifacts. [Bundle hashes](bundle.json) bind the report outputs.

Reproduce from the standalone [comparison harness](../../../experiments/transaction-components/offset-chain-comparison/README.md), using a fresh output directory. Exact executed commands and host-load observations are retained in the archive.
