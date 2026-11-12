# Offset shortening: result and tradeoffs

Shortening is implemented and passes the model gate and native verification.
It substantially reduces repeated-read cost after many updates. **Object-table
addressing remains much faster for these reads in this implementation.**

This campaign ran on shared local NVMe, pinned to CPU 14 without reserving it.
All **216 measured processes** passed, using six matched repetitions of each
workload, both visibility modes, and all three variants. A separate six-process
smoke campaign passed. These are file-backed results, not Optane/PMEM results.

## Representative comparison

With 128 distinct parents sharing one child, after 64 separately committed
updates, repeated alias-loop iterations inside one current-snapshot transaction
cost the following. Values are medians across six trials, in microseconds per
iteration; they include the guest loop and runtime operations.

| Visibility | Unshortened offsets | Shortened offsets | Object table |
|---|---:|---:|---:|
| MVCC | 210.29 | 46.91 | 2.12 |
| Single version | 197.80 | 39.06 | 2.31 |

For these rows, matched repeated-read speedups over unshortened offsets are
4.79× and 4.99×. Shortened iterations still take 21.64× and 17.82× as long as
object-table iterations. Ratios use matched trials, not the rounded medians.

Across all 64-update cases, repeated-read duration falls 79–82% versus
unshortened offsets. After only one update, it rises 8–17%. First reads are
different: the 64-update MVCC cases become 26–30% slower, while their
single-version counterparts improve 56–60%. Thus this is a repeated-read
optimization for longer histories, not a universal read improvement.

Committed-update timings are mixed against unshortened offsets: workload-level
paired medians range from about 5% lower to 14% higher, with observed ranges
crossing parity. Against object table, shortened updates take 5–26% longer.
Quiescent RetainedGraph collection takes 6–41% less time than table in this
campaign; this compares whole profiles and does not isolate shortening's effect.

## Write footprint matters

Long-history post-update read phases typically add **128 KiB of Linux
`write_bytes` accounting** with shortening, versus zero in the other variants.
For single-version/128-parent/64-update, update accounting is 165.94 KiB per
commit, versus 41.94 unshortened and 32.00 with table addressing.

Those are process accounting counters, not physical device traffic, record bytes
or flush counts. The hint write issues no required flush or durable log record,
but it can dirty mapped pages. This cost matters for our sequential-write and
minimal-write goals. Zero logical file growth only reflects preallocated
capacity. Process RSS does not isolate certificate or object-table heap size.

## What is implemented

Live reads conditionally shorten a nonzero forward cell to an authenticated
later member of the same current chain. Immutable predecessors remain intact
for old snapshots and pending/aborted versions. Recovery ignores saved hints and
reconstructs direct-to-tail routes. Unchanged GC checkpoints preserve exact
certificates; exclusive normalization installs fresh epochs and topology.
Detached E is rejected by live selection. Shortening does not authorize freeing
skipped versions, introduce an object-ID-to-address fallback, or change the
object-table MVCC chain.

The [native qualification](../offset-shortening-native-2026-11-12/README.md)
records **10,112 passed, zero failed, 98 existing ignores**. The model gate has
15 bounded safety checks, 21 expected mutant failures and 28 witnesses; parent
independently reran 19 critical checks. These are not an unbounded proof.

## Reading the evidence and continuing

- [Full tables and scope](REPORT.md), including first/repeated/reopened reads,
  updates, GC, accounting and memory. Min/max ranges are not confidence intervals.
- [Figure](comparison.png), [variant summaries](summary.csv), and
  [matched comparisons](pairwise_summary.csv).
- [Evidence archive](native-evidence.tar.gz) and
  [member/hash index](native-evidence-index.json): all raw results, receipts,
  host/build manifests, common compiled inputs, and analysis sources. Copied
  binaries and generated stores remain in the cache paths recorded by the
  manifests; they are not in the archive.
- [Implementation and research log](../2026-11-12-offset-shortening-implementation.md).

The next direct-read step is profiling physical authentication, pinning, mapped
reads and registry checks before choosing another optimization. Less frequent
or RAM-only shortcut updates merit a separate design/measurement experiment for
the write footprint. No claim here establishes a component-level cause or an
overall workload winner.

The separate Toggle Tree-inspired GC frontier work remains at design/model
stage: its first candidate batches queue discoveries and passed 14 model checks.
It is not integrated or benchmarked by this campaign. Pinned-old-snapshot
performance, concurrent/moving GC timing, huge heaps and PMEM also remain outside
this measured scope. The frozen Optane component campaign was not changed.
