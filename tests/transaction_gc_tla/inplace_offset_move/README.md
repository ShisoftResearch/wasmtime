# The offset moving epoch over in-place homes

Sibling of [`../inplace_offset_homes`](../inplace_offset_homes), for phase 4 of
`docs/shisoft/2026-11-20-inplace-offset-design.md` (§2.8): the moving epoch as
implemented. The main model's `Move` is one atomic step that records an image
floor, its recovery repairs an Undo image only into the location the image
names, and a crash leaves no Redo body that a later retirement cannot retire.
The implementation differs in three ways this spec checks:

- the epoch has three durable steps (copies written, the moving seal selects
  them, the old homes retired), with a crash possible between any two;
- recovery repairs a home by object identity into the object's *selected*
  home, wherever it lies (`RecoveredObjectHomeRepair`; copies keep their
  record version, so the version check cannot tell a pre-move image from a
  post-move one);
- an image body that a crash left live (a leftover) is never retired, and the
  epoch's admission does not wait for it: it waits for an empty home version
  store (no uninstalled Redo image) and for the bodies of *this process's*
  commits. Leftovers are protected by rule (b) alone: the moving seal is a
  control seal, and recovery under it replays no entry logged before its cut.

Pins and snapshots (`bad_move_with_pin_*`), promotions, the read cache and
reclamation stay with the main model.

## State and actions

- Durable: `rec[l]` (`st` free / live / copy, generation, object, payload
  `[ref |-> word, val]`), the image `log` (`[tx, o, pay, kind, live, boot]`),
  `committed`, `floor` (the selected seal's cut), `dhome` (the home recovery
  selects per object).
- RAM: `homeOf`, `copyOf`, the moving phase `mv`, the Redo store's
  uninstalled images `uninst`, the writer `wtx`, `boot` (the transaction count
  when this process started).
- Ghost: `want` (each object's newest committed value).

| Action | Code |
|---|---|
| `Begin(o, t)` / `LogImage` / `WriteHome` / `Lp` / `Finish` | one in-place commit `o.ref := t, o.val := tx` (Undo before-image, home write, commit point, body retired; Redo after-image, commit point) |
| `Install` | Redo: install the oldest uninstalled image into its object's current home |
| `RetireImage` | Redo: retire an installed body of this process (`DeferredRedoRetirement` is RAM: a leftover is never retired) |
| `MoveCopy` | admission (`DirectMoveDeferral`): no writer, `uninst = {}`, no live body of this process; copies every home with rewritten words, not selected |
| `MoveSeal` | the moving seal: `dhome` := the copies, `floor` := every transaction so far |
| `MoveRetire` | the old homes are retired (generation bump) |
| `Crash` | RAM lost; unsealed copies abandoned, a sealed move's old homes retired; home repair per object into `dhome[o]` for entries after `floor`: Undo the oldest live uncommitted image not superseded by a later committed one, Redo the newest committed image if its body is live |

## Invariants

`CurrentReadCorrect`: with no writer and no epoch running, every object's home
resolves to its own record, the current read (Redo: uninstalled image first)
is its newest committed value, and its reference word names the target's
current home. `TypeOK`.

## Cases (`./check.py`, results in `evidence/checks.json`)

Constants: objects `a`, `b`; locations 1–5; allocatable generations 0–1;
`MaxCommits = 3`, `MaxCrashes = 2`, `MaxMoves = 1`. Exhaustive, no symmetry,
no depth bound.

| Case | Flags | Expected |
|---|---|---|
| `safe_{undo,redo}` | none (the implementation) | every invariant holds |
| `redundant_keep_bodies_{undo,redo}` | `BugKeepBodies` | holds: the cut alone protects recovery (Undo: the same states as `safe_undo`, see `witness_deferred_move_redo`) |
| `redundant_strict_bodies_no_cut_{undo,redo}` | `BugNoCut`, `StrictBodies` | holds: the design's literal rule (a) (every body retired, leftovers included) alone protects recovery, but no move is admitted after a crash that left a body |
| `bad_no_cut_{undo,redo}` | `BugNoCut` | `CurrentReadCorrect`: a leftover pre-move image is replayed into the moved home after a second crash; the implementation's rule (a) does not cover leftovers |
| `bad_keep_bodies_no_cut_{undo,redo}` | `BugKeepBodies`, `BugNoCut` | `CurrentReadCorrect` (neither guard) |
| `bad_move_undrained_redo` | `BugUndrained`, `BugKeepBodies` | `CurrentReadCorrect`: an uninstalled image with pre-move words is installed into the moved home (an uninstalled image keeps its body live, so the body guard alone already implies a drained store; both are dropped) |
| `witness_leftover_at_move_*` | none | `NoLeftoverAtMove` violated: a move is sealed while a leftover body is live |
| `witness_crash_copied_*` | none | `NoCrashCopied` violated: a crash between the copies and the seal |
| `witness_crash_sealed_*` | none | `NoCrashSealed` violated: a crash between the seal and the retirement |
| `witness_replay_after_move_*` | none | `NoReplayAfterMove` violated: recovery under the moving seal repairs a home from a post-move image |
| `witness_deferred_move_redo` | none | `NoDeferredMove` violated: the epoch waits for a live body of this process (Undo retires its body before the commit ends, so at a commit boundary only Redo has one) |

Counts and counterexample lengths: `evidence/checks.json`; full TLC output:
`evidence/<case>.log`.

## Abstractions and non-claims

- One writer (lock-based policies); two objects whose payload is one
  reference and one value; no promotion.
- The store's own rules and pins are the main model's and
  `../inplace_version_store`'s; `uninst` stands for the Redo store's
  uninstalled images (an Undo store holds nothing without a pin).
- A sealed move's interrupted retirement completes at recovery (the
  implementation resumes it in the next GC call; no word names the old homes
  in between).
- Finite bounds as above. This is model evidence, not a proof of the Rust
  implementation.

## Reproduce

```sh
./check.py              # every case, writes evidence/
./check.py safe_undo    # selected cases, evidence logs only
```

`TLA_JAR` (default `~/.local/lib/tla2tools.jar`), `TLC_WORKERS` (default
`auto`), `TLC_HEAP` (default `12g`).
