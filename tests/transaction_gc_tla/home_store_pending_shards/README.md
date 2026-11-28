# Home-store pending-shard bits

Model of `PendingShards` in
`crates/wasmtime/src/runtime/transaction/home_versions.rs`
(`docs/shisoft/2026-11-28-mvcc-redo-drain.md`). The two store-wide sweeps,
`advance_all` (Redo installs, Undo pruning) and `collapsed_chain_candidates`
(the release scan), visit only the shards whose bit is set. The question is
whether a race between a write section setting a bit and a sweep clearing it
can lose a shard that holds work, so that an uninstalled Redo image or a
collapsed chain outlives the last drain (a lost wakeup).

The `inplace_version_store` specs do not model the sweeps: their `Install`,
`Advance` and `Release` actions fire for any object whenever the pins allow,
which is a perfect drain, and they leave the 64-way sharding out. So this is
a separate spec of the drain protocol, with chains abstracted to their length
class.

- **State.** Per writer's object: `img` (uninstalled images; the chain has
  more than one entry), `single` (the chain is one committed entry). Per
  shard: `advBit`, `relBit`, the write holder and the read holders. The
  install-service flag `req`. Writers 1 and 2 share shard 1, writer 3 is
  alone in shard 2.
- **Writers** (writer 2 `Commits` = 2 times, so it re-registers in shard 1
  after a sweep may have cleared the bit; writers 1 and 3 once, which bounds
  the state space to about 80 million states per case): open the own snapshot, take the write lock
  (the bit is set while it is held, as `write_shard(index, ShardWork::GROWS)`
  does), register an image, unlock, finish the snapshot, which requests the
  install service. Under MVCC Redo the committer's own snapshot always holds
  its image back, so the install waits for a drain.
- **The long reader** `R` (one session) blocks every install and release
  while open (an older snapshot or a GC pin) and requests a drain when it ends.
- **Drainers** (two): take the request (one flag; requests coalesce), load
  the advance mask once, visit each set shard under its read lock and clear
  its bit when the shard has no candidate, then install each candidate under
  the write lock if nothing holds it back (marking the release bit,
  `ShardWork::SHRINKS`); then load the release mask, visit each set shard
  under its read lock, clear its bit only when the shard has no single-entry
  chain, and release what `R` allows under the write lock.
- **Busy shards**: a sweep either waits for a shard or candidate another
  thread holds (what the code does) or skips it (the `SweepWait::SkipBusy`
  variant explored and reverted on the branch, see the design doc section
  6), so both choices are explored whenever a lock is held. A skipped shard keeps
  its bit; an advance sweep that skipped anything requests the install
  service again at its end (`after_sweep_skipped`); a skipped release shard
  is left for the release sweep after the next drain.

## Invariants

| Invariant | Meaning |
| --- | --- |
| `PendingCoversWork` | for every shard with no write section running: a chain with images implies the advance bit, a single-entry chain the release bit (the `PendingShards` invariant; the test build asserts it at every sweep) |
| `QuiescentDrained` | when every writer is done, `R` is closed, nothing is requested and no drainer runs, no image is uninstalled and no collapsed chain is resident: the last drain saw everything |
| `NoSkippedShard` | witness only: some drain loaded a mask without some shard |

TLC's deadlock check is off: the bounded run ends in terminal states.

## Cases (`./check.py`, results in `evidence/checks.json`)

| Case | Expected |
| --- | --- |
| `safe` (the design) | `TypeOK`, `PendingCoversWork`, `QuiescentDrained` hold |
| `redundant_mark_after_unlock` (the bit is set right after the write lock is released) | `QuiescentDrained` holds: a clear needs the read lock, so a sweep that could clear the bit sees the image first |
| `bad_mark_before_lock` (the bit is set before the write lock is taken) | violates `QuiescentDrained`: a sweep clears it between the set and the registration |
| `bad_clear_after_unlock` (the sweep clears after releasing the read lock, on what it saw) | violates `QuiescentDrained` |
| `bad_clear_after_install` (the sweep clears once its candidates are done, without looking again) | violates `QuiescentDrained`: an image registered after the scan is lost |
| `bad_release_clear_on_candidates` (the release sweep clears when nothing is releasable now) | violates `QuiescentDrained`: a chain that becomes releasable when `R` ends is never visited again |
| `bad_no_release_mark` (an install does not set the release bit) | violates `QuiescentDrained` |
| `bad_skip_without_request` (a sweep skips a held shard or candidate and does not request the service again) | violates `QuiescentDrained` |
| `witness_skip` | `NoSkippedShard` violated: a drain skips a clean shard |

Results (TLC 2.19, OpenJDK 25, 8 workers, on the laptop): 9 of 9 as expected;
distinct states: `safe` 82,028,859, `redundant_mark_after_unlock`
112,437,893; the violations were found after 3.3-82 million states
(`evidence/checks.json`, one log per case).

## Abstractions and non-claims

- TLC explores sequentially consistent interleavings; the memory-model part
  of the argument (the bit is set by a release RMW under the lock, the
  request flag is an RMW so the drain that takes it synchronises with every
  requester) is in the design doc, not checked here.
- Values, stamps, certification and the version rules are out of scope (the
  `inplace_version_store` specs check them for a perfect drain). Every
  install is "the newest image"; `R` stands for every pin that can hold an
  install or a release back (an older snapshot, the GC E pin, the domains
  still holding the object's chain).
- The own publish's install attempt is not modelled: under MVCC Redo it is
  always held back by the committer's own snapshot. A store-entry gate on the
  request (`advance_in_place` requests only while the store holds an image)
  is modelled as "some image exists"; `R`'s end requests unconditionally.
- The release sweep only runs after an advance sweep, as
  `service_home_installs` does.
