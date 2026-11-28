# Comparison matrix harness (phase 3)

Branch `feat/matrix-harness-2026-11-28` from the main line `783d4572e9`.
Scope: the harness for the thesis's comparison matrix, a smoke test of the
whole grid at a tiny size and one realistic slice. The full matrix is **not**
run here; it runs after the remaining fixes (`feat/zero-offset-gate-2026-11-28`,
`fix/mvcc-redo-drain-2026-11-28`) merge.

Everything is test-only: the driver is `mod benchmark` (`cfg(test)`), the
object cells are `benchmark/object.rs`, and the orchestrator is
`scripts/transaction-matrix-bench.py`. No production code changed.

## 1. What the matrix is

A **build** is one feature combination, built once (release test binary)
and reused for every cell:

| axis | values | feature |
|---|---|---|
| logging | zero, undo, redo | none, `transaction-logging-undo`, `transaction-logging-redo` |
| addressing | table, offset | none, `transaction-address-offset` |
| visibility | sv (single-version), mvcc | none, `transaction-mvcc` |
| concurrency control | lockbased, optimistic (OCC), timestamp (TO), wound-wait | `transaction-cc-lockbased`, `-optimistic-validation`, `-timestamp-ordering`, `-wound-wait` |

Each build is `cargo test --release -p wasmtime --lib --no-default-features
--features <BASE_FEATURES>,<cc>[,transaction-mvcc][,transaction-address-offset][,transaction-logging-*],transaction-storage-optane --no-run`,
with `BASE_FEATURES` taken from `scripts/transaction-cc-bench.py` (one
definition). 48 builds; the name is `<visibility>-<addressing>-<logging>-<cc>`
(e.g. `mvcc-offset-undo-wound-wait`).

A **cell** is a build plus:

| axis | values | meaning |
|---|---|---|
| data kind | `linear-memory`, `object` | what the transactions access (below) |
| workload | linear memory: `read-only`, `disjoint-writes`, `hot-key`, `write-skew`; objects: `disjoint-writes`, `hot-key`, `bank`, `write-skew` | the access pattern and its invariant |
| read ratio | objects: 0, 50, 95 % (any 0-100) | share of logical operations that are read-only transactions |
| GC | off, on | persistent GC inside the measurement window |
| workers | 1, 2, 4, 8, 16 | threads, each with its own transaction state (and, for objects, its own Store) |

and is run `repetitions` times (default 5), each repetition in its own
driver process, cell order shuffled per repetition with a fixed seed.

### 1.1 Data kinds

**Linear memory** (`storage.rs`, `workload.rs`, unchanged workloads): 64-byte
granules of one TMemory over the fsdax file, committed through the
benchmark's tmemory kernel (`commit_tmemory_owned_inner`; under MVCC the
benchmark MVCC kernel, `state/benchmark_mvcc.rs`). Its durable order is the
production driver's, but Zero and Undo are the same code there (cost model
3.3), so linear memory is kept as the second workload kind, not the main
one. Each worker now has its own TMemory over the shared file **under MVCC
too** (before, MVCC workers shared one instance and its mutex serialized
them; cost model section 6 item 3). Volatile memory keeps one shared
instance (no shared file).

