# Wait-die liveness: the oldest writer starved by restarting readers (2026-11-23)

Branch `fix/wait-die-liveness-2026-11-23`, from `76770f8815` (tip of
`research/interface-consolidation-2026-11-19`; its code equals the matrix
tip `d614aabf48`, since only doc comments changed in `crates/` between them).
Fix commit **`98fca623c6`**. Not merged.

## Summary

- **A livelock, not slowness.** The cc-bench cell wait-die / file-backed /
  hot-key / 16 workers starves the oldest transaction forever. The oldest
  holds a read lock on the hot key and waits to upgrade it. Younger
  transactions keep joining the read set: each dies when it tries to write,
  which wakes the oldest, then restarts and reads again before the woken
  writer retries. Nobody else can commit either, since every younger
  writer dies against the oldest one's read lock. That is not a correct
  wait-die outcome. Textbook wait-die must let the oldest progress, and it
  relies on the lock manager granting a waiting request once its holders
  drain. Our lock table had no notion of a waiting request.
- **Fix** (`concurrency/wait_die.rs` only): a waiting request is queued on its
  granule. A requester younger than a queued request it conflicts with dies.
  The queue only makes requesters die, never wait, so waits still go from
  older to younger and deadlock freedom is unchanged.
- **Second defect, in the benchmark harness**: cc-bench restarts never kept
  their timestamp (`BenchmarkStorage::finish_attempt` did not call
  `note_conflict_restart`). Fixed (test-only code).
- **Results** on Selene, failing cell: 16 workers 0/20 → **20/20 pass**
  (median 334 ops/s), 8 workers 60 → median 634 ops/s. Genoa, 16 workers:
  17–19 → 505–608 commits per cell. CC grid, the wait-die/wound-wait lib
  rows and the runner tests all pass with the expected counts.
- **Machine code** of the non-wait-die builds: byte-identical (six Zero
  binaries, rebuilt from scratch in one path; 0 differing functions).
- **Wound-wait** did not show the problem in the runtime, but the new TLA+
  model finds the same lasso for it in principle. A follow-up commit gives
  it the same kind of queue (see "Follow-up: the wound-wait queue").

## The symptom (final pre-freeze matrix)

From `2026-11-23-final-matrix.md`, Failure 2:

- Selene: the cell hits the cell watchdog (5.6 s) with every worker at
  progress 0, 20/20 times on tip `d614aabf48`, `prev` `849a559332` and `fix`
  `04c781b49d`. Progress counts committed logical operations
  (`run_standard_phase`), so the workers ran but committed nothing.
- Genoa: passes, but commits 16–20 operations in 27,000–42,000 attempts.
- `base` `96a1ab92dd` (before textbook wait-die, merge `9a30d636e1`): about
  300 commits in about 350 attempts. There `WouldWait` never blocked, so
  wait-die behaved like no-wait.
- 8 workers on Selene: 60 ops/s (34 commits in 10,972 attempts).

## Root cause

The hot-key operation is `increment` (`benchmark/workload.rs`): read the
counter, then write it. Under wait-die both are lock acquisitions in
`WaitDie` (`concurrency/wait_die.rs`) over `LockTable`:

- the read takes a shared lock: its conflicting holders are only the writer;
- the write upgrades: its conflicting holders are the writer and every other
  reader (`LockTable::holders`).

Take `O`, the oldest live transaction, holding a read lock on the hot key and
requesting the write:

1. Every other reader is younger, so `O` gets `WouldWait`. It records
   nothing, and `O` blocks in `wait_for_conflict_holder` until the release
   epoch changes.
2. A younger reader `Y` requests the write. `O`, an older reader, is a
   conflicting holder, so `Y` dies. It releases, which bumps the epoch and
   wakes `O`.
3. `Y` aborts, backs off 1–64 µs (`retry_delay`), begins again and reads.
   The read's only conflicting holder would be a writer, and there is none,
   because `O` waits and holds no write lock. So `Y` gets the read lock.
