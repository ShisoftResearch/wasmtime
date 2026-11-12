# Opportunistic direct offset shortening

## Objective and sequence

Shorten the physical forward path during normal transactions and suitable GC
work, preserving old snapshots, retained E, abort routing, and recovery. After
model validation and native qualification, compare three configurations using
the same workload: unshortened offset chains, shortened offset chains, and
object-table addressing. The earlier cascading-copy comparison is a separate
experiment and is not the object-table baseline.

Worktree: `.worktrees/offset-shortening-2026-11-12`.
Branch: `research/offset-shortening-2026-11-12`.
Starting commit: `c0fc3415eb`; its runtime code is the qualified `75394fa3c1`.
The scoped model gate passed before runtime changes began (details below).

## Selected candidate

Keep immutable predecessor history. Treat the mutable eight-byte forward cell
as a rebuildable route to a later member of the same current chain. After a
verified forward walk reaches a tail, conditionally replace the starting cell's
observed nonzero successor with that tail. Never shorten a null cell: writers
use that cell to attach a new version. Retain the anchor and target leases
through the conditional update.

Use the existing physical publication-membership registry for route proofs.
The proposed proof is a current topology epoch and a strictly increasing ordinal
within one object's canonical chain. Detached historical E members have no
current-chain ordinal. The per-object certification state needs only a scalar
tail ordinal; it supplies no address. Actual addresses still come from the
physical reference in the cell. No ObjectId-to-address fallback is introduced.

Ranks must come from checked serialized append admission or complete validated
topology reconstruction. Object version numbers and commit timestamps are not
sufficient: aborted retries can reuse both. A copied E record can also share an
identity with a current record without belonging to its current chain.

The conditional mapped write must follow existing mutation admission and the
backing-wide byte-write/local mapping lock order. Cells can be four-byte aligned,
so replacing byte copying with an unaligned AtomicU64 is not valid. Shortening
requires no flush or new durable log record. Recovery ignores saved cells and
derives routes from authenticated immutable topology; copied allocations retain
fresh cells. Shortening does not itself authorize reclaiming skipped records.

## Model gate

The initial routing model checks descendant shortcuts, forward-to-tail and
backward snapshot selection, detached E rejection, repeated compression,
concurrent append, and reconstruction without trusting saved cells. Its initial
safe cases passed, and deliberately broken variants produced counterexamples.

Review identified additional obligations before runtime implementation:

1. Separate provisional rank registration, mapped edge installation, outcome
   resolution, and failures. A partial failure must not release append admission
   with an unusable tail scalar or a forkable uninstalled member.
2. Check the writer's observed predecessor against an independent scalar tail
   ordinal. Two writers observing the same predecessor must not both gain the
   next position merely because a model supplies the true tail as an oracle.
3. Validate that topology reconstruction covers the entire independently
   authoritative current-member set. One valid path does not discharge a
   disconnected or sibling current member.
4. Preserve or translate proofs only when the physical topology permits it.
   Epoch replacement and uncovered pending/aborted suffixes need explicit checks.
5. Authenticate the first compression hop and every backward hop. Hold source
   protection through target acquisition and the anchor/target through CAS;
   lifetime pins alone do not grant mutation permission or freeze topology.

Use separate small refinements where necessary rather than a large combined
state space. Record exact source/configuration hashes, complete positive searches,
named negative controls, and reachable witnesses. A fixed visibility-set model
does not replace the existing pending-publication/snapshot protocol proof.

## Native qualification and measurement checklist

