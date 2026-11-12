# Reconstructing the recovery clock from retained object stamps

**Conditional GO, with bounded TLC evidence.** At cold/quiescent recovery, the
coordinator may use `F = max(0, all selected valid physical object-node stamps)`
and reconstruct current nonobject values as a baseline at F. A forgotten
nonobject-only commit need not leave a separate durable timestamp-floor record
under the conditions below. Its actual durable value and normal LP authority
must still be recovered correctly.

This is a deliberately weaker clock contract than the initial design and
`NATIVE_ADMISSION_REVIEW.md`: numeric watermark monotonicity across restart is
not required. It is not valid to claim both that monotonicity property and this
optimization. Physical object history retains its original stamps; new commits
are above every retained object stamp. Timestamp values are ordering metadata,
not durable transaction identity or recoverable snapshot handles.

## Required recovery contract

1. Close all admission. Every old application transaction, suspended workspace,
   snapshot registration, reservation and certification token is dead. This is
   initialization/recovery of the entire shared runtime, not rebasing one Store
   while another Store has a registered snapshot.
2. Recover the correct current state of each nonobject domain from its existing
   validated publication/undo/root authority. The model assumes this succeeds;
   it does not replace native recovery selection or atomic multi-domain LPs.
3. Preserve all selected physical object versions/outcomes and ancestry, including
   those required by retained E. Compute F from **all retained valid physical
   object-node stamps**, not just currently visible object winners. Including
   orphan reservation stamps is conservative and does not commit those nodes.
   No objects means F = 0. Reject invalid/overflowing stamps normally.
4. Reconstruct nonobject current values at one synthetic baseline F; discard
   their old MVCC histories. Restore both coordinator `visible_timestamp` and
   `baseline_timestamp` to F in the fresh runtime. Implicit no-chain nonobject
   fallback must have the same baseline. Do not retain a nonobject head stamped
   above F and then admit a snapshot at F.
5. Reconstruct object commit outcomes using original validated physical
   membership and stamps. Unproved/orphan members remain aborted even if their
   reserved stamp equals F. Never synthesize commitment from a stamp or key
   alone. New object and nonobject commits share the usual reservation,
   installation and publication protocol and obtain timestamps greater than F.
6. Retained E resolves its exact frozen physical inventory/edge authority. It
   must not interpret its old numeric cut as a snapshot of the reconstructed
   live MVCC chain. Its original cut may numerically exceed F; keep that cut as
   historical metadata rather than passing it to live timestamp filtering.
7. Keep transaction identity based on authenticated publication keys and LP/GC
   provenance, independently of timestamps. Stream/transaction namespace
   nonreuse floors, application commit counters, topology/ancestry authority,
   and generation protection still need their normal durable checkpoint state.
   This optimization removes none of those requirements.

A new timestamp may reuse a forgotten **nonobject-only** timestamp. It cannot
collide with a retained committed object stamp because new allocation is above
F. Old nonobject versions and old application snapshots no longer participate,
so the reused number cannot make a new version appear in an admissible old
application snapshot. A fresh snapshot at F sees the recovered object state and
all recovered nonobject values together. Subsequent mixed commits are visible
atomically at their new timestamp, using one shared outcome.

If any consumer requires a durable numeric high-water mark, accepts pre-crash
snapshot handles, retains nonobject history with old timestamps, or resolves E
through live timestamp queries, this variant is not approved. Preserve an
explicit durable timestamp floor/decision authority in that case.

## Model and actual results

`RecoveryFloor.tla` has one persistent object domain and one nonobject domain,
two pre-crash actions and two post-recovery actions, one crash/recovery, one
registered reader at a time (arbitrary registration/release points), and one
optional retained-E capture. Each action may be object-only, nonobject-only,
mixed, or an uncommitted physical orphan. Logical version IDs are independent
of timestamps and provide the expected-value oracle. Publication is one atomic
shared-outcome action here; the earlier ForwardChain model supplies the separate
body/cell/seal/publication ordering obligations.

