# Parallel marker batching: measured results

> **Removed 2026-11-24.** The `transaction-gc-batching-experiment` feature, its
> meter and `experiments/transaction-components/parallel-mark-batching/` were
> removed (`ee046b5ad8`); batched discovery is now the only path. The code
> (the benchmark, its README and `verify.py`) is at commit `0a68873009`. The
> four result files (`summary.json`, `validation.json`, `raw-evidence.tar.gz`,
> `artifact-sha256.json`) were restored unchanged from `0a68873009` into
> [`2026-11-14-parallel-mark-batching-results/`](2026-11-14-parallel-mark-batching-results/)
> on 2026-11-25; the archive's sha256 and its 309 member hashes match
> `artifact-sha256.json`.

Batching reduced parallel-marker wall time by **42.1% on the broad graph** and
**40.6% on the duplicate-heavy graph** at 1,024 nodes. Those gains are supported
by the paired bootstrap intervals in this local campaign. The complete public GC
call has **no consistent improvement across graph shapes**. This is an experimental
queue-batching implementation, not an implementation or measurement of a full Toggle Tree.

## Timings

Times are geometric means of eight paired trials per cell. Each node has a
separate reference array, so 1,024 nodes means 2,048 reachable objects. Positive
reduction means less elapsed time; negative means slower. The interval is a
10,000-resample paired bootstrap 95% interval, not an across-host guarantee.

| Shape | Nodes | Marker baseline → batched (ms) | Marker reduction, 95% interval | Full GC baseline → batched (ms) | Full GC reduction, 95% interval |
| --- | ---: | ---: | ---: | ---: | ---: |
| chain | 256 | 1.090 → 0.950 | 12.9% [-20.2, 32.9] | 176.4 → 172.5 | 2.2% [-1.5, 7.3] |
| chain | 1,024 | 3.367 → 2.696 | 19.9% [2.7, 31.8] | 434.6 → 444.0 | -2.2% [-5.7, 0.9] |
| broad | 256 | 0.837 → 0.560 | 33.1% [22.6, 41.7] | 196.0 → 189.5 | 3.3% [0.3, 6.2] |
| broad | 1,024 | 3.063 → 1.772 | 42.1% [22.6, 55.3] | 495.5 → 475.7 | 4.0% [0.4, 8.3] |
| duplicate | 256 | 2.030 → 1.204 | 40.7% [30.2, 49.5] | 418.4 → 403.4 | 3.6% [0.6, 7.0] |
| duplicate | 1,024 | 7.402 → 4.400 | 40.6% [23.5, 51.7] | 3293.4 → 3398.9 | -3.2% [-9.9, 1.4] |
| star | 256 | 0.610 → 0.527 | 13.5% [-12.7, 29.8] | 176.0 → 180.3 | -2.4% [-10.5, 4.0] |
| star | 1,024 | 1.465 → 1.355 | 7.5% [-11.7, 18.4] | 417.4 → 416.2 | 0.3% [-1.7, 2.4] |

## What the counters establish

At 1,024 nodes, publication/finalization lock acquisitions fall:

| Shape | Baseline | Batched | Reduction |
| --- | ---: | ---: | ---: |
| chain | 4,098 | 2,049 | 50.0% |
| broad | 11,266 | 2,049 | 81.8% |
| duplicate | 68,610 | 3,073 | 95.5% |
| star | 4,097 | 2,064 | 49.6% |

These counts exclude claim locks, condition-variable reacquisitions, cancellation
and result collection; they are not a count of every mutex acquisition. The
duplicate-heavy case also reduces IDs submitted to the shared seen set from
66,562 to 9,217. Counts match the independently derived exact graph formulas in
every accepted trial, and both modes discover the same number of input IDs.

## Interpreting the total-GC result

