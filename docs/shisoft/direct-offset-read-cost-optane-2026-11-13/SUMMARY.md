# Optane server read-cost results

Measured on shisoft-selene, CPU14/NUMA0, checked FileBacked on Optane XFS DAX.

| One initial cast, 64 setup updates | Offsets ns/read | Table ns/read | Offset/table |
|---|---:|---:|---:|
| single, fresh | 251.03 | 195.68 | 1.283 |
| mvcc, fresh | 233.11 | 139.54 | 1.671 |
| single, recover | 234.37 | 192.44 | 1.218 |
| mvcc, recover | 232.81 | 194.19 | 1.199 |


The end-to-end comparison includes wrappers, scalar decoding, cached-view coordination, polls/refills and transaction boundaries. It is not raw load latency.

Fast protected admission helper: 4.65 ns; hot direct encoded scalar helper: 31.18 ns. These helpers are nonadditive.

Two-second uninstrumented scalar medians: offsets/table single 153.42/122.24 ns; MVCC 141.58/81.35 ns. The matched duration/counter control is shown separately.

See [REPORT.md](REPORT.md), [ASPECTS.md](ASPECTS.md), [SNAPSHOT.md](SNAPSHOT.md) and [EVIDENCE.md](EVIDENCE.md) for complete scope and evidence.