- [x] Complete and review the model gate before editing runtime behavior.
- [x] Add physical member/ordinal proof issuance and reconstruction.
- [x] Add owner-checked conditional cell updates and pin-safe shortening.
- [x] Apply shortcut reconstruction during the approved GC/recovery boundaries.
- [x] Verify actual mapped-cell shortening and reduced repeated-read hops.
- [x] Verify old/current snapshots, pending/aborted versions, aliases and cycles.
- [x] Reject foreign same-identity E targets, stale epochs and backward shortcuts.
- [x] Exercise competing compression/append, mutation admission and source reuse.
- [x] Verify recovery from stale saved cells and failure during repair.
- [x] Regress object-table mode and preserve its independent MVCC implementation.
- [x] Freeze identical release benchmark inputs and verify both addressing modes.
- [x] Compare shortened offsets, unshortened offsets and object tables with both
      visibility profiles, including read-induced cache writes and memory context.
- [x] Commit code, model/native evidence, measurements and the remaining limits.

The original Wasmtime collectors and the frozen Optane component campaign remain
outside this change. No old durable-format fallback is planned.

## Gate decision and implementation binding

Model commit `4997b00b99` records 64 checks: 15 exhaustive safe cases,
21 expected mutant failures, and 28 reachable witnesses. Every safe case
exhausted its queue. Parent independently reran 19 critical positive/negative
cases from copied, hash-frozen inputs; results and state counts matched.
Astra reviewed the actual model sources and recorded hashes and approved the
scoped implementation gate before any runtime edits. The models are separate
finite checks, not a composition theorem or proof of the Rust implementation.
They preserve the existing snapshot protocol and certified exclusive moving
normalization; neither is replaced by these new abstractions.

The implementation uses two explicit checkpoint paths. An unchanged physical
topology preserves exact member certificates and epoch, retaining all uncovered
members regardless of pending/aborted outcomes, and validates complete rank
coverage. Copies or role/topology changes require a fresh epoch and complete
reconstruction from authenticated predecessor metadata under existing exclusive
normalization/recovery admission. Predecessors remain in storage and temporary
reconstruction buffers, rather than being duplicated in the permanent registry.

Lease ownership and native mutation permission are distinct. User admission
prevents topology replacement during the walk and conditional install. Native
capture can decline an optional hint update. Real ownership, poison, or I/O
errors remain errors. Recovery ignores all saved hint words and rebuilds
current members directly to their validated tail; detached E is not promoted
into the current chain.

## Integration observations before frozen qualification

Production `cargo check` passed with offset addressing, MVCC and moving GC.
The focused native direct-address suite passed 21 tests. The first broad
exploratory run passed 2,678 tests and exposed nine control-capture fixtures
that had hydrated object winners without registering the physical chains.
Production Store GC/recovery paths passed that run. The fixtures now derive
complete member proofs and rebuild mapped cells from the real native recovery
plan under exclusive admission. Raw publication updates refresh that fixture
state before capture. Certificate checks were not relaxed.

The affected transaction rerun passed 1,623 tests, including all 28 new registry
tests. Its remaining cold-reopen fixture lacked a Store attachment required
by real recovery admission; that fixture now attaches one. Full frozen matrix
qualification follows this implementation commit; exploratory failures remain
in the local evidence cache for the final ledger.

Source review found that live version selection must reject a detached E
anchor even when its predecessor and successor are zero. Exact retained-view
reads remain separate; a new same-ID current/E native regression checks this.
The old outcome-only registration helper was removed; typed physical authority
is now the only registration path.

## Final native qualification

Frozen source `462f8af2e9` passed all eight profiles: 10,112 tests, zero failures,
98 existing ignores. Exact commands, source hashes, logs and the development
failure ledger are in [the qualification bundle](offset-shortening-native-2026-11-12/README.md).
Release comparison artifacts are built from that same source; measurements follow
only after building and verification finish.

## Completed three-way comparison

All 216 measured processes and six smoke processes passed. The
[results and tradeoffs](offset-shortening-performance-2026-11-12/SUMMARY.md)
include the object-table comparison. Shortening lowers repeated-read duration
79–82% after 64 updates, but adds 8–17% after one update and leaves a substantial
gap against table addressing. Mapped-page write accounting also increases.
The report keeps first-read regressions, update/GC/reopening results and write
footprint visible rather than treating shortening as a universal performance win.
