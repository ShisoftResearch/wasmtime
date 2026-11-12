# Direct offset performance comparison

These are measured release-build results on local NVMe with checked file storage. They compare the complete runtime revisions: eager cascading copies at `19e61eb2c9` and the forwarding chain at `75394fa3c1`. They are not Optane or native PMem measurements.

The forward chain makes updates to the shared child 111.3-114.9x faster in the 1,024-parent/eight-commit cases. The cost shifts toward readers: after 64 committed updates, repeated reads through unchanged parent references are 10.2-12.0x slower. This is a strong write optimization for these shared graphs, not an across-the-board speedup.

## Update latency and read cost

Each row contains six matched old/new trials. Update latency is the mean native transaction call time within a trial, followed by the median across trials. The read column uses repeated parent-alias reads inside one current-snapshot transaction. It includes the guest loop and transaction boundary. Ratios are medians of paired ratios, rather than ratios of the displayed rounded medians.

| Visibility | Parents | Commits | Old ms/update | Chain ms/update | Update speedup | Old us/alias read | Chain us/alias read | Read slowdown |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Single version | 1 | 1 | 17.041 | 13.138 | 1.29x | 19.71 | 35.27 | 1.94x |
| Single version | 1 | 64 | 17.798 | 13.778 | 1.28x | 19.34 | 227.44 | 12.02x |
| Single version | 128 | 1 | 130.876 | 13.166 | 9.73x | 18.20 | 34.40 | 1.96x |
| Single version | 128 | 64 | 135.239 | 14.047 | 9.73x | 18.46 | 206.11 | 11.26x |
| Single version | 1024 | 1 | 1519.381 | 14.355 | 105.85x | 19.41 | 39.17 | 1.90x |
| Single version | 1024 | 8 | 1524.943 | 13.848 | 111.28x | 19.48 | 52.85 | 2.90x |
| MVCC enabled | 1 | 1 | 17.066 | 14.139 | 1.20x | 22.41 | 41.21 | 1.85x |
| MVCC enabled | 1 | 64 | 17.567 | 13.588 | 1.28x | 21.10 | 215.57 | 10.23x |
| MVCC enabled | 128 | 1 | 132.567 | 13.525 | 9.60x | 23.14 | 39.12 | 1.81x |
| MVCC enabled | 128 | 64 | 135.243 | 13.689 | 9.85x | 22.44 | 224.98 | 10.42x |
| MVCC enabled | 1024 | 1 | 1515.065 | 14.017 | 108.95x | 22.19 | 39.91 | 1.80x |
| MVCC enabled | 1024 | 8 | 1534.686 | 13.361 | 114.86x | 21.40 | 55.87 | 2.73x |

A greater update speedup favors the chain. A greater read slowdown favors the old implementation. The scalar read result and every parent/child identity were checked; a faster incorrect result is rejected.

![Update speedup and read slowdown](comparison.png)

## Why the costs move between writes and reads

The eager implementation republishes persistent objects and roots to rewrite their stored offsets. The chain publishes changed objects while leaving incoming references unchanged. This removes cascading publication work from updates.

The current chain reader selects a version on each unstaged persistent scalar request. Selection first follows successors from the supplied offset to the tail, resolving and validating each successor, and allocates fresh cycle-detection sets. It then checks visibility and walks backward if necessary. There is no read-resolution memoization or path compression in this implementation. Even repeated reads inside one transaction repeat resolution; that transaction amortizes the host boundary, not the successor walk.

These source facts make repeated navigation a concrete optimization target. They do not apportion the measured cost between traversal, authentication, allocation and other runtime work: no per-link profiler was collected, and committed-update count is not a measurement of physical chain length. The comparison covers the whole revision difference, including its durability and identity machinery.

Relevant source: new `transaction/state/direct_chain_read.rs` and `transaction/persist/direct_address.rs`; old `transaction/state/direct_refs.rs` and `transaction/persist/direct_graph.rs`, under `crates/wasmtime/src/runtime`.

## Reopening and completed GC

Reopening uses a fresh Store with an already compiled Engine/Module and warm OS caches. GC is quiescent, nonmoving RetainedGraph, run to completion after reopening. Host aliases are released before GC. These columns are separate from update/read timings.

