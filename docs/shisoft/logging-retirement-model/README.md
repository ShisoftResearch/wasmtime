# Log retirement: model check

`model.py` is an explicit-state model checker for retiring committed
transactions' log blocks. It decides two things: whether retirement belongs at
commit or at GC, and which guards each placement needs under Zero, Undo and
Redo.

## What is modelled

- **Stores and transactions.** Two stores each run transactions on one or two
  granules, under lock-based concurrency control. Each transaction runs its
  scheme's commit sequence:
  - Undo and Zero: image, home, commit bit, chunk retirement, cleanup.
  - Redo: image, commit bit, install, chunk retirement, cleanup.
- **Failures.** A commit can fail once its image is durable. Image-chunk
  retirement can fail and be retried later.
- **Crashes and recovery.** One crash may happen at any reachable state.
  Recovery follows the runtime:
  - Undo and Zero apply the oldest required undo image above the committed
    floor.
  - Redo takes the newest committed image and replays it only if its body is
    present, as in `materialize_redo_backends`.
  - After recovery the issuer restarts above every live stream and the seal's
    birth floor, and each store runs one more transaction.
- **Zero's GC.** A control capture records the live streams, a birth floor,
  and the abandoned (uncommitted) streams, which recovery under that seal
  discharges. Control retirement retires captured streams that are obsolete.
- **Retirement policies.**
  - At commit: each store queues its committed streams and retires all but
    the newest.
  - At GC: a GC action retires all eligible blocks except the newest
    committed stream.
  - Optionally, recovery retires the pending images it has resolved.

## Invariants

- **DURABLE:** after recovery, each home holds its last committed value.
- **NAMES:** no stream name that was ever written durably is issued again.
- **SEAL:** under Zero, every stream the selected seal captured is still
  present or was retired by control retirement.

## Guards

- **keep newest:** keep each store's newest committed block (at GC, the
  newest overall).
- **block:** stop retiring once an uncommitted undo image may exist, after a
  failed commit or when recovery finds one.
- **deferred:** wait while any image-chunk retirement is outstanding or was
  left behind by a crash.
- **seal:** under Zero, never retire a stream the selected seal captured.

## Results

The bound is 2 stores, 2 transactions per store before the crash and 1 after,
and one crash. The full runs are in `results-*.txt`.

| Guard removed | Zero | Undo | Redo |
|---|---|---|---|
| none (all guards, at commit or at GC) | ok | ok | ok |
| keep newest | NAMES | NAMES | NAMES |
| block | DURABLE (2 granules) | DURABLE (2 granules) | ok |
| deferred | ok | ok | DURABLE |
| seal (at commit) | SEAL | n/a | n/a |

Commit-time and GC-time retirement are equally correct, and need the same
guards. With commit-time retirement, a store never holds more than its newest
committed block plus the one in flight. GC-time retirement lets blocks pile up
between collections.

The runtime measurements settle efficiency in favour of commit-time
retirement. A fresh log block costs a first-touch page fault, about 4 µs on
Optane fsdax. A retired block is reused with its pages already mapped. Under
Zero without retirement a commit took 42.0 µs; under Undo with retirement,
38.8 µs.

**Decision:** retire at commit, in every scheme. Each scheme applies the
guards the model requires:

| Scheme | Guards |
|---|---|
| Zero | keep newest, block, seal; waits while a capture is in progress |
| Undo | keep newest, block |
| Redo | keep newest, deferred |

Deferred is applied in every scheme. Undo and Zero don't need it, but it costs
nothing in practice.

## Corrections made while modelling

- **Redo recovery rule.** The first Redo rule replayed the newest committed
  image *among those with a body*. It reported Redo as broken even without any
  retirement. The real recovery takes the newest committed image and replays
  it only if its body is present. With the model fixed, Redo without
  retirement is correct.
- **Zero GC model.** The first Zero model lacked discharge of abandoned
  streams under a seal. It reported a lost commit even without any new
  retirement. That was also a gap in the model, not in Zero.

## Seal-cut mode: clearing the reopen flags (2026-11-22)

Question: may the runtime stop honouring the flags reopen sets for an
earlier process's leftovers once a control seal of its own discharges them,
and at which point? `--seal-cut` adds to the model:

