# Textbook wait-die and wound-wait

Model of the runtime's wait-die and wound-wait
(Rosenkrantz, Stearns and Lewis, 1978), as implemented in
`crates/wasmtime/src/runtime/transaction/concurrency/{wait_die,wound_wait,lock_table}.rs`,
`TransactionRegionRuntime::wait_for_conflict_holder` and
`TransactionState::acquire_granule_authority_waiting`.

## What is modelled

- Contexts are transactional workspaces running on threads. Contexts 1 and 2
  share thread 1 (a suspended workspace, or another Store on that thread);
  context 3 runs on thread 2. A waiting context blocks its whole thread.
- Each context runs `MaxTxns` transactions. A transaction locks `Order[c]` in
  order (threads 1 and 2 use opposite orders), then commits.
- A transaction's priority is its timestamp. A transaction killed by the
  protocol restarts with its original timestamp (`KeepTimestamp`).
- Conflicts:
  - wait-die: an older requester waits, a younger one dies;
  - wound-wait: an older requester wounds the holder, unless the holder began
    its terminal commit (then it waits); a younger requester waits.
- A context waits only when it is the only live transaction on its thread;
  otherwise it aborts and restarts. This includes a holder on the same
  thread.
- Wounds are lazy, as in the runtime: the victim loses its locks at once,
  may still take free locks, and aborts at its next conflict, wait or commit.

## Invariants

| Invariant | Meaning |
| --- | --- |
| `NoWaitCycle` | the waits-for graph, including "blocked by a waiter on my thread", has no cycle |
| `NoWoundAfterCommitPoint` | a holder that began its terminal commit is never wounded |
| `KilledOnlyByOlder` | a transaction is killed only by one that began before it; with finitely many such transactions it is killed finitely often, so it is not starved |
| `ExclusiveLocks` | only live contexts hold locks |

TLC's deadlock check is on: in the safe cases every state either has a
successor or is the final state.

## Cases

| Case | Expected |
| --- | --- |
| `wd_safe`, `ww_safe` | `Safe` holds, no deadlock |
| `wd_fresh_timestamps`, `ww_fresh_timestamps` | restarting with a fresh timestamp violates `KilledOnlyByOlder` (starvation) |
| `wd_wait_both_directions` | letting younger requesters wait too violates `NoWaitCycle` |
| `ww_wound_committing` | wounding a committing holder violates `NoWoundAfterCommitPoint` |
| `wd_same_thread_wait`, `ww_same_thread_wait` | waiting while the thread runs another transaction violates `NoWaitCycle` |
| `*_restart_commits_witness` | a restarted transaction reaches its commit point |
| `*_cross_thread_wait_witness` | a context blocks on another thread's holder |

An earlier version allowed a wait whenever the direct holder ran on another
thread. TLC found the deadlock: context 2 (oldest) waits on thread 1 for
context 3; context 3 waits for context 1, which holds a lock but cannot run
because thread 1 is blocked. The "only live transaction on its thread" rule
fixes it, and the runtime checks it with `TransactionTimestamps::shares_thread`.

Bounds: three contexts on two threads, two granules, two transactions per
context, eight timestamps. Run `./check.py`; it writes `evidence/`.

## Not modelled

- Shared (read) locks. They add more holders per granule but no new waits-for
  direction: the policies compare the requester with every conflicting
  holder, so all waits still follow timestamp order. They do affect
  liveness, which this model does not check (its invariants are safety
  properties): an older writer waiting for younger readers could be starved
  by readers that keep restarting. See `../wait_die_shared_lock_liveness`
  (2026-11-23).
- The MVCC/optimistic commit-certification latch. A committer takes latches
  only after it holds its locks and never waits on the lock table while
  holding them, so it adds no cycle.
- The 30 s safety timeout on a wait, which only converts an unforeseen
  dependency into a conflict abort.
