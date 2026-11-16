# Sharded optimistic certification: bounded protocol check

Run `python3 check.py` here. Requires Java and tla2tools.jar; `TLA_JAR`
overrides its default path. The safe check must finish exhaustively with no
error, including deadlock checking. Each negative control and witness must fail
with exit 12 on its named invariant. Logs, state counts, the Java version, the
jar hash and the source hashes go to `evidence/`.

Code: `crates/wasmtime/src/runtime/transaction/concurrency/optimistic_certification.rs`.

Scope: two shards, one granule each, and four repeating transactions:

- t1 writes g1.
- t2 reads g1 and g2.
- t3 writes g2.
- t4 reads g1 and writes g2.

t2 and t4 span both shards. t1 and t3 are disjoint and can hold at once.

**Acquisition.** An acquisition locks its footprint's shards in ascending
order. It checks each shard's granules as it locks that shard.

- **All compatible:** it reserves every granule and unlocks.
- **A shard blocks:**
  1. It unlocks every other shard and keeps the blocking one.
  2. It rechecks that shard under its lock.
  3. If still blocked, it counts itself a waiter and waits on that shard's
     condition variable. Waiting releases the lock in the same atomic step.
  4. Once woken, it retakes the lock, uncounts itself, unlocks, and starts
     over.

**Release.** It takes one shard at a time: lock, release that shard's latches,
read the waiter count, unlock. Then it notifies all if the count was nonzero.
Waits may wake spuriously.

Invariants (`Safe`):

- `LatchesExclusive`: a writer excludes all readers.
- `HeldReserved`: a holder's reservations are intact.
- `NoStrandedWaiter`: a sleeping waiter is blocked on its shard, or a notify
  of that shard is pending. No wakeup is lost, even though notifies happen
  after unlocking and only when the count is nonzero.
- `WaitersCounted`: each shard's count equals its sleeping or waking waiters.

Negative controls:

- `SkipNotify`: release never notifies. `NoStrandedWaiter` must fail.
- `NotifyWithoutCount`: a waiter drops the shard lock before registering.
  `NoStrandedWaiter` must fail.
- `CheckUnlocked`: an earlier shard is unlocked once checked, so the final
  reservation is not all-or-nothing. `LatchesExclusive` must fail.

Witnesses: an acquisition that waited later holds, and t1 and t3 hold at once.

This is safety only, with no fairness or progress. Quarantine for recovery
(address-offset builds), poisoning and the test hooks are not modeled. Within
a shard, reservations and releases are atomic under that shard's lock.
