# Initial collector baseline, before latency fixes

All 360 measured trials completed on the Optane server: 288 natural-scheduling
and 72 full-scheduling trials, three repetitions per configuration. All exact
graph, identity, scalar and reopen checks passed. Warmups, calibration and
rejected attempts remain separate in `remote-results/`. This covers lock-based
concurrency only; it is not the requested final all-component comparison.

`analyze.py` validates the 360 results and 120 three-repetition groups and writes
`trials.csv`, `summary.csv` and `summary.json`. The frozen
`baseline-build-inputs.json`, build logs and per-phase metadata identify the
runtime base `8795edc61a`, original driver hashes and optimized remote builds.
Later driver or runtime changes do not retroactively change these inputs.

The backend is FileBacked on XFS DAX, with a 2-GiB log, eight-core NUMA-local
affinity, both visibility modes and both addressing modes. It is separate from
the CLWB-qualified native PMem paths described in `PMEM-RESULTS.md`.

Representative medians for natural scheduling with 64 application commits:

| Graph and addressing | Collector | GC interval, ms | GC plus all commits, ms | Longest unavailable window, ms |
| --- | --- | --- | --- | --- |
| 4,096 distinct nodes, table | Reference | 267.87 | 2,001.68 | 267.87 |
| 4,096 distinct nodes, table | Retained | 635.26 | 635.30 | 356.51 |
| 4,096 distinct nodes, table | Parallel | 609.23 | 609.27 | 358.27 |
| 4,096 distinct nodes, offsets | Reference | 558.52 | 17,990.31 | 558.52 |
| 4,096 distinct nodes, offsets | Retained | 8,445.10 | 8,445.16 | 2,393.84 |
| 4,096 distinct nodes, offsets | Parallel | 8,940.24 | 8,940.30 | 2,385.07 |
| 32,768 alias slots, offsets | Reference | 26.28 | 552.74 | 26.28 |
| 32,768 alias slots, offsets | Retained | 1,821.20 | 1,821.24 | 35.35 |
| 32,768 alias slots, offsets | Parallel | 263.73 | 550.28 | 31.52 |

Reference completes no application commits during its synchronous collection;
incremental collectors perform some or all between admitted calls. Compare the
matched-work column when drawing end-to-end conclusions. Offset root updates
republish the graph, making the application workload itself substantial.

The distinct-offset cases exposed roughly 1.3-second individual GC calls and
roughly 2.4-second consecutive closed-admission windows. These are real measured
limitations and motivated the staged source/capture work. The single-threaded
Retained algorithm also has substantial total overhead in several exclusive
workloads; the complete summaries retain it. Parallel is not uniformly faster
or lower latency than Reference.

Eight conservatively retained setup identities are permitted only for actual
interleaved offset commits. Every such case passed the additional untimed
exclusive precision collection and exact graph check after reopening. The
reported count is a liveness/precision oracle, not measured physical reclaimed
bytes. Process memory includes compilation/setup, logical counters are not
device traffic, and fresh-Store reopen does not imply cold hardware caches or
power-failure durability.

The final campaign must rerun on the qualified final source and include all
component dimensions and missing-integration coverage from `ALL-COMPONENTS.md`.