- **Reopen flags, as in the runtime.** Reopen sets the leftover flag
  (`leftover_image_chunks`) when any image chunk is live, and the block with
  its reopen origin when a possible uncommitted undo image exists. A failed
  commit sets the block's failure origin, which nothing clears. Both guards
  hold commit-time retirement back as before.
- **Seals in every scheme.** Offsets run a control capture under Undo and
  Redo too. A capture needs every store idle and records every live stream;
  its install (durable, selected) is a separate step that may fail instead
  (the old seal stays selected), and no store begins between the two (user
  admission is closed). The seal guard applies in every scheme.
- **Control retirement of an installed seal**, in the process that installed
  it: it retires captured blocks with their image chunks one at a time, may
  stop anywhere (a source guard or a protected extent leaves a chunk), and
  then reports done.
- **The cut.** Recovery under the selected seal reads no entry of a stream it
  captured: a quiescent capture records every application stream as
  abandoned, and `control_activation::recover_selected` skips discharged
  streams.
- **Seal-cut action**, `--clear`: `never` is the runtime before 2026-11-22;
  `retire` clears both reopen flags when the
  control retirement reports done (the code); `install` when the seal is
  installed. Negative controls: `capture` clears at the capture, before the
  seal is durable; `reopen` at reopen (the flags are never set);
  `uncovered` at reopen when a seal is already selected (one the earlier
  process published, whose cut does not cover the leftovers).
