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

On Selene (protocol of 2026-11-28: benchmarks have the machine to
themselves). Builds and functional tests run on node 1 under
`build-guard.sh`, which waits while any benchmark holds `TIMING.lock`;
timing runs are pinned to node 0 (the harness's `--exec-prefix`) under
`timing-guard2.sh`, which takes the lock and waits until the **whole
machine** is idle (all CPUs < 3 % busy). The real run starts only after the
other agents' work on Selene is finished.

```sh
R=/mnt/nvme-scratch/shisoft/matrix-harness-20261128
M="python3 $R/wasmtime/scripts/transaction-matrix-bench.py"
# 1. build the plan's 39 combinations (or the whole grid without --plan, or a selection)
bash /mnt/nvme-scratch/shisoft/build-guard.sh \
  $M build --plan reduced --tree $R/wasmtime --target-dir $R/target --bin-dir $R/bin --jobs 24 --clean-target
# 2. what will run, and what is not admitted
$M plan --plan reduced [--list]
# 3. one batch (< 30 min), e.g. one repetition of one part
bash /mnt/nvme-scratch/shisoft/timing-guard2.sh matrix \
  $M run --plan A --bin-dir $R/bin --results $R/results/real.jsonl \
     --pmem-dir /mnt/wasmtime-optane-gc/wasmtime-dcpmm/matrix-real --remove-pmem-dir \
     --repetitions 1 --rep-offset 0
# 4. summary (includes the "Best combination" section)
$M report $R/results/real.jsonl --output $R/results/real.md
$M estimate $R/results/slice.jsonl --plan reduced
```

(`build` already pins itself to node 1 with `nice -n 10`, `--build-prefix`.)
With `--plan`, the plan supplies the selection and each part's warmup,
measurement and repetition count; selection options (`--visibility sv`,
`--workers 16`, ...) narrow it, `--warmup-ms`/`--measure-ms` override it (a
functional check of a plan at a tiny size), and `--repetitions N
--rep-offset K` runs repetition indices K..K+N-1 of every part that has
them. The plans are listed in section 5.3.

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
`binary_md5`, `status` (`ok`, `invariant-failed`, `log-exhausted`, `error`, `timeout`,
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

All 48 builds built (`bin/builds.json`: 48 `ok`, ~92-138 s each on node 1,
source `db325e5527` = main `783d4572e9` + harness). Smoke: the four
(visibility, addressing) groups, 1 repetition, 1 and 4 workers, 50 ms
warmup + 200 ms measurement, **a 256-block (128 MiB) log**
(`--pmem-log-blocks 256`), Optane, node 0 (`mx-smoke.sh`; the sv-table
batch under `timing-guard.sh`, the other three under `timing-guard2.sh`).
Results: `results/smoke.jsonl` on Selene (3,072 lines).

| group | ok | log exhausted, or its cascade | invariant-failed | not-admitted |
|---|---|---|---|---|
| sv-table | 624 | 0 | 0 | 144 |
| sv-offset | 492 | 132 | 0 | 144 |
| mvcc-table | 614 | 10 | 0 | 144 |
| mvcc-offset | 477 | 139 | **8** | 144 |
| total | 2,207 | 281 | **8** | 576 |

No timeouts, and no harness errors. (The 281 were recorded as `error` by
this run; the harness now records the direct ones as `log-exhausted`.)
Every linear-memory cell of every build passed, and so did every object cell
of Zero on table, Undo (all four groups) and Redo single-version. Every
non-`ok` line is in one of three runtime findings:

**F1. Zero on offsets uses one 512 KiB log block per write commit, and an
exhausted log leaves the region in recovery** (all 8 Zero-offset builds,
both visibilities, all CCs, 1 and 4 workers: 260 of the 281). With 256
blocks the 1-worker cells stop after about 250 write commits
(`transactional DAX PMEM block region is out of contiguous chunks`, then
`the benchmark transaction failed to abort: durable publication outcome
requires recovery ... discard the Store`; 182 lines, 176 of them at 1
worker); at 4 workers the other workers then fail with `direct publication
requires storage recovery` (45), `durable persistent GC must finish/be
resumed before mutation` or `optimistic certification recovery required`
(33), with progress counters that sum to about the log's 256 blocks. It is not the smoke's small log: at the
**default 4096-block log** (repro batch `results/repro-offset.jsonl`, 1 s +
5 s) `sv-offset-zero-lockbased` and `mvcc-offset-zero-lockbased` stop after
4,090 write commits (about 0.1 s at 1 worker), with GC off and with GC on
(the GC cadence of 4096 write commits never fires first), and 4 workers
after about 1,000 commits each; in the same batch Zero on table commits
218,400 and Undo on offsets 162,964 in 5 s. The quarantine-on-exhaustion
part is fixed on `feat/zero-offset-gate-2026-11-28` (`56e8633798`, a direct
batch whose reservation failed aborts); the block-per-commit use is not.
Reproduction: `transaction-matrix-bench.py run --builds
sv-offset-zero-lockbased --data-kinds object --workloads disjoint-writes
--read-ratios 0 --gc off --workers 1 --repetitions 1 --warmup-ms 1000
--measure-ms 5000` (default log) fails with `last progress: worker-0=4090`.

**F2. MVCC Redo keeps a block per commit at 4 workers** (21 lines:
`mvcc-{table,offset}-redo-*`, object cells, 4 workers, clean `out of
contiguous chunks` errors without recovery). This is the known main-line
behaviour pinned by `4f7f6bf833` ("leftover test keeps a block per commit
under MVCC Redo"), which `fix/mvcc-redo-drain-2026-11-28` addresses.

**F3. Snapshot violation: MVCC + offsets + Zero, bank audit** (the 8
`invariant-failed`: `mvcc-offset-zero-{lockbased,optimistic,timestamp,wound-wait}`,
`object/bank`, 50 % and 95 % reads, 4 workers, GC off). A committed
read-only audit of the 64 accounts summed 64,001 or 63,999, i.e. it saw one
side of a committed transfer. These fail after 4-38 operations per worker,
far from log exhaustion, under every CC policy, so it is the MVCC read
path on offsets (snapshot visibility of direct-chain publications), not a
CC or capacity effect. Single-version offsets and MVCC on table pass the
same cells. This is in the area `feat/zero-offset-gate-2026-11-28` reworks
(MVCC chain timestamps and the offset publication gate); whether it fixes
it is not checked here. Reproduction: `run --builds
mvcc-offset-zero-lockbased --data-kinds object --workloads bank
--read-ratios 50 --gc off --workers 4 --repetitions 1 --warmup-ms 50
--measure-ms 200 --pmem-log-blocks 256` (repro at the default log size:
section 4.1).

### 4.1 Further runtime finding from the repro batches

**F4. Zero's commits are about 100x slower after its first persistent GC.**
Object disjoint writes, 1 worker, GC on (`results/repro-gc.jsonl`, 1 s +
3 s): `sv-table-zero-lockbased` commits 275-333/s with a p50 of 3.0-3.7 ms
at 256, 1,024 and 4,096 log blocks, against 43,900/s (p50 22.5 µs) with GC
off and 44,400/s with GC on but a cadence that never fires
(`--gc-commit-interval 100000000`). The first GC runs during the warmup
(after 4,096 write commits, about 0.1 s); from then on every commit costs
about 3 ms, so no second GC is reached in the window (`gc_calls` 0). Undo on
table is not affected: 27,000/s with GC on, 19-20 GCs of about 53 ms in
3 s (max pause 64-67 ms). Undo on offsets is (231/s with GC on in
`repro-offset.jsonl`). The log size does not matter, so it is per-commit
work after a cycle, not log scanning. Reproduction: `run --builds
sv-table-zero-lockbased --data-kinds object --workloads disjoint-writes
--read-ratios 0 --gc on --workers 1 --repetitions 1 --warmup-ms 1000
--measure-ms 3000`, then the same with `--gc-commit-interval 100000000`.
In the smoke this did not fail a cell; it shows as Zero's GC-on
throughput.

None of the four is fixed here (production code); all four are reported.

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

- **GC with several workers on objects is not admitted, so Zero's deferred
  GC cost is measured at one worker only.** Every object worker is its own
  Store attached to the shared region runtime, and
  `RegionRuntime::begin_gc_with_policy` (`region_runtime.rs`, reached from
  `Store::transaction_persistent_gc` with `durable = true`) refuses with
  `"durable persistent GC requires exactly one attached Store"` while
  `attached_stores != 1`. The same one-Store condition guards direct source
  leases for GC and `begin_direct_reference_relocation` (the offset moving
  epoch). The multi-worker Zero cells therefore show Zero's commit path
  without its collection of superseded versions; the 1-worker GC-on cells
  show that cost, and the 4/16-worker GC-off cells run on a log large
  enough to hold the whole window's history (bounded, not steady state).
  A production entry point for GC with several Stores, which this branch
  does not implement, would need:
  1. **Region-wide quiescence, not one Store's.** Today the check is
     `user_commits() == 0` plus closing user admission. With several Stores,
     every attached Store has to reach a safepoint (no open transaction, no
     held read/write acquisitions, no snapshot) and stay there, and attach
     and detach must be blocked for the cycle.
  2. **Roots from every Store.** The cycle traces from the calling Store's
     roots and state; each attached Store's persistent roots and live host
     references would have to be enumerated into the same mark.
  3. **Relocation fan-out.** A moving or offset-relocating collector updates
     the direct references of the one Store; with several, each Store's
     cached direct references and offset translations would have to be
     updated or invalidated (the collective generation bump is the existing
     hook) before that Store resumes.
  4. **Per-Store deferred work.** After the cycle the calling Store services
     delayed home installs with its own sink and retires idle held image
     streams; every participating Store's deferred installs and streams need
     the same service (or a region-owned sink).
  5. **Recovery.** The durable GC progress and control publications assume
     one participant; an interrupted cycle with several attached Stores would
     need a recovery rule for which Store resumes it.
  The alternative is a protocol that detaches all but one Store for the
  cycle and re-attaches them after, which keeps the collector unchanged but
  makes GC a stop-the-world pause for every worker (that pause is what the
  benchmark would then measure).
- The full matrix runs after `feat/zero-offset-gate-2026-11-28` and
  `fix/mvcc-redo-drain-2026-11-28` merge; rebuild all 48 then (the binaries
  of this branch are built from `783d4572e9` plus the harness).
