# Worker-held stream leases

Model for keeping a worker's durable stream lease across transactions. It
fixes the regression bisected to `1d04f9b5ae` (2026-10-26, "Issue fresh stream
names"). After that commit every transaction leased a never-reused stream, so
every object transaction started its own 512 KiB data chunk: the four-worker
Deuce counter test ran 512 blocks out of chunks, where it had passed in 26 s
at `48a616d8ce`.

## Design

A worker keeps its lease after a clean outcome: a commit with no cleanup left
(none needed, or Undo cleanup already completed), or an abort before any
durable effect. The next transaction passes
the held lease to the existing bind, which applies the stream-birth rules
of `scan_stream_birth`:

- **Known**: the selected seal captured `<<region, name>>`; the stream continues.
- **BornUntrimmed**: no seal, or the name is at or above the selected birth
  floor, and the lease is unbound or bound to this region; it is kept.
- Otherwise the bind replaces it with a fresh name.

An abort after durable effects, a commit whose cleanup is still pending, a
commit that logged only undo/redo images, or a crash ends the lease exactly as
before.
Names are still never reissued. The image-only case keeps image-log retirement
working: `retire_committed_image_logs` retires such a commit block once a
*later* stream of the Store commits, and only when the block holds nothing
but images, so those transactions must keep moving to newer streams. In the
model, `Commit(w, "pending")` stands for every commit that must release.

Undo commits leave cleanup: retiring their LinearUndo image chunks. It
normally runs synchronously right after the commit LP, before the lease is
released; `TransactionRegionRuntime::take_completed_cleanup` then reports it
done and the lease is kept (`Commit(w, "done")`, constant `HoldCompleted`).
The next undo image finds its cached tail chunk retired and opens a fresh one.
If cleanup was deferred (another state holds the arena, or retirement
failed), the lease is released, because the next transaction's images would
otherwise share a chunk the deferred cleanup later retires.

In the runtime (`TransactionState::held_log_segment`), this keeps one stream
per Store for object transactions under Zero, MVCC, Redo and Undo.

## Held image streams (2026-11-28, `HoldImages`)

An image-only commit no longer releases its lease. The stream continues and
its image chunk stays live, owned by the lease ("held"); the next
transaction appends to the same log block and chunk. The stream ends
(`images_end`) once its block is half full, after an abort with effects, or
when a Redo install is deferred: its chunk is retired by the owner and the
lease released. Every other release of a stream with a held chunk (a commit
whose cleanup is deferred, a rebind of the held name to a fresh one, a lease
dropped between transactions) hands the chunk to the deferred cleanup
(`pending`), which any state may retire. Block retirement and recovery with
held streams are checked by
`docs/shisoft/logging-retirement-model/held_streams.py`; this model checks
the lease side.

The first TLC run of the extension found two orphaned held chunks:
a rebind to a fresh name (another region) and a release after a commit with
deferred cleanup left the old name's chunk held by no lease. Both now hand
the chunk off (`Begin`, `Commit`), as the runtime does (the rebind leaves the
registration idle for a taker; `prepare_active_publication`).

## What the model checks

`Safe` (`safe.cfg`, and the old release-always policy in `release_always_safe.cfg`):

- `Authority`: every durable record lands on a name the selected seal captured
  in that region, or on one born at or above the floor.
- `ScopeStable`: a stream name belongs to one region.
- `NoReissue`: a fresh name never repeats a name with durable or captured
  history, a live lease, or a dirty stream.
- `NoReuseDirty`: a stream with an aborted transaction's records gets no later
  appends.
- `UniqueLease`: no two workers hold one name.
- `NoSharedUndoChunk`: no transaction writes to a stream whose undo chunk
  still awaits deferred retirement.
- `NoAppendRetired`: no transaction appends to a stream whose image chunk was
  retired.
- `HeldOwned`: every held chunk belongs to exactly one live lease of its name
  and is not also awaiting deferred cleanup.

`FreshOnlyWhenForced`: a fresh name is taken only when the held lease could
not continue (no lease after a start, crash or required release; another
region; uncaptured below the floor).

| Case | Expected |
| --- | --- |
| `safe` | `Safe` and `FreshOnlyWhenForced` hold |
| `release_always_safe` | the pre-fix policy is safe too |
| `release_always` | violates `FreshOnlyWhenForced`: the regression |
| `skip_rebind_authority` | reusing a held lease without bind violates `Authority` |
| `skip_rebind_scope` | ... and `ScopeStable` |
| `hold_dirty` | keeping a lease after an abort with effects violates `NoReuseDirty` |
| `release_after_cleanup` | releasing after a completed Undo cleanup violates `FreshOnlyWhenForced` |
| `hold_pending` | keeping a lease while cleanup is pending violates `NoSharedUndoChunk` |
| `known_continuation_witness` | a held lease continues as Known after a capture |
| `shared_stream_witness` | one stream carries two transactions |
| `hold_after_end` | keeping the lease after the stream ended violates `NoAppendRetired` |
| `hand_off_held` | handing a held chunk to deferred cleanup while keeping the lease violates `NoSharedUndoChunk` |
| `held_continuation_witness` | a held image stream carries a later transaction's images |

Bounds: two workers, two regions, names 1–8, five transactions, one GC capture
and seal, one crash. Run `./check.py`; it writes `evidence/`.

## Limits

The model abstracts the seal to "every physical stream and every assigned
lease, with the high-water as the floor", which is what capture records under
quiescent admission. It does not model log/chunk retirement inside a held
stream; the block layer revalidates a cached tail (`data_chunk_is_current_stream_tail`)
before every append and starts a new chunk if the GC retired or reused it.
