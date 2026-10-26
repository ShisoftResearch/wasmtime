# Object-directory checkpoint and relocation-history retirement

Status: protocol contract implemented by the directory-checkpoint increment;
see [validation and remaining limits](2026-10-24-directory-checkpoint-validation.md).
The
finite TLA+ gate passed before runtime edits began: two positive exhaustive
checks and fourteen named negative controls, independently reproduced in
`/tmp/transaction-gc-directory-tlc-gate/report.json`. The replacement ordering
below was additionally checked before its runtime wiring: two exhaustive
positive checks and two crash counterexamples in
`/tmp/transaction-gc-replacement-parent/report.json`. These are protocol checks,
not evidence that runtime implementation or validation is finished.
The previous tested implementation is
documented in [the October 23 report](2026-10-23-paged-gc-validation.md).

## Purpose

Current recovery follows application publication records and then physical
relocation decisions. Keeping that history is necessary even for a now-dead
object: recovery may read its original publication before applying current
liveness. Deleting a final copy first can therefore break reopening.

A durable checkpoint of the **current live object directory** changes this
dependency. It provides a complete object-state base at exact committed
application-log positions. Recovery skips covered object publications before
dereferencing their physical sources, then applies newer publications and
relocations. A mere compressed origin-to-destination history would still grow
with dead objects and old versions; the checkpoint must cover object state.

## Publication and authority

1. Hold the existing exclusive/quiescent GC admission. Finish the durable mark
   and logical local/shared-directory cleanup. Do not reclaim physical sources
   yet: the previous authoritative checkpoint may still name now-dead objects.
2. Capture exact closed application transaction positions and the covered
   relocation position. Build immutable directory and cut pages incrementally.
3. Persist all pages and required current sources, then commit the small
   checkpoint manifest in the existing physical main log.
4. Only the committed manifest authorizes covered-history retirement. A returned
   write error is uncertain; recover the latest committed manifest before retry.
   Keep the exact previous head and attempted manifest until this is resolved.
   If the head did not change, preserve the valid in-memory directory versions
   and restart capture; replay's independently assigned versions must not replace
   newer assignments in a running process. If the attempt committed, reconcile
   its authoritative base before resuming. Corrupt or unexpected newest heads
   fail closed.
5. Reconcile the installed base, then perform whole-dead-chunk reclamation and
   eligible mixed-chunk moves. These newer moves remain in the protected replay
   tail; the next checkpoint can cover them. This avoids writing two complete
   directory snapshots in one collection.
6. Retire obsolete covered relocation logs/data, obsolete checkpoint pages, and raw copy
   chunks proven unnecessary by the checkpoint plus protected tail. Keep writable
   tails and unknown dependencies. Release mutation admission afterward.

Use a dedicated logical `GC_DIRECTORY_STREAM` inside the existing physical log,
with its own data stream. This makes checkpoint discovery possible without
reading already-retired relocation payloads and prevents PGC-history cleanup
from mistaking directory pages for abandoned root-context pages. No new Wasm
opcode or tag is involved.

The manifest binds storage incarnation, schema, checkpoint generation, directory
root/count, cut root/count, covered relocation boundary, and allocation frontier.
An empty directory still carries complete coverage and the identity high-water
mark. It does not mean that the checkpoint is missing.

## Directory and cut contents

Each directory entry names one current persistent object and its unchanged
logical record version, kind, layout, and physical source. Addresses include
storage incarnation, region, chunk/block generation, byte offset, and record
length. The directory encoding must support giant records even while this
increment's cleaner retains its existing 64 KiB copy limit.

Entries are sorted/indexed for bounded lookup, iteration, and exact metadata-page
membership. Building or reading the snapshot must not require another full
in-memory map. Source region zero remains the initial supported cleanup scope;
unsupported regions must be rejected before destructive work.

The initial directory builder rewrites the sorted directory using bounded
buffers. Its write volume is proportional to the live object count; unlike the
mark tree, this directory format does not yet share unchanged leaves between
checkpoints. Bounded construction memory does not imply minimal write volume.

Cuts are per application stream and identify the boundary after a resolved
committed transaction: incarnation, region, log block and generation, block
sequence, and entry position. Commit counts, raw append tails, and uncommitted
reservations are not substitute replay addresses. The cut's log block remains
retained; only strictly older relocation log blocks are eligible in this stage.

## Recovery order

1. Find the newest committed directory checkpoint independently of obsolete
   relocation payloads. Validate its manifest and referenced pages. Corruption
   is an error; do not silently fall back to an older checkpoint.
2. Load/index the checkpoint's object base using bounded pages. Discover and
   validate the protected relocation tail newer than its covered boundary.
3. Resolve later relocation chains for checkpoint entries **before reading their
   source bytes**. Intermediate physical copies may already have been reclaimed.
4. Replay application transactions with their existing commit semantics. For
   committed object publications covered by the exact stream cut, skip the old
   object source before dereference. Continue replaying roots, layouts, linear
   memory/undo, and other nonobject records under their existing rules.
5. Apply newer object publications and their later relocations to the base.
   Preserve conflicting equal-version publication checks, while accepting only
   explicit validated physical relocations as same-version moves.
6. Validate current required objects and roots, restore allocation high-water
   state, and finish recovery before admitting transactions.

If no directory checkpoint was ever committed, retain the existing recovery
path. Unpublished directory pages grant no authority. A subsequent incomplete
mark does not invalidate an already committed directory checkpoint; newer
application transactions remain in its replay tail.

## Retirement obligations

- Never drop a newer application or relocation tail because its origin was
  represented in an older checkpoint.
- Keep current checkpoint pages and shared unchanged dependencies. Use exact
  current-tree membership, not epoch equality alone.
- Keep old checkpoint manifest records while surviving log pointers need them;
  discover the latest checkpoint without dereferencing superseded trees.
- Before freeing a copy chunk, prove every current object source and protected
  relocation endpoint is elsewhere or dead under the committed coverage.
- Advance durable generation state before storage reuse; stale references must
  not match a new occupant at the same byte address.
- Preserve active reader/view/cache pins. The quiescent admission remains the
  supported protocol; this increment does not introduce online collection.

## Validation gate and acceptance

The new TLA+ suite checks complete-base publication, exact coverage, post-cut
updates/moves, dead-object omission, early retirement, uncertain publication,
crashes, and generation reuse. Negative controls must fail when the relevant
guard is removed. Existing protocol models remain unchanged.

Rust integration must physically remove covered relocation history and obsolete
copies, reopen successfully, preserve identity/aliases/versions, and handle
post-checkpoint updates and another GC cycle. Include crashes before/after the
new publication and during retirement, empty/sparse directories, corrupt or
missing pages, provisional transaction tails, and minimum memory budgets.

Application nonobject logs remain retained in this increment. Full application
log retirement, bounded remaining legacy recovery structures, giant-object
cleaning, and online barriers remain distinct work; a directory checkpoint alone
does not establish those properties.
