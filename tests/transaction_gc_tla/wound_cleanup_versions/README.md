# A wounded transaction's cleanup and granule versions

Model for finding N2 of the freeze review (2026-11-26): under wound-wait (and
`LockBased`, which also wounds) the older transaction wounded a younger
writer, the victim's abort cleanup then advanced the version of every granule
it had acquired for writing, and the wounder failed its own read validation
("transaction read conflict: optimistic read version changed"). "Older wins"
did not hold through the commit.

The work on N2 found a second defect in the same scheme, a lost update under
`LockBased`: the refresh that followed every wounding acquisition overwrote
the wounder's read record, also when the record stood for a read it had
already made. The model covers both.

Runtime code: `TransactionState::bump_aborted_write_granules`,
`refresh_first_read_version_after_wound` and their callers
(`crates/wasmtime/src/runtime/transaction/state.rs`),
`TransactionRegionRuntime::acquire_granule_with`, `begin_terminal_commit` and
`check_terminal_owner_conflict` (`region_runtime.rs`), the lock tables in
`concurrency/{wound_wait,lock_table,lock_based}.rs`.

## What is modelled

- One granule: a home value, a version, a writer, read-lock holders.
  Transaction ids are timestamps; 1 is the oldest.
- A transaction may acquire the granule for reading and for writing, may read
  the home under its recorded version, and commits: commit validation
  (recorded version equals the current one), terminal commit, install of the
  staged write into the home, version bump, release. Commits of the granule
  are exclusive (the certification permit).
- `ReadLocks = TRUE` is wound-wait: shared read locks, an older requester
  wounds younger holders one at a time, a younger one waits, and an older one
  waits for a holder in its terminal commit. `ReadLocks = FALSE` is
  `LockBased`: owners only, an older requester wounds the owner, a younger one
  is refused, and a holder in its terminal commit refuses an older requester.
- Wounds are lazy: the victim loses its locks at once and cleans up in a later
  step of its own, possibly after the wounder has committed.
- A transaction that aborts by itself (refused, or failed validation) still
  bumps the version of what it acquired for writing; only a wounded
  transaction's cleanup differs between the cases.
- `AtomicSample = FALSE` splits a write acquisition as the runtime does
  (`acquire_granule_authority`): one step samples the granule's version, a
  later step asks the policy with that sample, and other transactions run in
  between. A grant records the sample. After a wound the record is
  refreshed with the version current then: a record this acquisition created
  always, a record of an earlier read only under `RefreshAlways` (the runtime
  before 2026-11-26). Read acquisitions sample atomically.

## Properties

| Name | Kind | Meaning |
| --- | --- | --- |
| `Safe` | invariant | lock holders are live; a writer excludes other readers (wound-wait); the home differs from the committed value only inside a terminal commit (staging) |
| `NoDirtyRead` | invariant | a transaction that passes commit validation read the value that is committed at that point: neither an uncommitted value (dirty read) nor one a later commit replaced (its own write would overwrite that commit: a lost update) |
| `NoSpuriousConflict` | invariant | no version check fails because of a wounded transaction's cleanup: only a commit, or a transaction's own abort, changed the version since it was sampled |
| `OldestNeverAborts` | invariant | wound-wait with `AtomicSample`: transaction 1 is never aborted |
| `NoWounderWin` | invariant (witness) | violated when a wounder passes validation after its victim cleaned up, which shows the fixed path is exercised |

## Cases

| Case | Expected | Meaning |
| --- | --- | --- |
| `ww_safe`, `lb_safe` | pass | the runtime since 2026-11-26: a wounded transaction's cleanup leaves the version alone |
| `ww_split_safe`, `lb_split_safe` | pass | the same with the version sampled in a separate step (`AtomicSample = FALSE`) |
| `ww_bump_wounded`, `lb_bump_wounded` | `NoSpuriousConflict` violated | the runtime before: the victim's bump fails the wounder's validation although nothing was committed |
| `ww_bump_wounded_oldest` | `OldestNeverAborts` violated | the same schedule aborts the oldest transaction |
| `lb_split_before` | `NoDirtyRead` violated | `LockBased` before 2026-11-26 (bump and unconditional refresh): T1 reads; T1 samples for its write; T2 commits; T3 takes the write lock; T1's acquisition passes on its stale sample, wounds T3, and the refresh moves T1's record past T2's commit; T1 validates and overwrites it. The lost update of the file-backed hot-key benchmark |
| `lb_split_refresh_always` | `NoDirtyRead` violated | the same without the bump: removing only the bump does not help (in the benchmark it lost more updates, since the wounder is no longer aborted by the victim's cleanup) |
| `ww_split_before` | pass (`Safe`, `NoDirtyRead`) | wound-wait before 2026-11-26 had no lost update: a reader holds a read lock, so no commit can intervene |
| `ww_split_oldest_witness` | `OldestNeverAborts` violated | with the separate sample the oldest transaction can still fail one validation: a commit, or a writer's own abort, lands between its sample and its acquisition, and its record is stale (M01 1.11 item 13). A conflict, not a wrong read |
| `ww_early_install` | `NoDirtyRead` violated | if a write reached the home when it is acquired, the wounder would read it; the fix relies on staging |
| `ww_early_install_bump`, `lb_early_install_bump` | `NoDirtyRead` violated | and the bump would not have prevented that: the wounder can commit before the victim's lazy cleanup. The bump never was the protection against a dirty read |
| `ww_wound_terminal` | `NoDirtyRead` violated | wounding a holder in its terminal commit exposes its partly installed write; the runtime never does (`check_terminal_owner_conflict`) |
| `ww_wounder_wins_witness`, `lb_wounder_wins_witness` | `NoWounderWin` violated | reachability witness |

## Limits

- One granule, three transactions, one attempt each (no restarts; restart
  priority and the wait queues are covered by `textbook_wait_die_wound_wait`
  and `wait_die_shared_lock_liveness`).
- Read acquisitions sample the version atomically; only the write
  acquisition is split (`AtomicSample = FALSE`).
- A terminal commit that fails after it started to install is not modelled
  (its abort keeps the bump).
- Safety only: `OldestNeverAborts` says nothing about how long the oldest
  transaction waits (see `wait_die_shared_lock_liveness`).
- MVCC is not modelled: snapshot reads take no version record; only
  unversioned granules (data and element segments, volatile objects) follow
  this model there.

## Run

`python3 check.py` (TLC from `~/.local/lib/tla2tools.jar`, or `TLA_JAR`).
Logs and `checks.json` go to `evidence/`.