4. `O` wakes and retries. If any younger reader holds the granule at that
   instant, `O` gets `WouldWait` again.

With 15 younger workers, at every retry of `O` some younger worker sits
between its read and its write. On the file-backed backend that window
includes the file access, and each worker has its own `TMemory`, so all 15
run in parallel. `O` never gets the lock, and nobody else can commit. On
vmemory the workers share one `TMemory` mutex, which serialises them, and
the cell finishes (165 ops/s). The waiter is never refused, so it never
restarts. The 30 s wait timeout never fires: every younger death changes the
epoch, so `O` loops between wakes and refusals.

### Evidence

**Env-gated trace (Selene, tip code).** An instrumentation patch, applied
only to the Selene build tree and never committed
(`evidence/scripts/wd-trace.patch`), counts decisions in `WaitDie` and
follows the current write waiter. It prints every 500 ms when
`WASMTIME_WD_TRACE=1`. The failing cell at 16 workers, two runs:

| | run a | run b |
| --- | --- | --- |
| result | watchdog, 0 commits | watchdog, 0 commits |
| one waiter (txn 10002) waiting | 5.35 s, never granted | 5.35 s, never granted |
| its consecutive `WouldWait` (woken and refused) | 17,257 | 13,831 |
| read locks granted to younger transactions while it waited | 140,583 | 108,304 |
| younger deaths, all "write: read-locked by another" (the upgrade) | 140,593 | 108,294 |
| younger readers present at its retries: 1 / 2 / 3–4 / 5–8 / 9+ | 1 / 4 / 203 / 3,421 / 13,629 | 0 / 8 / 200 / 3,255 / 10,368 |
| write grants in the cell (none after the first 500 ms) | 289 | 289 |

**`/proc` samples (no gdb on Selene).** `/proc/<pid>/task/*/wchan` and
`stat` were taken every 0.75 s during run b; `stack` and `syscall` need
root. The 16 workers were spread over `futex_wait_queue` (the shard
mutexes and the release condition variable), `hrtimer_nanosleep` (the
retry back-off) and running (`R`), and the counters kept rising. That is a
spinning livelock, not a blocked hang and not a lost wake-up.

**Model.** The existing TLA+ model `textbook_wait_die_wound_wait` lists
shared (read) locks as not modelled, and it checks only safety invariants.
`KilledOnlyByOlder` bounds how often a transaction is killed, not how long it
waits. The new model `tests/transaction_gc_tla/wait_die_shared_lock_liveness`
checks `Termination` under weak fairness. Without the queue it is violated,
and the counterexample is the lasso above with a single younger context:
`O` waits, `Y` dies (waking `O`), `Y` reads again, `O` retries and waits.
With the queue it holds for 4 and 5 contexts.

**Deterministic replay.** The test
`shared_runtime_wait_die_restarted_reader_cannot_overtake_woken_older_writer`
plays the schedule step by step through `TransactionRegionRuntime`, the
sharded CC authority. With the queue disabled, the restarted reader is
granted and `O`'s retry returns `WouldWait` again.

### The questions from the brief

- **Do restarts keep their original timestamp?** In the runtime, yes:
  `func.rs` and `libcalls.rs` call `note_conflict_restart` and `begin`
  registers the old timestamp. **In the cc benchmark, no**:
  `BenchmarkStorage::finish_attempt` aborted without calling it, so every
  benchmark restart was the youngest. That was not the cause of this hang:
  the starved transaction is the oldest whatever the restarts' timestamps,
  and it never restarts. But it made the benchmark's wait-die and
  wound-wait not the textbook schemes the 2026-11-18 note describes. Fixed
  in the same commit.