**Objects** (`object.rs`, new): 64 persistent structs of two `i32` fields,
one persistent root each, created and seeded by one Store as
`logging_cost_profile_tests.rs` does. Worker 0 is that Store; workers 1..n
attach to its region runtime (`adopt_shared_runtime_for_test`). Transactions
are host-side (`acquire_object_read`/`read_object_payload`,
`acquire_object_write`/`stage_object_payload`) and commit through the
production commit driver (`transaction_commit_for_test` →
`CommitDriver::commit`, single-version or MVCC as compiled). This is where
the logging schemes differ (in-place homes with undo/redo images against
Zero's out-of-place versions). Concurrency control lives in the shared
region runtime; the benchmark adds no lock of its own.

### 1.2 Workloads and invariants

Every committed transaction checks what it read, and every cell checks the
final state. A violation fails the cell with an error starting `invariant
violated`; the orchestrator records it as `invariant-failed` (the run goes
on).

| data | workload | write transaction | read transaction | checks |
|---|---|---|---|---|
| linear memory | read-only | none | 8 random seeded granules | every read returns its seeded value; dataset unchanged |
| linear memory | disjoint-writes | increment own counter | none | each counter = its worker's committed increments |
| linear memory | hot-key | increment one counter | none | counter delta = committed increments (no lost update) |
| linear memory | write-skew | paired schedule (two roles, rendezvous) and a restore | none | no committed read or final pair is (0,0); one restore per schedule |
| objects | disjoint-writes | increment own object | 8 random objects | no torn read (both fields equal); a worker never reads an older value than it read before; final object w = worker w's increments, others 0 |
| objects | hot-key | increment object 0 | object 0 + 7 random | as above; final object 0 = all increments (no lost update) |
| objects | bank | move 1 between two random accounts (of 64, 1000 each) | audit all 64 accounts | no torn read; every committed audit and the final state sum to 64,000 |
| objects | write-skew | on one of 8 pairs (both start at 1), clear own side if the other is 1, else set own side if it is 0 | read one pair | no committed read and no final pair is (0,0) |

Read-heavy vs commit-heavy is the read ratio: 0 % is commit-heavy, 95 % is
read-heavy, so both are one grid. Linear memory has no read-ratio axis (its
read share is its workload: `read-only` is 100 %, the rest 0 %); objects have
no separate read-only workload (it is the read share of every object
workload).

### 1.3 GC

- **Linear memory**: GC on = the driver's periodic barrier
  (`persistent_gc_maintenance_step` under the maintenance gate) every
  `gc_commit_interval` (default 4096) write commits, as before. GC off = no
  barrier inside the window; the warmup and final barriers still run outside
  it, so both passes start from the same pruned state.
- **Objects**: GC on = a Store-level `transaction_persistent_gc` (default
  config: compacting, not interleaved) every `gc_commit_interval` write
  commits, timed inside the measurement window (it counts against
  throughput; its time is reported as `gc_total_ns`, `gc_max_pause_ns`,
  `gc_calls`). This is what shows Zero's deferred cost (collection of
  superseded versions).

### 1.4 Not admitted

No combination of the 48 builds is rejected at compile time
(`build.rs::check_transaction_component_selection` only requires one CC
policy and at most one logging scheme) or by the component compatibility
rules (`components/compatibility_golden.txt`: every `logging|...` row of the
four policies is `ok`). The cells that are not admitted, each listed
explicitly in the results as `not-admitted` with this reason:

| cells | reason |
|---|---|
| objects, GC on, workers > 1 (all 48 builds; 2,304 of 7,680 cells) | a durable persistent GC call requires exactly one attached Store (`begin_gc_with_policy`, `region_runtime.rs:2209`: `"durable persistent GC requires exactly one attached Store"`), and every object worker is a Store. Running GC with several workers needs a production change (a multi-Store GC entry point); not made here, see section 6. |
| objects on `vmemory` | objects need checked persistent storage; the matrix uses `optane-pmem` only, so no matrix cell hits this |

The driver enforces the same rules (`config::cell_disposition`) and writes a
`skipped_cell` record if a request ever asks for such a cell; the
orchestrator records that as `not-admitted` too.

Consequence: **Zero on offsets with GC on is measured at one worker only.**
The multi-worker Zero cells are GC-off cells, as are all multi-worker object
cells; they are bounded measurements (the 2 GiB log of a cell holds the
history of a run), not a steady state.

## 2. How to run it

On Selene (builds on node 1, timing on node 0 under the timing guard):

