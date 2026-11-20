# Evidence: ParallelSnapshot under offset-moving (item E)

These results back the "Item E" section of
[the moving offset GC note](../../2026-11-10-moving-offset-gc.md#item-e-parallelsnapshot-under-offset-moving).

## Sources

- **new**: branch `feat/parallel-offset-moving-2026-11-20`. Library code as of
  `f47b4e8867`; later commits change only tests and docs.
- **base**: `c5d3538062`.
- The driver is
  [`experiments/transaction-components/gc-comparison`](../../../../experiments/transaction-components/gc-comparison/README.md),
  run unchanged with `--release --locked`, `RUSTFLAGS=-C target-cpu=native`
  and `nightly-2026-07-03`. Features: none (`table`), `offsets`, and
  `moving-offsets`. Build commands are in `scripts/pso-bench-build.sh`.
- Host: Genoa (192 cores, no PMEM). Data directory on a real NVMe ext4
  filesystem (`/dev/nvme2n1p2`), not tmpfs. The driver is pinned with
  `taskset -c 0-31`.
- Other agents' cargo test suites ran concurrently, with load average 25 to
  85, so timings are noisy. Cells are interleaved round-robin and the trial
  order is rotated, so both trees see the same noise. Compare medians and
  minima, not single runs.

## Runs

`scripts/pso-bench-run.sh <label> <trials> <nodes> <scheduling> <mode> <cells…>`.
The shape is `distinct`, with `--commits 64` and `--log-blocks 4096`. The raw JSON
rows are `bench/results/<label>/*.jsonl.gz`. Summarise them with
`scripts/pso-bench-sum.py` after gunzipping.

- `fullq`: 5 trials, N = 16,384, `full` scheduling (exclusive, unbounded),
  `quiescent`.
- `offab`: 10 trials, same parameters, plain offsets, ParallelSnapshot, new against base.
- `natmut`: 5 trials, N = 4,096, `natural` scheduling (interleaved,
  `max_slices = 1`), `mutating` (64 commits, some admitted during GC).

Column meanings (ms, median [min-max]):

- `api`: sum of public GC call times.
- `mark`: state-operation time outside the named phases, which is the trace
  or import (the parallel wait is in here).
- `move`: the moving epoch, `control_finalize_ns -
  control_finalize_in_operation_ns`.
- `ctl`: control prepare, in-operation finalize, retire and forget.
- `clean`: resident cleanup, whole-dead and mixed clean.

`logs/` holds the suite, integration, warning-check and golden summaries.
