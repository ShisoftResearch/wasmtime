# Textbook wait-die and wound-wait (2026-11-18)

Until this change, wait-die and wound-wait were not the textbook schemes
(Rosenkrantz, Stearns and Lewis, 1978):

- `WouldWait` never blocked. `TransactionState::handle_conflict_action` turned
  it into an abort of the requester, so wait-die behaved like no-wait.
- A retry received a fresh `TransactionId`, which was also its timestamp, so a
  killed transaction restarted as the youngest. The schemes' starvation
  freedom did not hold.
- Wound-wait made exactly the decisions of the lock-based policy: an older
  requester wounded, and a younger one aborted instead of waiting.
- Reads took no lock. An older reader could be invalidated over and over by
  younger writers.

## Semantics now

Requester `T`, conflicting holders `H` (the writer of the granule, plus its
readers when `T` writes):

| Policy | `T` older than every `h` | `T` younger than some `h` |
| --- | --- | --- |
| wait-die | `T` waits | `T` dies (aborts, restarts with its timestamp) |
| wound-wait | `T` wounds each younger `h` and waits for any older one | `T` waits |

- **Locks.** Both policies now keep shared read locks and exclusive write
  locks (`concurrency/lock_table.rs`), like strict 2PL. A writer is also a
  reader. Read versions are still recorded and validated at commit.
- **Timestamps.** A transaction attempt keeps a unique `TransactionId`; its
  priority is a separate timestamp held in `TransactionTimestamps`
  (`concurrency/mod.rs`). One registry is shared by every shard of a
  concurrency-control domain: the shared region runtime's lock authority, or
  one local `ConcurrencyControlState`.
  - A first attempt's timestamp is its own id.
  - When an attempt aborts on a concurrency-control conflict, the abort path
    that sees the error (`func.rs` after a failed call, `libcalls`
    `abort_active_transaction_on_error`) calls
    `TransactionState::note_conflict_restart`. The next `begin` on that state
    registers the new attempt with the original timestamp.
  - Commits and other aborts do not carry a timestamp forward.
  - Conflict errors are recognised by `transaction_error_is_conflict`, which
    moved from `libcalls` to `transaction/mod.rs`.
- **Waiting.** `TransactionState::acquire_granule_authority_waiting` loops:
  1. Read the release epoch (`conflict_wait_epoch`).
  2. Acquire.
  3. On `WouldWait(h)`, block in `TransactionRegionRuntime::wait_for_conflict_holder`
     until the epoch changes, then retry.
  4. On `AbortOther(v)` (a wound), settle the victim, refresh this
     transaction's read version, and retry until no conflicting holder is
     left.

  The epoch is a `Mutex<u64>` plus `Condvar` (`ReleaseSignal`). Under a
  waiting policy it is bumped after every lock release, wound and end of a
  terminal commit, always after the authority locks are dropped. Under any
  other policy it is never touched (see the last item). Because the waiter reads the epoch before
  it acquires, no release between the acquisition and the wait is missed.
- **Queued requests (added 2026-11-23).** As first committed, a wait-die
  `WouldWait` recorded nothing, so younger readers kept joining the read set
  an older writer waited to drain, and the oldest never got the lock (the
  cc-bench file-backed hot-key cell hung; see
  `2026-11-23-wait-die-liveness.md`). A waiting request is now queued on its
  granule, and a younger requester that conflicts with an older queued
  request dies.

  Wound-wait had the same gap. An older writer wounds the younger readers
  one per acquisition and retries, and a wounded reader that restarted and
  read again before that retry was granted. The TLA+ case `ww_unqueued`
  shows the cycle; in the runtime only timing kept it rare. Wound-wait now
  queues every request it does not grant: one that waits, and one that
  wounded a holder but still has holders left. A younger requester that
  conflicts with an older queued request, and does not already hold the
  lock, gets `WouldWait` for that waiter and is queued too. An older
  requester ignores younger queued requests. Grant, release and being
  wounded dequeue.

  These queue waits go from younger to older, like wound-wait's own waits,
  so the waits-for graph stays acyclic. With the queue, both schemes are
  starvation-free by construction (`ww_queued` and `wd_queued` hold
  `Termination`).
- **Wound safety.** A holder that has begun its terminal commit is never
  wounded: `check_terminal_owner_conflict` turns an older requester's
  conflict with it into `WouldWait`. Wounds are lazy. The victim's locks are
  released in every shard at once, and the victim aborts at its next
  conflict, its commit, or when it wakes from a wait. A waiting victim is
  woken by the wound's notify.
- **Policies that do not wait** (lock-based, no-wait, strict 2PL, optimistic
  validation, timestamp ordering) decide conflicts as before. Lock-based now
  differs from wound-wait: it wounds an older-owned granule's younger owner,
  but a younger requester aborts instead of waiting.

  Correction (2026-11-22). As first committed (9a30d636e1), this note said
  these policies were "unchanged", but their hot path was not: every
  release and every end of a terminal commit bumped the release epoch and
  called `Condvar::notify_all` (two `FUTEX_WAKE` system calls per
  transaction, since Rust's `notify_all` always enters the kernel), every
  release locked the timestamp registry to unregister an attempt that was
  never registered, and every acquisition locked the epoch mutex to read
  `conflict_wait_epoch` first. Their decisions were unchanged, but Zero cold
  transactions became 6-13% slower than on the commit's parent (table,
  offset, offset+MVCC; Selene A/B on Rust 1.100, 2026-11-22). The only
  waiter on the epoch is `wait_for_conflict_holder`, which only a waiting
  policy reaches, so all three now depend on the policy's `WAITS` fact
  (`SELECTED_POLICY_WAITS`, a constant): `ReleaseSignal::notify` does
  nothing, `release_transaction` does not unregister (as `begin` does not
  register), and `TransactionState::acquire_granule_authority` makes one
  attempt without reading the epoch. Wait-die and wound-wait are not
  affected.