```sh
R=/mnt/nvme-scratch/shisoft/matrix-harness-20261128
M="python3 $R/wasmtime/scripts/transaction-matrix-bench.py"
# 1. build all 48 combinations (or select with --visibility/--addressing/--logging/--cc/--builds)
$M build --tree $R/wasmtime --target-dir $R/target --bin-dir $R/bin --jobs 24 [--clean-target]
# 2. what will run, and what is not admitted
$M plan [--list]
# 3. one batch (< 30 min), e.g. one repetition of a selection
bash /mnt/nvme-scratch/shisoft/timing-guard.sh matrix \
  $M run --bin-dir $R/bin --results $R/results/full.jsonl \
     --pmem-dir /mnt/wasmtime-optane-gc/wasmtime-dcpmm/matrix-full --remove-pmem-dir \
     --repetitions 1 --rep-offset 0 --warmup-ms 1000 --measure-ms 5000 [selection]
# 4. summary
$M report $R/results/full.jsonl --output $R/results/full.md
$M estimate $R/results/full.jsonl [selection] --repetitions 5
```

`build` writes `bin/mx-<build>` and `bin/builds.json` (per build: source
revision from `MATRIX_REVISION` written by the sync, binary md5, features,
build seconds); it deletes each build's test binary from the target dir
after copying it out, and the shared target dir with `--clean-target`.
`run` defaults: optane-pmem, pinned with `numactl --cpunodebind=0
--membind=0` (`--exec-prefix`), 1 s warmup, 5 s measurement, 5 repetitions,
GC interval 4096, per-run timeout `3 x (warmup + measure) + 120 s`
(`--cell-timeout`). Repetitions can be split across batches with
`--rep-offset`; the shuffle depends on the repetition index, so split runs
reproduce the same orders.

Output (`--results`, JSON lines, appended): a `run_start` and `run_end`
line per invocation, and one `result` line per (cell, repetition), or one
per not-admitted cell (`rep: null`). Result fields: `cell`, the axes
(`build`, `visibility`, `addressing`, `logging`, `cc`, `data_kind`,
`workload`, `read_ratio`, `gc`, `workers`), `rep`, `build_revision`,
`binary_md5`, `status` (`ok`, `invariant-failed`, `error`, `timeout`,
`not-admitted`, `build-missing`), `invariant` (`pass`, `fail`, `not-run`),
`invariant_checks` (what was checked), `commits_per_s` (committed logical
operations per second, read-only ones included), `attempts_per_s`,
`p50_ns`/`p95_ns`/`p99_ns` (logical-operation latency including retries),
`committed`, `aborts`, `abort_rate`, GC (`gc_calls`, `gc_total_ns`,
`gc_max_pause_ns`, `gc_policy_mode`), `versions`, `fairness`,
`wall_seconds`, `loadavg_before`, and for a non-`ok` line `error` and the
process output tail. An `ok` line also carries `compiled_spec` (what the
binary reports it was built as); the orchestrator fails the line if it does
not match the cell's build name.

A cell never disappears: a build failure gives `build-missing` lines, a
driver error or invariant violation gives `error`/`invariant-failed`, the
driver's fixed watchdog (`CellWatchdog for Instant`, unchanged) gives a
failure record classified `timeout`, and a process that outlives the
per-run timeout is killed and recorded as `timeout`.

### 2.1 Driver request (schema 3)

`run` writes one request per run (one backend, data kind, workload, worker
count, read ratio, `repetitions: 1`, no tfunc controls). Schema 3 adds
`data_kinds`, `read_ratios` and `gc` to schema 2; all three default to the
schema-2 behaviour (linear memory, 0 %, GC on), so
`scripts/transaction-cc-bench.py` runs unchanged. Cell records gain
`addressing`, `data_kind`, `read_ratio_percent` and `gc` in their spec.

### 2.2 Measurement details

- Throughput is committed logical operations per second of the measurement
  window (all workers start the window together at a rendezvous). Aborted
  attempts are retried with bounded random backoff (1-64 µs), as before.
- Latency is per logical operation, retries included, in a log-linear
  histogram (16 buckets per power of two); a percentile is its bucket's
  upper bound, at most 6.25 % above the sample. (It was a power-of-two
  histogram, too coarse to separate most cells.)
- Test builds' allocator re-scan checks are off in every cell
  (`image_refresh_counter::measure_without_checks`, harness fix
  `519c6a269f`): the driver test enables it for linear memory, and the
  object cell again after setup.
