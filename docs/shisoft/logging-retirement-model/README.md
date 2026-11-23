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
