# Concurrent persistent GC

`ParallelSnapshot` traces captured persistent objects on background workers.
Enable `transaction-gc-parallel` and select
`TransactionPersistentCollector::ParallelSnapshot` in
`TransactionComponentConfig`. Set `interleave_transactions: true` for
transactions to run during tracing. Set a positive `max_slices` for bounded
manual polling or configure an automatic schedule.

| Build | Default checked collector | Other selection |
| --- | --- | --- |
| `transaction-gc-retained` only, including ordinary default builds | RetainedGraph | |
| `transaction-gc-parallel` only | ParallelSnapshot | |
| Both features | RetainedGraph | ParallelSnapshot |
| Neither feature | | Checked file storage reports an unavailable collector |

Both features forward from the workspace root to the Wasmtime library.
ParallelSnapshot supports object-table and in-place direct-offset addressing
with single-version or MVCC transactions. The parallel selection is unavailable
in moving-offset builds. The retained collector supports the existing
moving-offset feature.

- [Astra’s design and shared lifecycle](DESIGN.md)
- [TLA+ evidence and reproduction command](RESULTS.md)
- [Model](ParallelSnapshot.tla) and [machine-readable check results](evidence-final/report.json)
- [Optimization ledger and full transaction-blocking intervals](OPTIMIZATION.md)

## Latency comparison

Debug build on ext4/NVMe. Each of three runs per collector used a fresh
object-table Store, a 65,536-element array, 16 scalar commits in the admitted
window, and a one-slice host GC budget. Workers could trace while the guest
calls ran. Timing columns are medians of the three per-trial measurements.

| Collector | Guest commit p50 | Admitted GC poll p95 | Longest reported exclusive step | Drain after writes |
| --- | ---: | ---: | ---: | ---: |
| RetainedGraph | 12.61 ms | 74.61 ms | 34.80 ms | 18.18 s |
| ParallelSnapshot | 12.31 ms | 0.096 ms | 33.98 ms | 0.50 s |

This workload has many array edges to the same object. The result measures
one host and fixture. The full exclusive closing interval can be longer
than an individual step. [Raw trial measurements](latency.json)

```sh
cargo test -p wasmtime --features transaction-gc-parallel --lib -- \
  parallel_gc_latency_comparison --ignored --nocapture --test-threads=1
```

Set `TMPDIR` to a directory on the filesystem being measured.

## Native verification

| Build | Selected tests passed |
| --- | ---: |
| Both collectors, object table, single-version | 19 |
| Both collectors, object table, MVCC | 19 |
| Both collectors, in-place offsets, single-version | 19 |
| Both collectors, in-place offsets, MVCC | 19 |
| Retained only, default | 16 |
| Retained only, moving offsets | 26 |
| Parallel only | 4 |
| Neither collector | 1 |

Tests held two real marker jobs while the guest committed a root replacement
and aborted a write. They checked nonblocking polling, cancellation on Store
drop, automatic scheduling, and reopen. Subprocess crash tests exercised a
durable partial import, completed E, and both sides of the F seal. Focused
recovery tests also swapped same-module sidecars in both directions and
checked that each collector rejected the other's unfinished cycle. The
following filters run the selected suites in applicable builds.

```text
parallel_gc_
interleaved_gc_
transaction::components::tests
automatic_gc_sustained_calls
direct_gc_interleaving
moving_offset_gc
```