- **Can a dying younger transaction starve the oldest?** Yes, as above, by
  re-acquiring a read lock before the oldest is woken and retries.
  - It is not a lost wake-up. `ReleaseSignal` reads the epoch before the
    acquisition and waits while it is unchanged; every release notifies
    after the authority locks drop.
  - It is not a futex race either. The wake-up latency is simply the window
    in which younger transactions get back in.
  - Shard ordering (`ac28da69da`) is not the cause: the hot key lives in one
    shard. Sharding does add contention, because every acquisition with a
    foreign holder takes all 64 shard locks (`acquire_granule_with`). That
    lengthens the window but does not create it: the TLA+ model has no
    shards and still finds the lasso.
- **Why Selene and not Genoa?** Genoa (1 socket, 96 cores, 192 threads) sometimes has
  the read set empty at the oldest's retry (16–20 commits per cell); Selene
  (2 sockets, 56 cores, 112 threads, Optane host) essentially never does. The
  difference is timing, not logic.
- **Does wound-wait show it?**
  - In the runtime, no: 257 ops/s at 16 workers in the matrix, and here
    5/5 on Selene and 3/3 on Genoa with steady throughput (see Results).
  - In the model, yes: `ww_unqueued` violates `Termination`. The oldest
    wounds a younger reader, which restarts and reads again before the
    oldest's next acquisition.
  - The runtime does not hit it because the wounder retries at once, with
    no sleep and no futex wait. The victim is wounded lazily: it must
    notice the wound, abort, back off and begin again before it can read,
    so the window is tiny.
  - Wound-wait is left unchanged (decision item below).

## The fix (`98fca623c6`)

`WaitDie` (in `concurrency/wait_die.rs`, compiled only with
`transaction-cc-wait-die`) gains `queued: BTreeMap<GranuleId,
BTreeMap<TransactionId, bool>>`: the requests that returned `WouldWait` and
are not yet granted, refused or released, each marked if it waits to write.

- `resolve` now splits into `decide` and the queue bookkeeping. A
  `WouldWait` queues the request; a grant or a death dequeues it;
  `release_transaction` drops all of a transaction's queued requests.