The safe configuration checks current recovered/new reads, stability of every
registered snapshot, exact E membership, post-recovery stamps above the entire
retained physical object set, destruction of pre-crash readers, and strict
commit-stamp order among surviving committed object versions. No assertion of
cross-restart numeric watermark monotonicity is included in that safe contract.

All ten expected results matched:

| Case | Exit | Generated | Distinct | Queue | Expected result |
| --- | ---: | ---: | ---: | ---: | --- |
| [mutant-e-timestamp](mutant-e-timestamp.log) | 12 | 1,170 | 656 | 353 | EExact |
| [mutant-keep-nonobject-stamps](mutant-keep-nonobject-stamps.log) | 12 | 151 | 111 | 82 | CurrentAgreement |
| [mutant-keep-snapshots](mutant-keep-snapshots.log) | 12 | 538 | 344 | 215 | SnapshotAgreement |
| [mutant-zero-floor](mutant-zero-floor.log) | 12 | 85 | 65 | 50 | CurrentAgreement |
| [negative-numeric-monotonicity](negative-numeric-monotonicity.log) | 12 | 151 | 111 | 82 | DurableNumericMonotonicity |
| [safe](safe.log) | 0 | 26,013 | 9,316 | 0 | exhausted safety |
| [witness-floor-drop](witness-floor-drop.log) | 12 | 151 | 111 | 82 | WitnessAbsent |
| [witness-nonobject-only-restart](witness-nonobject-only-restart.log) | 12 | 477 | 303 | 191 | WitnessAbsent |
| [witness-orphan-floor](witness-orphan-floor.log) | 12 | 550 | 340 | 207 | WitnessAbsent |
| [witness-pulse-restart-mixed](witness-pulse-restart-mixed.log) | 12 | 3,627 | 2,131 | 1,227 | WitnessAbsent |

Negative results distinguish the necessary premises:

- `keep-snapshots`: an old registered snapshot observes a changed recovered
  nonobject baseline. Killing all old application snapshots is essential.
- `zero-floor`: a retained committed object lies above the admitted watermark,
  so the current object becomes invisible.
- `keep-nonobject-stamps`: a nonobject pulse remains above the reduced clock and
  its current value becomes invisible.
- `e-timestamp`: a new object version reuses a numeric timestamp below/equal to
  the old E cut, and a live timestamp query incorrectly changes E's result.
- `negative-numeric-monotonicity`: the safe variant itself lowers the numeric
  watermark. This intentional property failure documents the changed contract;
  it is not a defect waived from the claimed observable invariants.

The strongest witness contains object commit at 1, nonobject pulse at 2, E
capture, crash/recovery to F=1, a fresh reader at 1, then a mixed commit at 2.
That reader still sees the recovered pre-mixed values, E still names its original
physical object, and new current reads see both mixed updates. Other witnesses
cover an empty-object history after a nonobject pulse, floor reduction itself,
and a conservative floor increased by a retained orphan stamp.

## Limits and reproduction

Run `python3 run.py` from this directory. The runner records exact commands,
exit codes, state counts and input/log/jar hashes in [receipt.json](receipt.json).
Safe: exit 0 with empty queue. Mutants/property negatives/witnesses: exit 12 with
the exact named invariant. No runtime source was edited by this reviewer, and
the earlier canonical model receipts remain unchanged.

This is bounded semantic evidence, not a native implementation proof. It does
not enumerate multiple nonobject domains, collector relocation, arbitrary
surviving-object selection, binary encodings, timestamp overflow, external
snapshot APIs, or more than one crash. It assumes retention already supplies a
closed valid physical set and exact E inventory, native recovery restores the
correct current nonobject state, and publication identity never depends solely
on the timestamp. The nonobject baseline abstraction applies independently to
each domain, but that compositional extension is not mechanically proved here.
A broader persistent API contract that exposes timestamps would require a new
review before adopting the weakened cross-restart clock semantics.