- Release builds only (`--release`).

## 3. Statistics: how the CIs are computed

`report` groups result lines by (data kind, workload, read ratio, GC) and
writes one table per group: rows are builds, columns are worker counts.

- **Throughput**: median over repetitions, with a 95 % percentile bootstrap
  interval of the median (4,000 resamples of the repetitions, fixed seed).
  With 5 repetitions the bootstrap interval of a median is coarse (it can
  only take observed values); it is reported as an interval, not as a test.
- **Scaling vs 1 worker** (`xN/1`): ratio of the medians of the N-worker
  and 1-worker runs, with a **paired** bootstrap: each resample draws
  repetition indices and takes both cells' runs of those repetitions, so a
  disturbance shared by one repetition's pass cancels.
- **Scheme vs Zero** (per group, per worker count): Undo or Redo throughput
  over Zero's for the same visibility, addressing and CC, paired by
  repetition the same way.
- **Aborts**: conflict aborts / attempts over all repetitions; p50/p99 at
  the largest worker count.
- Cells with one repetition get point values only.

## 4. Smoke test (all 48 builds, tiny size)

**Not done yet (handed back early).** State at hand-back (2026-11-28 11:01
Selene time):

- Harness unit tests pass in the release build `sv-table-zero-lockbased`
  (59 benchmark tests, including `object_cells_run_and_check_their_invariants`:
  every object workload at 4 workers GC off and at 1 worker GC on,
  file-backed; and the new histogram test). Python tests:
  `python3 -m unittest scripts/tests/test_transaction_matrix_bench.py` (5)
  and the CC bench tests pass.
- Functional orchestrator run of that build on file-backed storage, node 1,
  1 and 4 workers, 50 + 200 ms: 52 cells `ok`, every invariant passed,
  12 cells `not-admitted` (object, GC on, 4 workers).
- The 48 builds were running on Selene node 1 (`build-all.log`; 12 done,
  ~100 s each, none failed so far), and the first smoke batch (all 12
  `sv-table-*` builds, 624 runs) was queued behind the timing lock
  (`smoke-launch.log`, `results/smoke-sv-table.log`).

Remaining: run `mx-smoke.sh <tag> --visibility <v> --addressing <a>` for the
four (visibility, addressing) groups (624 runs each, about 15-20 min per
batch), then `report results/smoke.jsonl`, and fill this section.

## 5. Realistic slice and full-run estimate

**Not done yet.** Planned slice (`mx-slice.sh <rep>`, reps 0-2, one batch
per repetition): `sv-table-{zero,undo,redo}-{lockbased,optimistic,timestamp,wound-wait}`,
commit-heavy (linear memory disjoint-writes, hot-key, write-skew; objects
disjoint-writes, hot-key, bank, write-skew at 0 % reads), GC off, 1/4/16
workers, 1 s warmup + 3 s measurement: 252 runs per repetition.

Size of the full matrix (`plan`): 48 builds x 160 cells = 7,680 cells, of
which 5,376 are admitted and 2,304 not admitted (object, GC on, > 1 worker).
With 5 repetitions and 1 s + 5 s per run plus a per-run setup overhead `o`
(process start, 2 GiB fsdax log creation, module compile, seeding; to be
measured by the slice, `estimate` computes it from the results):
5,376 x 5 x (6 s + o) = 44.8 h + 7.5 h per second of `o`, i.e. about
60 h at `o` = 2 s, in about 120 batches of 30 min. Builds: 48 x ~100 s
= ~80 min on node 1 with a shared target dir.

## 6. Open items

- **GC with several workers on objects** needs a production entry point
  (durable persistent GC with several attached Stores, or a quiescence
  protocol that detaches them); until then those cells are not admitted.
- The full matrix runs after `feat/zero-offset-gate-2026-11-28` and
  `fix/mvcc-redo-drain-2026-11-28` merge; rebuild all 48 then (the binaries
  of this branch are built from `783d4572e9` plus the harness).