- `decide` keeps the old holder rule (die against an older holder) and adds
  one more. The requester dies, with `ReadQueuedBehindOlder` or
  `WriteQueuedBehindOlder` ("transaction read/write conflict: an older
  transaction waits ..."), if an older queued request on the granule
  conflicts with it (either side writes). The exception is a request that
  only repeats a lock the requester already holds; the benchmark retries an
  access after a deferred wait, and granule acquisition is idempotent.
- An older requester is never refused by a younger queued request. A queued
  read conflicts only with writers.
- The messages contain the existing conflict markers, so every abort path
  treats them as conflicts and restarts keep their timestamp.
- Waits still go only from older to younger (the queue makes requesters
  die, never wait), so the waits-for graph stays acyclic.
- The runtime needs no change. A queued request is recorded under the
  granule's shard lock. Both the single-shard fast path and the all-shards
  slow path run the policy, so a younger requester meets the queue on
  either. Every shard where a request was queued is in the transaction's
  touched mask, so release reaches it.
- Hot-path cost for wait-die: one lookup in `queued`, which is usually
  empty, per acquisition.

Benchmark harness (`benchmark/storage.rs`, `#[cfg(test)]`):
`finish_attempt` calls `note_conflict_restart` on a conflict error before it
aborts, as `func.rs` does. It is a no-op for policies that do not wait.

Docs: a "Queued requests" item in `2026-11-18-textbook-wait-die-wound-wait.md`,
a pointer from the old model's README, and new trait/struct doc comments.

## Tests

In `transaction/tests/cc/wait_die.rs` (wait-die builds, single-version and
MVCC):

- `wait_die_queued_older_writer_refuses_younger_new_readers`. An older
  writer waits for a younger reader, and a new younger reader dies. The
  younger holder may repeat its read, dies on its write, and once it is
  released the older writer is granted and dequeued.
- `wait_die_queued_writer_refuses_younger_writers_but_not_older_requesters`.
  A queued write refuses younger writers and readers even with no holder
  left, but not an older reader. The waiter then dies against that older
  reader, which also dequeues it.
- `wait_die_release_drops_queued_requests_and_queued_reads_admit_readers`.
  A queued read admits readers and refuses writers, and release empties the
  queue.
- `shared_runtime_wait_die_restarted_reader_cannot_overtake_woken_older_writer`:
  the deterministic replay of the starvation schedule through the shared
  region runtime.

Also in `transaction/tests/cc/wait_die.rs`:

- `wait_die_oldest_upgrader_is_not_starved_by_restarting_readers`, a threaded
  test bounded in time. It returns at once under MVCC (a run-time check of
  `TransactionBuildComponents::compiled().visibility`), where reads take no
  lock and the starving pattern has no premise; no new `cfg` gate. It was
  first committed in `textbook_waiting.rs` under a `cfg` gate, which raised
  the gate count to 1280; moved in a follow-up commit. The test:
  - the oldest holds a read lock and upgrades;
  - 8 younger spinners loop read, hold 200 µs (standing in for the
    file-backed access), write, die, restart with their timestamp;
  - the oldest must be granted within 10 s; otherwise the spinners are
    stopped, which lets it finish, and the test fails.

Negative control (Genoa, the same tree with `older_queued_conflict` forced
to `false`):

- the four `cc/wait_die.rs` tests fail;
- the threaded test fails 5/5, the oldest starved for the full 10 s with
  70,414–78,921 younger deaths.

With the fix it passes 20/20, the oldest granted after 1.0–1.8 ms with
19–54 younger deaths. With 4 spinners and no hold, the control passed in
0.93 s, so the hold and the 8 spinners are what make the test discriminate.

TLA+ (`./check.py`, local TLC):

| case | result |
| --- | --- |
| `wd_queued` (4 contexts) | pass, 670 distinct states |
| `wd_queued_five` (5) | pass, 3,283 |
| `wd_unqueued` (3), `wd_unqueued_two` (2) | `Termination` violated, as expected |
| `ww_unqueued` | `Termination` violated, as expected (see wound-wait) |
| `wd_queued_die_witness` | `NoDieOnQueue` violated, as expected: the queue is exercised |

## Results

Selene was shared with another agent's jobs during this round (1-minute
load 3–15). Each cell run waited at most 2 minutes for an idle machine and
records its load, so the liveness verdicts stand, and the ops/s are
indicative only. "Tip code" is `76770f8815`, the same code as the matrix
tip (on Selene: the trace tree with the trace off).

### The failing cell: wait-die / file-backed / hot-key

| host, workers | tip code | fix `98fca623c6` |
| --- | --- | --- |
| Selene, 16 | matrix: 0/20 tip, 0/20 `prev`, 0/20 `fix`; here: **0/3**, watchdog | **20/20 pass**; 129–218 commits; 172–412 ops/s, median 334 |
| Selene, 8 | matrix: 60 ops/s (34 commits); here: 5/5 pass, 27–88 commits, 45–166 ops/s | **20/20 pass**; 275–421 commits; 540–827 ops/s, median 634 |
| Genoa, 16 | matrix: 16–20 commits; here: 17 / 19 / 19 commits (21–25 ops/s) | 608 / 505 / 511 commits (995–1205 ops/s) |
| Genoa, 8 | here: 634 / 1500 / 782 commits (1262–2986 ops/s) | 1468 / 1401 / 1323 commits (2636–2922 ops/s) |

For reference, the Selene matrix row for file-backed hot-key at 16 workers
was lock-based 332, optimistic 730, timestamp 768, wound-wait 257 and
mvcc-wait-die 245 ops/s. The fixed wait-die now sits with these. `base`
(before textbook wait-die, which never waited) committed about 300 in
about 350 attempts per cell on Genoa.

