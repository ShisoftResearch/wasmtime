# Nonmoving offsets versus the moving object table

This compares direct offsets under the nonmoving collector (GCIP1 in-place
witness) with the object table under its copying collector (GCRL2), using
release builds on the Optane host. In the main fixture the table collector
copied its 4 live objects (82,272 bytes) in every trial, and offsets copied
none, so the comparison is moving against nonmoving. The pause-audit fixture
copied nothing on either side and measures fixed collector costs only.

The moving offset epoch (`transaction-gc-offset-moving`) was not measured.

## Results

Offset ÷ table, single-version, medians of 9 trials. Below 1× favors offsets.

| Metric | Offsets | Table | Ratio |
| --- | ---: | ---: | ---: |
| GC bytes written per cycle (writes) | 44.2 KB | 125.5 KB | 0.35× |
| GC bytes written per cycle (quiet) | 38.0 KB | 121.4 KB | 0.31× |
| Longest exclusive GC step (writes) | 810 µs | 864 µs | 0.94× |
| Longest exclusive GC step (quiet) | 652 µs | 651 µs | 1.00× |
| Read transaction during tracing, p50 | 7.8 µs | 4.4 µs | 1.77× |
| Write transaction during tracing, p50 | 719 µs | 597 µs | 1.20× |
| Bytes written per update | 415 B | 320 B | 1.30× |
| GC step p50 (writes) | 11.3 µs | 2.71 µs | 4.17× |
| GC step p95 (writes) | 50.3 µs | 25.7 µs | 1.96× |
| GC calls per cycle (writes) | 310 | 637 | 0.49× |
| Occupied after cycle (quiet) | 3.5 MiB | 4.5 MiB | 0.78× |
| Occupied after cycle (writes) | 11.5 MiB | 4.5 MiB | 2.56× |

MVCC builds are within a few percent of single-version on every row; read
transaction p50 is 6.1 versus 3.4 µs (1.79×). Full per-variant tables are in
[summary.txt](gc-policy-compare-2026-11-14/summary.txt).

Pause audit, single-version, medians of 3 trials (no copies on either side):

| Workload | Metric | Offsets | Table | Ratio |
| --- | --- | ---: | ---: | ---: |
| control | Cycle time | 6.01 ms | 7.00 ms | 0.86× |
| control | Longest closed-admission window | 3.53 ms | 4.62 ms | 0.76× |
| control | Control finalize | 2.18 ms | 1.87 ms | 1.17× |
| control | Slices | 183 | 509 | 0.36× |
| control | Reopen | 1.63 ms | 1.38 ms | 1.18× |
| 4,096 root slots | Cycle time | 6.18 ms | 7.10 ms | 0.87× |
| 4,096 root slots | Volatile GC before the cycle | 7.62 ms | 0.23 ms | 33× |
| 4,096 reachable records | Cycle time | 11.14 ms | 11.98 ms | 0.93× |
| 4,096 reachable records | Volatile GC before the cycle | 1.62 ms | 1.58 ms | 1.03× |

## Interpretation

- Nonmoving GC writes about a third of the bytes. The table writes copies and
  per-copy GCRL2 certificates; offsets write only the in-place witness. The gap
  should grow with the live set, which this fixture does not scale.
- The worst exclusive step is the same with and without copying in this
  fixture, so copying does not set it here.
- Old versions of live objects are retained. After 16 updates to one live
  object, offsets end 2.56× more occupied. The nonmoving collector protects
  every chunk holding any version of a live object (`chunk_has_live_direct_member`).
  The gap should grow with updates per live object until a moving epoch runs.
- Short transactions during tracing cost 1.77× the table's. The no-GC
  cold-transaction ratio from the read-path campaign is 1.43×, so tracing adds
  more on the offset side. This run does not attribute the difference.
- Offset GC steps are longer and fewer. Each admitted slice holds the mutator
  longer even though the audit cycle total is shorter.
- Volatile GC with 4,096 host roots and 4,096 table slots is 33× slower with
  offsets, while the reachable-records workload is at parity. The cost is tied
  to root slots holding 64-bit offset words. It is unprofiled.

## Limits

Both fixtures hold 4 live objects, so absolute numbers are mostly fixed costs.
Timing is wall clock per public call. A transaction "slowest" is the slowest
of 16 calls. GC and transaction bytes count successful writes to the
file-backed mapping, not device traffic. Occupancy is sampled between calls.
Retired bytes are gross chunk bytes and include reused capacity. The copy
counts come from a separate run whose test printed extra counters; timing
runs used the unmodified test.

## Reproduction

Host `shisoft-selene` (Xeon Platinum 8276M), CPU14, NUMA node 0, FileBacked
storage on Optane XFS fsdax. Source: `13434b84db` plus the uncommitted
read-path changes on `research/offset-poll-retain-2026-11-13`. Release
`cargo test -p wasmtime --lib` builds with default features (retained-graph
collector, lock-based CC), adding `transaction-mvcc` and/or
`transaction-address-offset` per variant.

[run.sh](gc-policy-compare-2026-11-14/run.sh) builds the four variants and runs
`retained_collector_baseline` (three invocations, alternating variants, three
trials each) and `gc_pause_audit` with `TMPDIR` on the fsdax mount.
[analyze.py](gc-policy-compare-2026-11-14/analyze.py) produces the summary.
Raw lines: [retained_collector_baseline.txt](gc-policy-compare-2026-11-14/retained_collector_baseline.txt),
[gc_pause_audit.txt](gc-policy-compare-2026-11-14/gc_pause_audit.txt),
[copy_counts.txt](gc-policy-compare-2026-11-14/copy_counts.txt).

Main fixture GC config: interleaved, `slice_bytes` 4096, `slice_work` 64,
`slices_per_batch` 4, `max_slices` 1. The copy-count run summed
`report.copied_objects`, `report.copied_bytes` and the maximum
`report.marked_objects` across the cycle's GC calls.

The 11-10 [collector baseline](2026-11-10-persistent-collector-selection-baseline.md)
is a debug build on a different host before forward chains; do not pool it
with these numbers.