- **Two crashes**, each at any reachable state: the first makes the
  leftovers, the second checks DURABLE and SEAL under whatever seal is then
  selected, and NAMES as a floor check at that reopen (no name already
  written at or above the issuer's floor), so the third process runs no
  transaction.
- **Search.** States are canonical under store symmetry and kept as 64-bit
  fingerprints (hash compaction, as TLC's); a collision can only hide states.
  A violation is searched again with parents kept, for its trace.

Bound: 2 stores, 1 transaction per store before the first crash (it leaves
the leftover: a committed image whose chunk is live, or an uncommitted
image), 2 per store after it (a store's second commit retires its first
block), 1 capture, 2 crashes. Each scheme runs on one granule with failing
chunk retirement and on two without, as Zero above; the negative controls run
on two granules with failing chunk retirement too.

Results (states; `results-seal-cut-*.txt`). In seal-cut mode Zero and Undo
are the same model: both log undo images, and captures and the seal guard
apply in every scheme; their rows agree.

| `--clear` | Zero/Undo g1 | Redo g1 | Zero/Undo g2, no chunk failures | Redo g2, no chunk failures | Undo g2 | Redo g2 |
|---|---|---|---|---|---|---|
| never | ok 1,418,486 | ok 1,418,486 | | | | |
| retire (the code) | ok 1,358,188 | ok 1,358,188 | ok 68,206,337 | ok 68,206,337 | not finished | not finished |
| install | ok 1,297,116 | ok 1,297,116 | ok 63,278,469 | ok 63,278,469 | | |
| capture | ok 1,309,556 | ok 1,309,556 | DURABLE 865,668 | DURABLE 1,647,910 | DURABLE 1,153,245 | DURABLE 2,290,506 |
| reopen | ok 1,331,238 | ok 1,331,238 | DURABLE 310,501 | DURABLE 626,056 | DURABLE 381,116 | DURABLE 790,726 |
| uncovered | ok 1,422,506 | ok 1,422,506 | DURABLE 1,033,924 | DURABLE 1,974,769 | DURABLE 1,395,546 | DURABLE 2,800,127 |

Zero g1 with 2 captures (one may fall in the first process): retire ok
12,762,162; install ok 9,311,144; capture, reopen, uncovered ok. Redo g2 with
only the leftover flag cleared at reopen: DURABLE (790,726), the same trace.

- **The clear is safe where the code makes it**, and at the install too, in
  every scheme: once a seal of this process is selected, its cut covers every
  leftover, and recovery under it never reads one.
- **One granule hides every early clear**, as it hides the block and the
  deferred guard above: with one granule a store's newer commit supersedes
  the leftover on the same granule. Two granules show each early clear
  unsafe.
- **Counterexamples.** Undo, `reopen`: the first process leaves an
  uncommitted image on granule 0 (`begin image crash`); after the reopen a
  store commits on granule 0, then on granule 1, and the second commit
  retires the first's block, so the granule-0 floor is gone and the second
  crash rolls granule 0 back to 0 (last committed 2). Redo, `reopen`: the
  leftover is a committed image whose chunk is live (`begin image lp
  crash`); the same two commits retire the newer granule-0 block, and the
  second crash replays the leftover (granule 0 recovered 1, last committed
  2). `capture`: the same, with `capture install-fail` between the two
  commits: the flags are cleared but no seal becomes durable. `uncovered`:
  `capture install` in the first process, before the leftover: the seal
  selected at the reopen does not cover it.
- **Not run to the end:** Undo and Redo on two granules with failing chunk
  retirement under `retire` (and `install`). For Redo the exact search
  passed its 60-million-state limit and a breadth-first fingerprint search
  was stopped after 3.8 h (49 GB); for Undo a depth-first search was stopped
  after 1.2 h (8.7 GB, beyond the 68 million states of the run without chunk
  failures). None had found a violation.
  The positives are therefore checked as Zero is above: two granules without
  chunk failures, and one granule with them. Chunk failures only feed the
  in-process deferred guard, which the clear does not touch.

## Running

```
python3 -I model.py --granules 2 --schemes undo,redo
python3 -I model.py --granules 1 --schemes zero
python3 -I model.py --granules 2 --schemes zero --no-chunk-failures
```

Zero with two granules and chunk failures exceeds 50 million states, so Zero
is checked with failing chunk retirement on one granule, and with two
granules without it.

Seal-cut mode (results in `results-seal-cut-*.txt`; a file holds the output
of each invocation in turn). With `S="--seal-cut --transactions 1
--after-crash 2 --crashes 2 --policies commit"`:

```
python3 -I model.py $S --granules 1 --schemes zero --clear never,retire,install,capture,reopen,uncovered
python3 -I model.py $S --granules 1 --schemes zero --captures 2 --clear retire,install,capture,reopen,uncovered
python3 -I model.py $S --granules 1 --schemes undo,redo --depth-first --clear never,retire,install,capture,reopen,uncovered
python3 -I model.py $S --granules 2 --schemes zero --no-chunk-failures --clear retire
python3 -I model.py $S --granules 2 --schemes zero --no-chunk-failures --clear capture,reopen,uncovered
python3 -I model.py $S --granules 2 --schemes undo|redo --no-chunk-failures --depth-first --clear retire|install
python3 -I model.py $S --granules 2 --schemes undo,redo --no-chunk-failures --clear capture,reopen,uncovered
python3 -I model.py $S --granules 2 --schemes undo|redo --clear capture,reopen,uncovered
python3 -I model.py $S --granules 2 --schemes redo --clear reopen --clear-flags leftover
```

`--depth-first` visits the same states (the counts agree) and keeps only the
current path; a violation is then searched again breadth first for the
shortest trace. The two-granule positives take 40 minutes and 5 GB each depth
first; with failing chunk retirement they did not finish (see Results).

Without `--seal-cut` the model is unchanged: the recorded runs above
reproduce exactly (checked for `--granules 1 --schemes zero`).

## Held image streams (2026-11-28)

`held_streams.py` checks the design of G1 and G2
(`docs/shisoft/2026-11-27-logging-cost-model.md` section 5): an image-only
commit no longer ends its stream. The stream keeps its lease, the next
commit appends to the same log block and image chunk, and the chunk and the
block are retired only once the stream ends (half-full block, abort with
effects, deferred Redo install). `model.py` models one block and one chunk
per transaction and cannot express this, so the new model has per-stream
log blocks with many transactions' entries and per-chunk liveness. Its rules
are the runtime's (`TransactionState::finish_commit_lp_cleanup`,
`retire_committed_image_logs`, `region_runtime/held_images.rs`); the module
docstring lists them.

What changes in the guards:

- **birth (new, Redo).** A held stream keeps committed images' bodies live
  after their homes are installed. If a newer image of the same granule sits
  in a block that is retired, recovery's rule (newest committed image,
  replayed if its body is live) picks the older live one and replays a stale
  value. The old "deferred" guard (no live chunk anywhere) would block every
  retirement while any Store holds a stream. Instead every held stream
  registers a birth stamp before its first holding commit unlocks its
  granules, and every ended stream a close stamp from the same clock; a block
  is retired only if no registered stream was born before it closed. Any
  image older than one in the block was committed, under the granule lock,
  before the block closed, so its stream was registered before that.