Baseline marking accounts for only about **0.2–0.8%** of total GC time in the
1,024-node cases. Durable import and the other capture/closing/cleanup work
dominate this fixture. Saving milliseconds in marking therefore does not
automatically save a comparable percentage of a GC call lasting hundreds or
thousands of milliseconds. The broad graph's observed 4.0% total-GC reduction
(interval 0.4–8.3%) exceeds its approximately 1.3 ms direct marker saving; the
remaining phase shift is not attributable to queue-lock removal from these data.
Cache/scheduling effects and shared-machine variation remain possible contributors.
For chain, duplicate-heavy and star at 1,024 nodes, the total-GC intervals include
zero. These results support faster marking on suitable graphs, not a general
end-to-end speedup claim or automatic production adoption.

## Method and validation

- Source base: `d330c132db02b68d8f4a3401f4e54fe9e8539714`; branch
  `research/parallel-mark-batching-2026-11-14`. Candidate source hashes and the
  exact patch are retained in the evidence archive.
- AMD Ryzen 9 9950X3D2; four distinct physical cores, CPUs 12–15, with four
  marker workers. FileBacked storage uses the local NVMe ext4 filesystem.
  Single-version visibility, object-table addressing and lock-based transactions.
- One release executable contains separately monomorphized baseline and batched
  worker loops. Each mode is selected before worker creation. Both include the
  same coarse timer and counters; these are instrumented timings. No per-edge
  clock or atomic measurement counter is used. Binary identity was checked
  before every invocation, and 935 compiler dependency source files were verified
  unchanged after the campaign.
- 128 accepted timed runs: four graph shapes × two sizes × eight paired trials
  × two algorithms. Eight separate warmups and development pilots are excluded.
  Every invocation uses a fresh process and storage directory; caches are not
  evicted. Compilation, setup and all validation are outside the timers.
- Workload order is deterministically shuffled; each cell has four baseline-first
  and four batched-first pairs. No case was discarded or substituted.
- Every accepted run checks all node IDs, lengths, edge targets and alias
  identities before GC, after GC and after opening a fresh Store, plus the exact
  mark count and independent checksum. All passed.
- Six targeted native tests pass in both A/B modes for both default table and
  offset/MVCC builds: **24 passing executions**. Coverage includes commit overlap,
  cancellation, join-before-reopen, repeated empty polls, manifest matching, and
  final-batch/empty-batch wakeups. An initial minimal-feature lib-test compilation
  failed on unrelated feature-gating errors; its log is retained, and the
  successful checks use the supported default-feature configuration.
- The earlier bounded TLA+ batching model passed all 14 expected checks during
  integration. Native implementation and performance are additional evidence;
  neither is a full Rust-memory-ordering or crash proof.

## Limits and reproduction

The Optane host was occupied by another Wasmtime run, so these measurements
did not compete with it. This local machine also had background activity;
load, CPU samples and the unchanged powersave/amd-pstate environment limit
interpretation of small wall-time differences. Recorded load averages were
29.72/28.62/21.50 at campaign start and 20.50/23.59/21.79 at completion.
Paired intervals characterize this sample and do not remove shared-host
confounding. Results are not Optane, raw PMem, cold-media, concurrent-mutator
or all-policy performance qualification. No persistent storage format changes.

Runnable benchmark and metric definitions: `experiments/transaction-components/parallel-mark-batching/README.md`
at commit `0a68873009` (removed from the tree).
[Machine-readable estimates](2026-11-14-parallel-mark-batching-results/summary.json)
and [validation counts](2026-11-14-parallel-mark-batching-results/validation.json).
[Raw evidence archive](2026-11-14-parallel-mark-batching-results/raw-evidence.tar.gz)
and [member hashes](2026-11-14-parallel-mark-batching-results/artifact-sha256.json)
preserve all 136 final invocation streams, pilots, native test logs, build/source
identity, plans, host metadata and raw sample rows. The archive has been reopened
and all 309 member hashes verified. Run `verify.py` (at `0a68873009`) against the extracted
`matrix-ryzen-v1` directory to re-audit the accepted rows and paired estimates.

The runtime candidate and benchmark remain isolated on the research branch;
the primary `transaction` checkout and its uncommitted files are unchanged.
