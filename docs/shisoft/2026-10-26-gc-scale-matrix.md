# Saved MVCC increasing-scale measurements

Outcome: {'status': 'complete', 'completed_cells': 18, 'planned_cells': 18, 'measurement_rows': 54, 'scenario_summaries': 18}

Binary SHA-256: `eeb4be9fdbf47836fa135fd59b7da048d7aae7c08098c6407ee1ed7f1ab608d4`. User-supplied source label: `3afb30f730`. Verified binary build commit and original build command are unknown (null). The manifest provides only executable path/hash. Execution-time HEAD and tracked patches are separately saved; parent edits are not attributed to this executable.

Compiled relevant features: `std, runtime, cranelift, wat, gc, gc-copying, gc-drc, gc-null, transaction, transaction-mvcc, transaction-cc-lockbased`. Full compiled feature enumeration is null. Debug assertions and effective configuration are in every ledger header. No Cargo invoked; execution environment is recorded separately from unknown original build environment.

Protocol: 18 planned fresh-process cells, ascending sizes 32/128/512, six canonical cases, seed 1, three measured rounds after one setup collection. Few updates=2, large array factor=16, initial capacity=256 x 512 KiB blocks. GC defaults: slice bytes=65536, work=1024, slices/batch=8, metadata work=16384, no metadata cache cap, no maximum slices. Each recorded round passed values, roots, identity and reopen validation. Timings are descriptive single observations, not confidence intervals.

Storage was /tmp tmpfs; msync/fence observations measure application operations on this filesystem, not physical device traffic. Logical file capacity and allocated blocks are not write counts. Temporary images are removed by the existing harness; logs, ledgers and exact argument/environment records are retained.

Each table row sums the three measured GC rounds (setup excluded). Whole-scenario counters separately include setup, mutations, validation, close and reopens. Do not add GC and scenario counts. Payload is encoded durable GC metadata, excluding copied object records and framing; copy bytes are separate. Retired counts are events, not deduplicated chunks or bytes. Live is resident ObjectTable count after each reopen. HWM is the maximum sampled whole-process cumulative HWM, including engine/workload setup and all rounds; it is not GC-specific peak.

| Case | Nodes | Process seconds | GC ms | Metadata bytes | GC application write bytes | Copy bytes | Retired events | Live objects by round | Final allocated file bytes | Process HWM MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|
| unchanged_heap | 32 | 0.166 | 61.083 | 76374 | 80790 | 0 | 0 | [33, 33, 33] | 1699840 | 78.17 |
| few_updates | 32 | 0.168 | 58.474 | 76374 | 80790 | 0 | 0 | [33, 33, 33] | 1703936 | 77.79 |
| root_removal | 32 | 0.139 | 39.946 | 76374 | 80790 | 0 | 0 | [22, 12, 2] | 1724416 | 77.45 |
| churn | 32 | 0.239 | 82.366 | 76374 | 80790 | 0 | 0 | [33, 33, 33] | 1781760 | 77.62 |
| large_roots | 32 | 0.193 | 61.283 | 77886 | 82302 | 0 | 0 | [33, 33, 33] | 1708032 | 80.95 |
| large_array | 32 | 0.705 | 61.941 | 76374 | 80790 | 0 | 0 | [33, 33, 33] | 1712128 | 77.43 |
| unchanged_heap | 128 | 0.440 | 173.779 | 76374 | 80790 | 0 | 0 | [129, 129, 129] | 1716224 | 77.59 |
| few_updates | 128 | 0.446 | 174.025 | 76374 | 80790 | 0 | 0 | [129, 129, 129] | 1716224 | 78.04 |
| root_removal | 128 | 0.338 | 103.679 | 76374 | 80790 | 0 | 0 | [86, 44, 2] | 2056192 | 78.29 |
| churn | 128 | 0.895 | 360.929 | 125514 | 195794 | 12000 | 1 | [129, 129, 129] | 2887680 | 78.83 |
| large_roots | 128 | 0.534 | 181.309 | 82494 | 86910 | 0 | 0 | [129, 129, 129] | 1736704 | 86.45 |
| large_array | 128 | 7.158 | 187.484 | 76374 | 80790 | 0 | 0 | [129, 129, 129] | 1757184 | 77.99 |
| unchanged_heap | 512 | 1.921 | 682.673 | 223794 | 234690 | 0 | 0 | [513, 513, 513] | 1974272 | 79.18 |
| few_updates | 512 | 1.917 | 680.395 | 223794 | 234690 | 0 | 0 | [513, 513, 513] | 1974272 | 78.85 |
| root_removal | 512 | 1.674 | 472.015 | 125514 | 132378 | 0 | 9 | [342, 172, 2] | 4587520 | 80.79 |
| churn | 512 | 5.337 | 1819.995 | 248364 | 975180 | 134880 | 29 | [513, 513, 513] | 8888320 | 90.68 |
| large_roots | 512 | 2.330 | 709.482 | 249426 | 260970 | 0 | 0 | [513, 513, 513] | 2072576 | 110.71 |
| large_array | 512 | 102.526 | 2803.874 | 446028 | 467104 | 0 | 0 | [513, 513, 513] | 2437120 | 80.18 |

Unsupported: sparse numeric IDs (churn does not establish sparsity); a distinct multi-node-cycle workload (self-cycles are exercised in all cases); device bytes; filesystem-operation totals; other backends; GC-component peak memory/allocations; live/free/retired bytes; retained-obsolete bytes. Those quantities remain explicit null in summary/provenance or original ledger. Counts and payload sizes are not substitutes for them. All counter/registry overflows and DAX exclusions checked zero.

Retirement/control history is currently unbounded. These short runs establish neither storage boundedness nor long-run steady-state behavior. No extrapolation beyond these sizes/rounds.

Artifacts: `execution.log`, per-cell `*.command.json` and `*.log`, schema-4 `*.jsonl`, `summary.json`, `rounds.csv`, `provenance.json`, original executable manifest, pinned executable, source snapshots/diffs, copied validator, execution/summarization scripts. The scripts use subprocess argument arrays.

Parent provenance check: the pinned executable hash also matches the MVCC binary in [the tested runtime evidence](gc-evidence/2026-10-26-control-copy-oracle-runtime.json), which records its build/test command and tested source hashes. That binary predates the commit and two formatting-only changes; the commit label is not an embedded build identifier. Parent revalidated all 18 ledgers and all 71 artifact hashes.