- **taking (new).** An idle held stream (its owner between transactions)
  that holds a retirement back may be taken: another state retires its
  chunks and drops its registration under the registry lock. The owner marks
  its stream busy before its next transaction's first durable effect, so a
  take never retires a chunk holding an uncommitted image; the owner's next
  image opens a fresh chunk. This bounds retirement delay by idle Stores.
- **deferred Redo installs** end the stream; the stream's chunks (which the
  deferred commit's images share) retire with the deferred retirement after
  the install, as before.
- **aborts** end the stream. Redo retires its chunks (homes untouched, held
  images installed). Undo leaves them live (the uncommitted image may be
  required) and drops the registration: Undo needs no birth guard.
- keep newest, block (Undo) and deferred (failed chunk retirements and
  deferred installs) are unchanged.

Results (2 stores, 2 granules, 2 transactions per store, one crash at any
state, aborts, chunk failures, Redo installs that may defer; states are
canonical under store symmetry, 64-bit fingerprints):

| Policy | Undo | Redo |
|---|---|---|
| held (the design) | ok 454,993 | ok 3,345,319 |
| per-commit (the old design) | ok 152,643 | ok 1,743,719 |
| no-take | ok 452,225 | ok 3,334,727 |
| no-birth | ok 453,929 (Undo needs none) | **DURABLE** 1,422,792 |
| no-keep-newest | **NAMES** 231 | **NAMES** 535 |
| no-block | **DURABLE** 34,350 | n/a |
| retire-on-defer | n/a | **DURABLE** 89 |
| take-busy | **MISSING** 205,248 | **DURABLE** 988,706 |

`results-held-g2t2-positive.txt` and `results-held-g2t2-controls.txt` have
the traces. With 3 transactions per store on 1 granule
(`results-held-g1t3.txt`): held Undo ok 203,045, Redo ok 6,468,069; one
granule hides the no-birth and take-busy controls (as it hides the block
guard above: a store's newer commit on the only granule supersedes the
stale image), so the script reports them as unexpected there. The Redo no-birth trace is the hazard itself:
store 1 commits g0 and holds it; store 2 commits g0 again, ends its stream,
then commits on a new stream, which retires the first; the crash replays
store 1's stale image of g0.

```
python3 -I held_streams.py                       # every policy, both schemes (6.5 min)
python3 -I held_streams.py --granules 1 --transactions 3 --policies held,no-birth,take-busy
```

## Install groups (2026-11-28)

`held_streams.py` now also models deferred Redo installs as install groups
(`docs/shisoft/2026-11-28-redo-retirement.md`): the question is whether a
block may be retired while install groups elsewhere in the region are
outstanding, which the runtime refused until then (no block while any group
was outstanding), and which ran MVCC Redo out of its log at 4 workers.

What is new in the model:

- **Groups.** A deferred install is a group: its stream's chunks stay live,
  any Store's drain completes it once the pins allow (an image committed at
  commit order `k` may be installed only when every open snapshot already
  sees `k`), installing its image unless a newer installed one superseded
  it, and only its owner retires the chunks, at a later poll. The poll's
  retirement attempt still counts the group (as `poll_redo_retirements`,
  which runs `retire_redo_chunks` before it releases the group). Before,
  the model's drain retired the chunks itself.
- **Birth stamps.** Every Redo commit stamps a birth from the held-image
  clock after its image is durable and before its commit point (`stamp`),
  visible to every retirer; the birth stays with the commit until its chunks
  are held or retired, or moves to its deferred group, which also takes over
  the held stream's (older) birth with its chunks.
- **The guard.** A block that closed at `c` is held back while any birth
  older than `c` (a commit's or a group's) is outstanding. The old guard is
  the policy `region-groups`.
