# Measured direct-offset read costs

Local exploratory results; the performance baseline is being rerun on the Optane server.

Current implemented path, five repeated processes on a pinned CPU with warm file-backed storage mappings.

| Scalar read, one initial cast | Offsets | Object table |
|---|---:|---:|
| single, fresh | 82.94 ns | 54.60 ns |
| mvcc, fresh | 79.28 ns | 35.10 ns |
| single, recover | 76.83 ns | 53.28 ns |
| mvcc, recover | 78.94 ns | 54.27 ns |

The remaining cost spans orchestration, builtin/result marshalling, codec work and refills. Warm scalar offset samples put about 28% in combined cached-read orchestration, 22–26% in builtin dispatch/return marshalling and 16–22% in value codecs/ABI checks. Individual inlined checks remain bundled.

- Fast live-admission kernel: **about 1.06 ns** with a real permit. This is not the entire read barrier.
- Hot direct scalar decoder kernel: **17.02 ns**; encoded table decoder: **12.22 ns**; decoded Rust projection: **2.28 ns**, in the same offset-feature binary.
- MVCC global-get/cast/read every iteration: **985.35 ns**, including about one leased frame materialization per iteration. Fetch/cast once: **79.28 ns**.
- Full physical selection after 64 updates: **21.45 us** for an old registered cut versus **0.86 us** for the current cut. Counts establish 64 versus zero predecessor hops. Cached field hits avoid repeating this selection.

Standalone helpers are not additive parts of the endpoint. Primary timings, counter runs, hardware sampling and kernels are separate.

All 723 qualified main measurement processes and 182 snapshot supplement cases passed their native oracles. The 105-case main smoke suite and snapshot corrupted-result checks are recorded separately. 28 earlier multiplexed memory-counter runs are excluded and preserved in the research trail. Final hardware profiles have zero lost/throttled samples.

Read [REPORT.md](REPORT.md), [ASPECTS.md](ASPECTS.md), [SNAPSHOT.md](SNAPSHOT.md), and the linked raw-evidence bundle for scope, all ranges and reproduction. The segment-owned redesign remains unimplemented.