The fixed wait-die makes about 14,000–19,000 attempts per Selene cell at 16
workers. The younger transactions now die at once against the queued
writer instead of after taking a read lock. Dying is wait-die's price for
never letting a younger transaction wait.

### Wound-wait, same cell (16 workers)

| host | tip code | fix tree |
| --- | --- | --- |
| Selene | 5/5 pass, 310–386 ops/s | 5/5 pass, 289–301 ops/s |
| Genoa | 352–366 commits (691–714 ops/s) | 383–428 commits (745–835 ops/s) |

Wound-wait's code is identical in both trees. The only difference is the
benchmark harness, which now keeps restart timestamps. On Selene that costs
this cell about 15%: a restarted transaction keeps its priority and wounds
younger ones more often. On Genoa it is within the noise. Both are now the
textbook scheme as the 2026-11-18 note specifies it.

### Full cc-bench quick profile (Selene, once, on the fix)

`scripts/transaction-cc-bench.py`, default quick profile: 14 policies × 2
backends × 4 workloads × 1/2/4/8/16 workers, one 500 ms measurement per
cell. It ran 05:22–05:45 on Selene, starting idle (1-minute load 0.36).

- **560 cells, 0 failures, rc=0.** The matrix tip run had 555 cells and
  stopped wait-die at the hang. Its second invocation also exited 1 for
  the reporter's missing baselines.
- The rows of the policies whose code did not change, 400 cells, have a
  fix/tip ratio with median 0.999 and range 0.5–2.1. That is the noise of
  single 500 ms cells, against which the rows below must be read.

Committed ops/s at 1 / 2 / 4 / 8 / 16 workers, matrix tip → fix:

| policy, backend, workload | tip | fix |
| --- | --- | --- |
| wait-die file-backed hot-key | 2074 / 1971 / 1530 / **60** / **hang** | 2083 / 2003 / 1360 / **637** / **294** |
| wait-die vmemory hot-key | 161006 / 61666 / 4766 / 943 / 165 | 164144 / 42763 / 5983 / 2378 / 874 |
| wait-die file-backed write-skew | not reached | 1530 / 1432 / 2036 / 2743 / 3675 |
| wait-die vmemory write-skew | 99628 / 19373 / 14704 / 7821 / 5548 | 76084 / 16639 / 10668 / 7371 / 6090 |
| wait-die file-backed disjoint | 2053 / 2794 / 3310 / 3475 / 4511 | 1558 / 2315 / 3306 / 3366 / 4453 |
| wait-die file-backed read-only | 82812 / 66787 / 108733 / 83502 / 42064 | 81815 / 102520 / 108779 / 82070 / 37885 |
| wound-wait file-backed hot-key | 2078 / 2029 / 1786 / 723 / 257 | 2040 / 2005 / 1741 / 595 / 294 |
| wound-wait vmemory hot-key | 160923 / 49062 / 5853 / 3504 / 865 | 251274 / 53599 / 5990 / 3287 / 620 |
| mvcc-wait-die file-backed hot-key | 1787 / 1919 / 1224 / 541 / 245 | 1818 / 1816 / 1184 / 481 / 242 |
| mvcc-wound-wait file-backed hot-key | 1822 / 1557 / 876 / 350 / 110 | 1919 / 1566 / 1120 / 407 / 178 |

