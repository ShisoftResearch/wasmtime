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

## Running

```
python3 -I model.py --granules 2 --schemes undo,redo
python3 -I model.py --granules 1 --schemes zero
python3 -I model.py --granules 2 --schemes zero --no-chunk-failures
```

Zero with two granules and chunk failures exceeds 50 million states, so Zero
is checked with failing chunk retirement on one granule, and with two
granules without it.