- **MVCC mode** (`--mvcc`). A snapshot opens at begin and closes after the
  commit sequence; the granule is released at the publication, right after
  the commit point, so a later writer may commit a newer image before this
  commit registers anything after its commit point; and the commit's own
  snapshot keeps its images out of their homes, so every commit defers. Lock
  mode is the single-version order: granules stay locked to the end, and a
  deferral (a GC pin) is a free choice.

Controls: `groups-unstamped` (groups hold nothing back), `groups-ignore-drained`
(a group stops counting once its images are installed, before its owner
retired its chunks), `groups-own-only` (a retirer looks only at its own
Store's groups), `stamp-after-lp` (the birth is stamped when the install is
deferred, after the commit point), `no-inherit` (a deferred group does not
take the held stream's birth). Positive variants: `region-groups` (the old
guard), `stamp-at-begin`.

Results (2 Stores, 2 granules, 2 transactions per Store, one crash at any
state, aborts, chunk failures; `results-groups-lock-g2t2.txt`,
`results-groups-mvcc-g2t2.txt`, one process per policy, TLC-style 64-bit
fingerprints, Python 3.14 on the laptop, 6-40 min per positive case):

| policy | lock mode, Undo | lock mode, Redo | MVCC mode, Redo |
|---|---|---|---|
| held (the design: birth-stamped groups) | ok 877,447 | ok 32,949,355 | ok 13,039,629 |
| per-commit / no-take | ok 280,937 / 873,263 | ok 21,840,021 / 32,788,681 | |
| region-groups (the old guard) | | ok 16,749,069 | ok 5,319,649 |
| stamp-at-begin | | ok 21,148,637 | ok 8,572,241 |
| stamp-after-lp | | ok 18,537,513 (granule still locked) | **DURABLE** 1,232,873 |
| groups-unstamped | | **DURABLE** 1,564,503 | **DURABLE** 660,178 |
| groups-ignore-drained | | **DURABLE** 2,487,332 | **DURABLE** 922,519 |
| groups-own-only | | **DURABLE** 2,427,046 | **DURABLE** 2,287,918 |
| no-inherit | | **DURABLE** 26,051,108 | (no held streams under MVCC) |
| no-birth (held streams) | ok 876,687 | **DURABLE** 3,637,091 | |
| no-keep-newest | **NAMES** 231 | **NAMES** 465 | (see below) |
| no-block | **DURABLE** 46,144 | | |
| retire-on-defer | | **DURABLE** 108 | **DURABLE** 211 |
| take-busy | **MISSING** 356,144 | **DURABLE** 3,045,885 | |

Every case as expected (0 unexpected). The design passes in both modes and
every control fails. State counts of the cases that existed before differ
from the held-streams table above: the state now also carries the commit
order, the snapshots and the stamps, and groups are completed by drains and
retired by polls in separate steps; the earlier results stand for the
earlier revision of the script (`f3f595d13d`).

- **The design and the old guard both pass**, so the narrower guard loses
  nothing the old one protected within the bound.
- **`stamp-after-lp` under MVCC** is the reason the birth is stamped before
  the commit point: store A commits and publishes granule 0; store B
  commits a newer image of granule 0 and its stream closes; only then does
  A register its group, with a later stamp; a drain installs B's image
  (superseding A's), B polls, B's later commit retires its block while A's
  chunk is live, and the crash replays A's value. In lock mode the granule
  is still locked when the group registers, so the same rule passes there.
- **`no-inherit`**: A's held stream keeps an installed image of granule 0;
  B commits granule 0 again and ends its stream; A's next commit defers and
  its group takes over the held chunk with its own, later birth; B's next
  commit retires the block and the crash replays A's older image.
- MVCC `no-keep-newest` was not run to the end and is not listed: under
  MVCC a stream's block is still held by its own group at the owner's last
  retirement attempt within the bound, so the control has no reachable
  violation there (it fails in lock mode).

```
python3 -I held_streams.py                  # lock mode, every policy, both schemes
python3 -I held_streams.py --mvcc           # MVCC mode (Redo)
python3 -I held_streams.py --policies held  # one policy (the runs above were one process per policy)
```