## Deviations from the textbook, and why

1. **A waiter that shares its thread aborts instead of waiting.** If another
   live transaction is registered on the waiter's thread (a suspended
   workspace, or another Store's transaction on that thread), the waiter
   aborts as a conflict and restarts with its timestamp. Blocking would stall
   that transaction, which nothing else can run.
   - TLA+ found the deadlock that a narrower rule allowed. A thread whose
     waiter blocks it can hold another transaction's lock that a third
     transaction waits for.
   - In the usual deployment, one Store per thread with one transaction at a
     time, this never triggers.
   - A local (unshared) authority never waits for the same reason; it has
     only one thread.
2. **Safety timeout.** A wait gives up after 30 s with "transaction conflict
   would wait for transaction N: timed out", reported as a conflict. Waits
   follow timestamp order, so the lock table cannot form a cycle. The timeout
   only turns an unforeseen dependency outside the lock table into an abort
   instead of a hang.
3. **MVCC.** Under MVCC, persistent-object reads use the snapshot and take
   no lock; only writes go through the policy. Waiting for a writer can still
   end in a first-committer-wins abort when the holder commits. That is
   correct, and the restart keeps its timestamp.
4. **What counts as a restart.** "Restart" means the next transaction begun
   on the same `TransactionState` after a conflict abort. If the host runs a
   different transaction next, that transaction inherits the old timestamp.
   This is safe (live timestamps stay unique), but it gives the new
   transaction the old one's priority.

5. **Never wait while holding a lock the holder may need.** The lock table
   cannot see host locks. The volatile benchmark backend shares one
   `Mutex<TMemory>` between workers. A worker that waited while holding it
   blocked the very holder it waited for, and every write-skew cell hung
   until the watchdog fired. The benchmark therefore runs each TMemory access
   under `TransactionState::with_deferred_conflict_waits`:
   - a needed wait is recorded rather than performed, and reported as
     `DEFERRED_CONFLICT_WAIT`, which is not a conflict;
   - the access drops the mutex and completes the wait with
     `complete_deferred_conflict_wait`;
   - it then retries. The transaction keeps its locks, and granule
     acquisition is idempotent.

   Real Stores do not share a `TMemory` across threads, so they do not need
   this. Any other embedder that holds a cross-thread lock around a
   transactional access must do the same.

## Tests whose premise read locks remove

Like strict 2PL, wait-die and wound-wait now hold read locks, so a writer
cannot proceed while an older (wait-die) or any (wound-wait) reader holds the
granule. Tests built on concurrent optimistic reads are excluded for these
policies, as they already were for strict 2PL:
- `single_version_tblock_commit_conflicts_route_all_exits_to_handler`;
- `changed_materialized_publication_invalidates_suspended_reader_version`.

Tests where the first conflict is now a wait (an abort, on the same thread)
accept that outcome:
- `higher_transaction_id_cannot_write_lower_owned_object`;
- `aborting_suspended_transaction_releases_only_its_locks`;
- `shared_region_runtime_detects_cross_thread_write_conflict`;
- `shared_runtime_deref_rejects_refreshed_payload_under_stale_read_authority`;
- `single_version_tfunc_certification_prevents_write_skew`.

In the last of these, the wounded transaction reports "conflict-aborted". The
A + B >= 1 invariant and "at most one commits" are still checked.

## Model

The liveness of the oldest waiter under shared read locks is checked
separately, in `tests/transaction_gc_tla/wait_die_shared_lock_liveness`
(2026-11-23); this model checks safety only.

`tests/transaction_gc_tla/textbook_wait_die_wound_wait` (see its README)
covers three contexts on two threads, opposite lock orders, kept or fresh
timestamps, lazy wounds and the commit point.

| Case | Result |
| --- | --- |
| `wd_safe` | 58,145 distinct states, no violation, no deadlock |
| `ww_safe` | 190,327 distinct states, no violation, no deadlock |
| `*_fresh_timestamps` | violates `KilledOnlyByOlder` |
| `wd_wait_both_directions` | violates `NoWaitCycle` |
| `ww_wound_committing` | violates `NoWoundAfterCommitPoint` |
| `*_same_thread_wait` | violates `NoWaitCycle` |
| witnesses | a restarted transaction commits; a cross-thread wait happens |

## Tests

- Policy unit tests (`transaction/tests.rs`):
  - an older writer wounds a younger owner;
  - a younger requester waits for an older holder;
  - readers share, and writers respect read locks;
  - several younger holders are each wounded before the grant;
  - a restarted transaction keeps its priority;
  - stale read versions are rejected without wounding;
  - wait-die waits or dies as the table above says.
- Threaded tests (`textbook_waiting_tests`):
  - a waiter blocks until the holder releases (older under wait-die, younger
    under wound-wait);
  - a wounded waiter wakes and aborts;
  - a waiter whose thread runs a suspended transaction aborts at once;
  - a conflict restart keeps its timestamp across repeated restarts, and a
    plain abort does not.

## Effect on results

The concurrency-control benchmark numbers for wait-die and wound-wait taken
before this change measured "abort on every conflict" with fresh timestamps.
They must be rerun with
`scripts/transaction-cc-bench.py --policies wait-die,wound-wait`. Results for
the other policies are unaffected.
