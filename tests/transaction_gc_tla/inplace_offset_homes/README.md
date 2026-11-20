# In-place object homes on persistent-offset addressing

Model of `docs/shisoft/2026-11-20-inplace-offset-design.md`: Undo and Redo
logging overwrite an offset object's single record (its home) in place, the
version store is keyed by the home's reference word, GC reclaims whole-dead
homes (the location's generation is bumped, so a stale word no longer
resolves), and the optional moving epoch copies every live home to a fresh
location and rewrites the words.

The existing suites already check the version store's own rules with an
abstract object key (`../inplace_version_store`), the GC marker's E view
(`../inplace_gc_view`) and GC beside open snapshots (`../mvcc_snapshot_gc`).
This model checks what offsets add: physical words as references and store
keys, a promotion and an in-place update in one commit, location reuse at a
higher generation, the moving epoch, and crashes around each of them.

## State and actions

- Durable: `rec[l]` per location (`st`, generation `g`, object, payload
  `[ref |-> word, val]`, `dur` for a promoted record not yet durable),
  the image `log` (undo before-images / redo after-images, each naming the home
  word it was taken from, with a `live` body flag), `committed` (commit
  points), `moveFloor` (the selected moving seal's image floor).
- RAM: `homeOf` (each live object's home word; also what recovery's
  publication winners select, see non-claims), the version store `vs` keyed by
  word (entries `[lo, hi, pay, tx]`: Undo a pre-image valid on `[lo, hi)`, Redo
  an image committed at `lo`; pending = 99), the shard generation `shardGen`,
  one writer `wtx`, one pin `pin`, one cache `cache`.
- Ghost: `hist` (committed history per object, object level), `clock`.

| Action | Code |
|---|---|
| `Begin(o, t)` | the writer locks `o` (lock-based CC) and stages `o.ref := t`: null, a reachable object, or a fresh object promoted by this commit (record allocated at a reserved offset, not durable) |
| `Publish` | the promoted record's publication is durable |
| `LogImage` | register the store entry (generation bump), log the image (Undo before-image of the home, Redo after-image) |
| `WriteHome` | Undo: validated in-place write of the home before the commit point |
| `Lp` | commit point: commit bit, stamp, store entry stamped, promoted object's home published |
| `Finish` | Undo retires its image body; the lock is released |
| `Advance` | Undo: drop pre-images no pin needs |
| `Install(k)` | Redo: install the oldest committed image the pin allows; write and flip in one step under the shard lock (generation bump) |
| `RetireImage` | Redo: retire an installed image's body |
| `PinBegin` / `PinRead(o)` / `PinEnd` | an MVCC snapshot or the GC E pin at the visible stamp, holding the words of the objects reachable at it; reads go through the store, then the home |
| `PinReadAlias(o)` | a pinned reader handed the current word of `o` (an alias it did not reach at its stamp, e.g. a promoted object): the read checks the record's birth stamp `bst` (aux metadata) before it asks the store (phase 3) |
| `CacheRead(o)` / `UseCache` | a current read cached with the shard generation as validation token, reused only while valid |
| `Reclaim` | whole-dead reclamation at E = now: needs no commit in flight, every pin at or after E (step 7), Redo installs the pins allow done (step 7 rule 7); frees dead homes at generation + 1 and forgets their store chains |
| `Move` | the moving epoch, one step: needs no commit in flight, no pin, an empty store, no live redo image body; copies live homes to free locations, rewrites words, retires the old locations, records `moveFloor` |
| `Crash` | RAM lost; recovery abandons non-durable or uncommitted promoted records, rolls back uncommitted undo images over the home they name (identity checked), replays per object the newest committed redo image above the floor into its recovered home if its body is live |

## Invariants

`CurrentReadCorrect` (with no commit in flight every live home resolves to its
own record, the current read, Redo store first, is the newest committed value,
and its reference word names the target's current home), `PinnedReadCorrect`,
`CachedReadFresh`, `StoreKeysAreHomes`, `TypeOK`.

## Cases (`./check.py`, results in `evidence/checks.json`)

Constants: objects `a` (root), `b`, `c`; locations 1–4; allocatable generations
0–1; `MaxCommits = 3`, `MaxCrashes = 1`, `MaxMoves = 1`, `MaxGcs = 1`,
`MaxPins = 1`. Exhaustive, no symmetry, no depth bound.

| Case | Bug flags | Expected |
|---|---|---|
| `safe_undo`, `safe_redo` | none | every invariant holds |
| `redundant_move_floor_only_redo` | `BugMoveKeepsImages` | holds: the image floor alone protects recovery |
| `redundant_move_retire_only_redo` | `BugNoImageFloor` | holds: retiring image bodies before the move alone protects recovery |
| `bad_lp_before_publish_{undo,redo}` | commit point before the promoted record is durable | `CurrentReadCorrect` (dangling word after a crash) |
| `bad_cache_validates_by_cell_{undo,redo}` | a cached home read is validated by "forward cell is null" | `CachedReadFresh` |
| `bad_move_replays_old_image_redo` | move with live image bodies and no floor | `CurrentReadCorrect` (pre-move image with old words replayed into the moved home) |
| `bad_move_undrained_redo` | move with uninstalled images (and their live bodies) | `CurrentReadCorrect` (the image is keyed by the old word) |
| `bad_move_undrained_undo` | move with pre-images in the store | `StoreKeysAreHomes` |
| `bad_move_with_pin_{undo,redo}` | move while a pin holds old words | `PinnedReadCorrect` |
| `bad_reclaim_ignores_pins_{undo,redo}` | reclaim with a pin older than E | `PinnedReadCorrect` |
| `witness_reclaim_with_pin_*` | none | `NoReclaimWithPin` violated: reclamation runs beside a pin at E |
| `witness_promote_in_place_*` | none | `NoPromoteInPlace` violated: a commit promotes an object and updates a home in place |
| `witness_location_reuse_*` | none | `NoLocationReuse` violated: a location is reused at a higher generation |
| `witness_store_read_*` | none | `NoStoreRead` violated: a pinned read is served from the store |
| `witness_crash_after_move_*` | none | `NoCrashAfterMove` violated: recovery after a moving epoch |
| `bad_no_birth_check_{undo,redo}` | a snapshot read never checks the birth stamp | `PinnedReadCorrect` (a reader older than the object sees a version) |
| `witness_invisible_read_*` | none | `NoInvisibleRead` violated: a pinned reader reads a word born after its stamp |
| `safe_low_predecessor_undo` | `BugLowPredecessor` (a fresh chain's first pre-image is stamped below the home's birth, as the implementation does: the RAM domains hold no stamp) | holds: the birth is checked first |
| `redundant_store_first_undo` | `BugStoreFirst` (the store is asked before the birth) | holds: with an exact lower stamp the order does not matter |
| `bad_store_first_low_predecessor_undo` | `BugStoreFirst` and `BugLowPredecessor` | `PinnedReadCorrect`: the implementation's low stamp needs the birth check first |

Counts and counterexample lengths: `evidence/checks.json`; full TLC output:
`evidence/<case>.log`.

`bad_move_undrained_redo` also sets `BugMoveKeepsImages`: an uninstalled image
has a live body, so the retired-bodies admission guard alone already implies a
drained Redo store.

## Abstractions and non-claims

- One writer at a time (the lock-based policies of rule 3); readers and the
  cache act only with no commit in flight. Torn reads and the seqlock retry
  are checked in `../inplace_version_store`.
- One pin stands for an MVCC snapshot or the GC E pin; the marker itself,
  PostE and closing are `../inplace_gc_view`'s.
- `Reclaim` stands for the offset control path (frame-witness control seal,
  then `ControlRetire` of the dead homes) as one step; recovery's selection of
  each object's home (the selected seal and the publication winners, singleton
  chains) is the ghost `homeOf`. Witness coverage (design risk R2) is not
  modelled.
- The moving epoch is one atomic step; its internal crash points (before and
  after the seal) are the existing moving-epoch model's. The image floor
  stands for either implementation of design §2.8 (record-version bump or a
  recorded floor).
- One store shard; payloads are one reference and one value.
- Finite bounds as above. This is model evidence, not a proof of the Rust
  implementation.

## Reproduce

```sh
./check.py              # every case, writes evidence/
./check.py safe_undo    # selected cases, evidence logs only
```

`TLA_JAR` (default `~/.local/lib/tla2tools.jar`), `TLC_WORKERS` (default
`auto`), `TLC_HEAP` (default `12g`).
