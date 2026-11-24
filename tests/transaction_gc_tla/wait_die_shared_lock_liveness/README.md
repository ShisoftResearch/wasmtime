# Wait-die liveness over shared read locks

Liveness model of wait-die (and, for comparison, wound-wait) over the
shared-read / exclusive-write lock table of
`crates/wasmtime/src/runtime/transaction/concurrency/{wait_die,wound_wait,lock_table}.rs`,
with the waiting loop of `TransactionState::acquire_granule_authority_waiting`.
It covers what `textbook_wait_die_wound_wait` leaves out ("Not modelled:
shared (read) locks") and what that model cannot express: that model checks
safety invariants only, and `KilledOnlyByOlder` bounds how often a
transaction is killed, not how long it waits.

Written for the cc-bench failure of the final pre-freeze matrix (2026-11-23):
wait-die / file-backed / hot-key / 16 workers committed nothing within the
watchdog. See `docs/shisoft/2026-11-23-wait-die-liveness.md`.

## What is modelled

- One hot granule. Each context runs one transaction on its own thread: read
  the granule (shared lock), write it (upgrade), commit. This is the hot-key
  increment.
- Timestamps are kept across restarts, so a context's timestamp is its
  number; context 1 is the oldest.
- Conflict rules, for requester `c` in mode `m`, holders `H` (the writer, plus
  the other readers for a write):
  - wait-die: die if some `h` in `H` is older; wait if `H` is non-empty and
    all younger; otherwise granted;
  - wound-wait: wound one younger `h` (the victim loses its locks and
    restarts), wait if every `h` is older, otherwise granted. One victim per
    step, as the runtime returns one `AbortOther` per acquisition and retries.
- A waiter sleeps until the next release (die, wound or commit: each bumps
  the release epoch, `ReleaseSignal::notify`) and then retries.
- `Queued` is the fix: a waiting request counts against later requesters.
  Under wait-die a requester dies if an older context is queued on the
  granule in a conflicting mode (either side writes).
- Fairness: weak fairness on every context's steps. A woken waiter does
  retry; nothing else is assumed about timing.

## Properties

| Name | Kind | Meaning |
| --- | --- | --- |
| `Safe` | invariant | types; shared/exclusive compatibility (`writer # 0 => readers = {writer}`); only live contexts hold locks |
| `Termination` | temporal | every context commits (so the oldest is never starved) |
| `NoDieOnQueue` | invariant (witness) | violated when a requester dies on a queued request, which shows the fix is exercised |

## Cases

| Case | Expected | Meaning |
| --- | --- | --- |
| `wd_queued` (4 contexts), `wd_queued_five` (5) | pass | with the queue, every context commits |
| `wd_unqueued` (3), `wd_unqueued_two` (2) | `Termination` violated | the runtime before the fix. The lasso needs one younger context: the oldest waits to upgrade; the younger one dies when it writes, which wakes the oldest; the younger one restarts and reads again before the oldest retries; the oldest sees a reader and waits again. |
| `ww_unqueued` | `Termination` violated | wound-wait has the same lasso in the model: the oldest wounds the younger reader, which restarts and reads again before the oldest's retry. In the runtime the wounder retries at once, without sleeping, while the lazily wounded victim must notice the wound, abort, back off and begin again first, so the window is tiny. The cc-bench wound-wait cells complete. Not changed; see the note. |
| `wd_queued_die_witness` | `NoDieOnQueue` violated | the queue does make younger requesters die |

Run `./check.py` (TLC jar `~/.local/lib/tla2tools.jar`, or `TLA_JAR`); it
writes `evidence/` (one log per case and `checks.json`).

## Not modelled

- Several granules, and transactions that wait on more than one granule.
  Waits still go from older to younger only (the queue makes younger
  requesters die, never wait), so the waits-for graph stays acyclic; the
  deadlock-freedom of `textbook_wait_die_wound_wait` is unchanged.
- Threads shared by several contexts (covered by `textbook_wait_die_wound_wait`).
- MVCC, where reads take no lock: the starving read-then-upgrade pattern
  does not arise, but queued writes still refuse younger writers.
- New transactions after a commit. A new transaction is younger than every
  queued one, so it dies on the queue like a restart does.