The remaining wait-die, wound-wait and MVCC rows are within the noise band
(Selene `evidence/ccbench/summary.txt` against the matrix's).

- wait-die's hot-key rows improve at 8 and 16 workers, on both backends, as
  the starved oldest now gets the lock.
- mvcc-wait-die is unchanged. Under MVCC reads take no lock, so the
  read-then-upgrade starvation did not arise.
- Wound-wait is unchanged in code; its rows move only with noise and the
  harness's kept restart timestamps.

### Correctness (Genoa)

| row | fix | base `76770f8815` / matrix |
| --- | --- | --- |
| CC policy grid: 14 builds × 4 `transaction_*` targets | all rc=0; 38 passed (nowait-abort 39) single-version, 41 (42) MVCC, 1 ignored each | identical to the matrix |
| lib `wait-die` | 2460 passed / 23 ignored | 2455 / 23 (matrix 2455 / 23) |
| lib `wait-die + mvcc` | 2610 / 24; 2611 / 24 after the test move | 2606 / 24 |
| lib `wound-wait` | 2458 / 23 | 2458 / 23 |
| lib `wound-wait + mvcc` | 2609 / 24 | 2609 / 24 (matrix 2609 / 24) |
| cc-bench runner tests (`scripts/tests`) | 30 tests OK | 30 OK |

Every lib row has 0 failures. The fix adds exactly the 5 new tests. Under
MVCC it first added 4, since the threaded test was gated out. After the
move it adds 5 (2611 / 24): the threaded test is listed there but returns
at once. Wound-wait is unchanged.

## Machine code of the non-wait-die builds

**Unchanged, byte for byte.** Genoa, `evidence/zero` and `evidence/cmp`,
with the DAX round's `df-zseq.sh` / `df-cmp.sh` as `wd-*`. The six Zero
binaries use the default CC, lock-based: the offset-read-cost harness in
offset, table and mvcc, and the CLI in table, offset and mvcc. Base
`76770f8815` and the fix `98fca623c6` were built in one path (`zt`), release
CGU 16 as shipped, Rust 1.100.

| binary | `.text` | normalized functions differing | binary |
| --- | --- | --- | --- |
| harness offset | identical | 0 of 24,188 | identical |
| harness table | identical | 0 of 23,537 | identical |
| harness mvcc | identical | 0 of 24,630 | identical |
| CLI table | identical | 0 of 60,615 | identical |
| CLI offset | identical | 0 of 61,484 | identical |
| CLI mvcc | identical | 0 of 61,809 | identical |

The 27 `.cwasm` (9 modules × 3 CLI configs) are identical as well. This holds
by construction: the dep-info of all six builds lists
`concurrency/lock_based.rs` and none of the changed files, because
`wait_die.rs` is feature-gated and `benchmark/` and `tests/cc/` are
`#[cfg(test)]` (`zero/depinfo-check.txt`). So cargo rebuilt nothing for the
fix tree. To make sure the result does not rest on that reuse, the fix was
then rebuilt from scratch in the same path after its targets were deleted.
All six md5s equal base (`zero/clean-md5.txt`, `cmp/wdclean-vs-base`).
Wound-wait's machine code is unchanged too, since no file it compiles
changed (`lock_table.rs` and `wound_wait.rs` are untouched).

The Zero A/B was not run, as instructed. With identical binaries it would
measure only noise.

## Follow-up: the wound-wait queue (2026-11-24)

Decided after the first round (the user delegated it): wound-wait gets a
queue too, in one separate commit that can be reverted alone. Only
`concurrency/wound_wait.rs` changes, plus its tests, the model and the docs.

**Design.** It mirrors wait-die, with wound-wait's direction of waiting.

- A request that is not granted is queued on its granule. That is one that
  returns `WouldWait`, or one that wounded a holder but still has holders
  left (`AbortOther` without the lock; the requester retries at once).
- A younger requester that conflicts with an older queued request (either
  side writes), and does not only repeat a lock it holds, gets
  `WouldWait(that waiter)` and is queued too. It neither takes the lock nor
  wounds anyone for it. The queued older transaction does the wounding.
- An older requester ignores younger queued requests.
- A grant, a release, or being wounded dequeues.
- No new `cfg` gate (gate count 1279), and no runtime change. The fast and
  slow paths of `acquire_granule_with` both run the policy, and a
  `WouldWait` for a queued waiter blocks like any other wait. It is woken by
  the next release, normally the waiter's commit.

**Deadlock freedom.** Wound-wait already waits only from younger to older.
The queue adds waits of the same direction (younger behind an older queued
request), so the waits-for graph stays acyclic. The oldest transaction never
waits on the queue: no older request can be queued. So it only wounds, or
waits for a terminal (committing) holder, as before. TLC's deadlock check
is on in every model case and finds none.

**Model.** `wait_die_shared_lock_liveness` now separates "queued" from
"sleeping", since a wounder is queued while it retries without sleeping.

| case | result |
| --- | --- |
| `ww_unqueued` (3 contexts) | `Termination` violated (the old behaviour) |
| `ww_queued` (4), `ww_queued_five` (5) | pass, 1,490 and 10,174 distinct states, no deadlock |
| `ww_queued_wait_witness` | `NoWaitOnQueue` violated, as expected: the queue makes younger requesters wait |
| the wait-die cases | unchanged (`wd_queued` 670 states, as before) |

**Tests** (`tests/cc/wound_wait.rs`):

- `wound_wait_younger_requester_waits_behind_queued_older_writer`: a
  wounder left with a holder is queued, and a new younger reader waits
  behind it. A repeated held read is granted, and the writer's next attempt
  wounds the last holder and gets the lock.
- `wound_wait_older_requester_ignores_younger_queue_and_wounds_dequeue`:
  the oldest is not held up by a younger queued waiter, and release
  dequeues.
- `wound_wait_wound_drops_the_victims_queued_request`.
- `shared_runtime_wound_wait_restarted_reader_waits_behind_wounding_writer`:
  a deterministic replay through the shared runtime. The wounded reader
  restarts with its timestamp and reads again before the writer's retry. It
  must get `WouldWait(writer)`, and the retry wins.

Negative control (the same tree with `older_queued_conflict` disabled): the
first test and the replay fail, and the two dequeue tests pass, as they
should. With the queue, all 20 wound-wait / textbook-waiting tests pass.

**Results.**

- Genoa lib rows: `wound-wait` 2462 passed / 23 ignored and
  `wound-wait + mvcc` 2613 / 24, which are base (2458, 2609) plus the 4 new
  tests, 0 failed.
- CC policy grid, 14 builds: identical to the matrix (38/41, nowait-abort
  39/42, 1 ignored).
- Six Zero binaries, base and the B tree built clean in one path: `.text`
  and bytes identical, 0 of 23,537–61,809 normalized functions differ,
  `.cwasm` 27/27 identical. Rebuilt from scratch again, the md5s still equal
  base (the same md5s as in the first round). Wait-die and the other
  policies do not compile `wound_wait.rs`, so their binaries cannot change
  either.
- Selene full quick profile on the B tree: 560 cells, 0 failures, rc=0,
  started idle. Other policies against the first round: median ratio 1.011,
  range 0.4–2.24 (noise).

Wound-wait throughput, file-backed hot-key, Selene: an A/B of the tree
without the wound-wait queue (`7d4e540e58`) and with it, 5 runs each,
1-minute load at most 0.8. Values are commits / attempts / ops/s:

| workers | without the queue | with the queue |
| --- | --- | --- |
| 4 | 649–1018 / 1028–1583 / 1289–2020 (median 1627 ops/s) | 398–468 / 1167–1471 / 789–929 (median 896 ops/s) |
| 16 | 138–155 / 3441–5020 / 257–291 (median 264 ops/s) | 139–162 / 1462–1735 / 260–309 (median 267 ops/s) |

- At 16 workers throughput is unchanged, and wounds and restarts drop by
  about 2.7×, as attempts show.
- At 4 workers throughput is about 45% lower. A younger transaction now
  blocks behind the queued older writer until that writer commits. Before,
  it took its read lock at once and often finished before it was wounded.
- The full profile's single cells show the same thing: wound-wait
  file-backed hot-key 1989 / 1974 / 893 / 540 / 247 ops/s at 1 / 2 / 4 / 8 /
  16 workers, against 2040 / 2005 / 1741 / 595 / 294 in the first round.
- That is the price of starvation freedom by construction; see the
  decision below.

## Needs the user's decision

1. **Wound-wait queue: keep it or revert it.** It is starvation-free by
   construction now (`ww_queued`). But wound-wait's file-backed hot-key
   throughput at 4 workers drops by about 45% (median 1627 → 896 ops/s); it
   is unchanged at 16. If the thesis prefers wound-wait's old throughput,
   revert that one commit. Wound-wait is then "starvation-free by timing,
   not by construction" (`ww_unqueued`), and the docs must say so.
2. **Benchmark numbers.** The cc-bench restarts now keep their timestamp.
   That changes what the wait-die and wound-wait rows measure, in every
   cell, not only the failing one. The matrix's wait-die / wound-wait /
   mvcc-wait-die / mvcc-wound-wait rows were measured with fresh restart
   timestamps; this round's full quick profile replaces them for the record.
   The thesis tables should take the new rows. With the wound-wait queue,
   take the wound-wait rows from the second full profile
   (`evidence/ccbenchB`).
3. **Merge.** The branch is ready to merge into the main line; this round did
   not merge it. After a merge, the interface reference should be
   regenerated (memory note). The change adds no trait or method, but it
   changes `WaitDie`'s doc comments.

Not a decision, for completeness: no other policy needs this fix. Strict
2PL and no-wait never wait, so they abort instead of starving; lock-based
wounds; optimistic validation and timestamp ordering hold no read locks.
MVCC wait-die takes no read locks either, but its queued writes still
refuse younger writers.

The lock-based policy (the Zero default) makes no starvation-freedom claim.
Its type doc says it "reads no registry, so a restart gets a new, younger
id". The manual (01, table of the seven policies) says only "Older wins by
wounding; younger fails". Manual 01's list of liveness limits names only
timestamp ordering's writer starvation. No doc was changed for it.

## Evidence

- Genoa `~/.cache/wasmtime-wait-die-20261123/evidence`: `scripts/`
  (`wd-*`, copies of the final-matrix `fm-*` and DAX `df-*` scripts with paths
  renamed), `quick/` (targeted runs, negative control, the threaded test 20
  times), `int-wd/` (CC policy grid), `suites-wd/`, `suites-base/`,
  `ccbench/unittest.log`, `zero/` and `cmp/` (machine-code compare;
  `zero/depinfo-check.txt`, `zero/clean-md5.txt`, `cmp/wdclean-vs-base`),
  `zero-failed-no-sibling/` (first attempt, missing sibling symlink),
  `cell-genoa/` (the cell on Genoa, tip code and fix), `chain.log`,
  `disk.log`, `README.txt`.
- Selene `/mnt/nvme-scratch/shisoft/wait-die/evidence`: `scripts/`
  (`wd-cell.sh`, `wd-selene.sh`, `wd-trace.patch`, `fix-98fca623c6.patch`,
  `wd-ccsum.py`), `cell/` (per cell and tree: `results`, run logs, raw
  JSONL; `trace-w16-a` and `trace-w16` hold the traced runs and
  `proc-samples.txt`), `ccbench/` (full quick profile: `summary.txt`,
  `results/`), `selene.log`, `README.txt`. Second round: `ccbenchB/` (full
  profile with the wound-wait queue), `cell/fixB-ww-w16` and
  `cell/ab-wdA-ww-w*`, `cell/ab-wdB-ww-w*` (the wound-wait A/B);
  `cell/fixB-ww-w16-shimfail` is a harness failure (a parenthesis in the git
  stand-in's commit string). The scripts are `wd-seleneB*.sh`, `B.patch` and
  `B-new.tar`.
- Build trees and targets were removed on both machines; only `evidence/`
  is kept (peak disk: Genoa 9.3G sampled, Selene about 4G).
- The model: `tests/transaction_gc_tla/wait_die_shared_lock_liveness/` with
  `evidence/`.