| Visibility | Parents | Commits | Old reopen ms | Chain reopen ms | Old completed GC ms | Chain completed GC ms |
|---|---:|---:|---:|---:|---:|---:|
| Single version | 1 | 1 | 1.813 | 6.299 | 50.108 | 50.443 |
| Single version | 1 | 64 | 3.200 | 11.852 | 163.223 | 119.998 |
| Single version | 128 | 1 | 2.398 | 2.584 | 167.448 | 184.563 |
| Single version | 128 | 64 | 15.959 | 12.287 | 347.473 | 247.071 |
| Single version | 1024 | 1 | 6.762 | 15.607 | 1062.923 | 1077.413 |
| Single version | 1024 | 8 | 17.648 | 15.158 | 1122.704 | 1051.774 |
| MVCC enabled | 1 | 1 | 1.991 | 2.179 | 50.799 | 50.813 |
| MVCC enabled | 1 | 64 | 3.176 | 11.600 | 165.281 | 119.030 |
| MVCC enabled | 128 | 1 | 2.636 | 11.461 | 175.171 | 186.913 |
| MVCC enabled | 128 | 64 | 17.087 | 12.308 | 347.260 | 255.590 |
| MVCC enabled | 1024 | 1 | 6.089 | 14.659 | 1055.209 | 1073.676 |
| MVCC enabled | 1024 | 8 | 16.948 | 14.784 | 1100.044 | 1086.504 |

## Storage accounting

Both variants use the same 512 chunks of 512 KiB (256 MiB region capacity), with automatic GC explicitly disabled on every Store. Logical file-length growth is not write traffic: preallocated capacity hides record activity. Linux process `write_bytes` deltas below are writeback accounting during the update loop; they are not application-record bytes, NVMe device traffic, or PMem flush counts.

| Visibility | Parents | Commits | Old accounted KiB/update | Chain accounted KiB/update |
|---|---:|---:|---:|---:|
| Single version | 1 | 1 | 56.00 | 164.00 |
| Single version | 1 | 64 | 56.00 | 41.94 |
| Single version | 128 | 1 | 600.00 | 164.00 |
| Single version | 128 | 64 | 600.00 | 41.94 |
| Single version | 1024 | 1 | 7920.00 | 164.00 |
| Single version | 1024 | 8 | 7920.00 | 55.50 |
| MVCC enabled | 1 | 1 | 56.00 | 164.00 |
| MVCC enabled | 1 | 64 | 56.00 | 41.94 |
| MVCC enabled | 128 | 1 | 600.00 | 164.00 |
| MVCC enabled | 128 | 64 | 600.00 | 41.94 |
| MVCC enabled | 1024 | 1 | 7920.00 | 164.00 |
| MVCC enabled | 1024 | 8 | 7920.00 | 55.50 |

## Verification and scope

- All 144 measured processes passed their native correctness checks and independent report validation. Each verified the initialized graph, updates and reads, pre-GC reopening, completed GC, and post-GC reopening.
- The workload has distinct unchanged parents sharing one child; each update is a separate committed transaction. One scalar tag per parent proves distinctness. The initial scalar is 7 and the final scalar is 7 plus the committed-update count.
- Reads include the first persistent-parent path after writes, the pre-update host alias, 100 separate alias transactions, 100 separate direct transactions, and 2,000 repeated reads of each path inside a transaction. The first persistent-parent path runs before other validation; the later host-alias read is not independently cold.
- Both visibility profiles read the latest committed value. They do not benchmark a pinned old MVCC snapshot, concurrent writers, moving GC, or process/power failure.
- Compilation, instantiation, seeding, warmup, host-handle lookup and graph oracles are excluded from native call timing. Commit completion and mandatory commit maintenance remain inside update timing.
- Trials alternate AB/BA order within shuffled configuration rounds. Measurements are pinned to CPU 14; the machine has unrelated workloads and no exclusive core reservation. Raw paired spreads are retained; six trials do not establish tails or production service-level bounds.
- The first attempt used 64 chunks and stopped on an actual contiguous-capacity error in `mvcc-p1-u64-r1-new`. Its failure and six passing observations are retained in `measured-v1`; none contributes to this report. Both variants were then given 512 chunks and every measured trial restarted in `measured-v2`.
- No runtime patch, private measurement hook or legacy-format adapter was added. The same driver, guest fixture and lockfile were compiled against both runtime trees with the same optimized settings. The source and binary bindings are in the build receipt; the currently running Optane matrix is a separate experiment.

## Reproduction and evidence

Campaign: `/home/shisoft/.cache/wasmtime-offset-chain-comparison-20261112/measured-v2`. [Verified metric summaries](summary.csv), [individual paired observations](pairs.csv), and [input bindings](inputs.json). The source package provides `compare.py build`, `compare.py run`, and this `report.py` generator. The raw campaign preserves every command, stdout, stderr, correctness receipt and storage directory.
