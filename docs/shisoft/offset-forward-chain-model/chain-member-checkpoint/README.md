# Selected ChainMember checkpoints

The original `Retention.tla` does **not** establish this refinement: its atomic
replacement-topology premise has no per-physical-member outcome certificate or
detached E role. This separate executable model checks replacement of old
recovery authority by an exact selected member inventory. It does not certify
that the evolving native implementation meets that contract.

## Contract

A selected ChainMember certifies **this exact physical version**, its immutable
bundle, predecessor, original publication key/stamp, terminal outcome, and role.
The outcome can be Aborted: this authorizes routing through retained bytes, never
payload visibility or an ordinary copy origin. Equal publication keys alone do
not authorize additional physical members. Members of the same transaction must
agree on timestamp and outcome; admission uses their common CommitRecord.

At a completed capture boundary, include every physical node required by live
application aliases/ancestry and every frozen E source. For nonmoving retention,
this conservatively includes all physical versions of retained identities,
including aborted intermediates and tails. The live-ID inventory must cover
current application/host survivors **and** E-only identities, not merely current
durable root winners. This model treats that identity inventory as an input.

Persist and select the complete checkpoint before retiring the corresponding
old LP/control authority. Retain recovery evidence for every later publication
outside the checkpoint cut. A subsequent checkpoint must carry exact prior
members forward even after their ordinary LPs disappeared. Protect all member
source extents and generations until a replacement checkpoint establishes safe
removal. Aborted means invisible, not dead storage.

Cold recovery must join the selected inventory with uncovered suffix evidence:

1. Authenticate each member's backing/incarnation, extent, generation, immutable
   bundle checksum, shape, original key/stamp and predecessor against its body.
   Reject duplicate/conflicting exact memberships and inconsistent shared outcomes.
2. Preserve both committed and aborted nodes. A selected Aborted member supplies
   the otherwise missing authority to classify an old body after log trimming.
   Unknown bodies in a trimmed prefix cannot simply be guessed Aborted. Complete
   uncovered suffix history can classify unsealed application bodies as Aborted.
3. Rebuild live successors only among `current_chain=true` members with matching
   physical predecessors. Require identity/shape consistency, closure, no forks,
   no cycles and one live root per identity. Never join by ObjectId alone.
4. Keep detached `current_chain=false` E members separately, with predecessor
   zero. They remain authenticated physical history and contribute to the floor;
   they are not extra live roots. E resolves its frozen inventory, not live next.
5. Install exact shared outcomes and rebuilt cells before admitting readers.
   Retained cells are ignored on recovery. The earlier publication, mapping-lock
   and recovery-floor models supply these separate premises.

No whole-cycle GC exclusion is introduced. Tracing can interleave application
commits while E remains frozen. Native final capture/selection and physical
retirement continue using their existing exclusion. The model even permits a
commit between capture and seal: its evidence must remain an uncovered suffix.
This is an over-approximation if native capture holds exclusion through the seal.

This inventory is not a reason to retain all history forever. Dead identities
remain reclaimable after their actual roots/E registrations drain. Quiescent
moving normalization can replace an entire live ancestry after the separately
checked complete alias/edge rewrite and E rebind. This model covers nonmoving
certificate carry-forward **after** a normalization has already left detached E
storage; it does not re-prove normalization or dead-object discovery.

## Model and limits

One identity has committed nodes 1 and 3, aborted routing node 2, optional later
committed node 5, detached committed E node 4 (stamp 1), and an unselected GC copy
6 sharing node 3's key. Application aliases stay at nodes 1 and 2. Node 4 is read
through exact E inventory. Up to two captures/seals/retirements and two crashes
are explored. A nonselected slot can be reused; selected nodes cannot.

`native` abstracts complete pre-cut recovery evidence (ordinary decisions,
full untrimmed orphan classification, and existing E provenance), not a claim
that every such fact is an ordinary LP. `selected` carries the replacement typed
certificates. `installed` represents the recovered runtime inventory. `Read`
marks observation after recovery; the read invariant is a whole-state graph
query, **not** a stepwise reader/GC race proof. The earlier Retention hop model
and native quiescent physical-retirement admission remain separate obligations.

Body append plus successful LP is atomic here, supplied by the original core
publication model. A valid selected seal is atomic, supplied by native control
selection/framing. Checksums, torn writes, malicious certificate producers,
publication-key allocation, arbitrary object graphs, multiobject atomicity,
physical root discovery and GC timing are not proved here. Source binding is an
abstract generation/immutable-metadata check. Multiobject shared outcomes remain
an obligation from the original core model. No unbounded liveness claim is made.

## Source review at this checkpoint

These are observations of concurrent WIP, not permanent claims about later edits.
The reviewed source hashes are in `source-review.json`.

- `persist/gc_control/direct_chain_members.rs` has the needed explicit outcome,
  predecessor and `current_chain` fields. `capture` derives outcomes from a
  recovery plan and carries previous roles. Its safety depends on that plan
  consuming prior ChainMember authority, including aborted and detached members.
  `normalized`'s unconditional committed outcome is valid only for already
  authenticated committed current/E copy sources, never arbitrary routing aliases.
- `recovery/control/semantic.rs::validate_chain_members` currently checks local
  framing, scope/frontier and duplicate physical entries. It does not itself
  validate complete graph closure, outcome provenance, or body checksums. The
  selected producer/consumer pipeline must supply those checks before retirement
  or admission; a boolean plus a seal is not independently derived LP evidence.
- In the reviewed `persist/direct_chain_recovery.rs::finish`, selected members
  and their `current_chain` flags are **not yet consumed**. Trimmed aborted bodies
  hit the unmatched-body rejection; detached E roots enter the single-root live
  topology test. Wire exact selected evidence into the plan before either test.
  Do not filter retained routing members merely because ordinary object/version
  winner selection marked another physical copy as preferred/superseding.
- `region_runtime/direct_chain_install.rs::prepare_checkpoint_direct_chain`
  checks shared outcome agreement and creates exact physical registrations. It
  does not authenticate storage or rebuild links; those cannot be inferred from
  successful registry preparation. Detached E registration is allowed for exact
  reads but must not determine the application append tail.
- `persist/control_retirement.rs` now protects each selected member's source
  extent and has a live-ID physical-member guard. These are necessary bindings;
  they must cover every reclamation route, not just this cursor.
  `persist/control_forget.rs::carried_facts` carries member certificates, which
  supports the second-checkpoint requirement without inventing ordinary LPs.

Required native acceptance cases: checkpoint after committed/aborted/committed
ancestry, retire old LPs, reopen from an unchanged old raw alias; append and repeat;
carry detached E with the same identity as a current live root; preserve suffix
commits; reject mismatched generation/checksum/outcome and missing predecessors.
Run through all three existing GC policies. These are requirements, not reported
native test results. No runtime source or previous model receipt was changed.

## Actual final TLC results

All 15 expected outcomes matched. Safe exit 0 exhausted the queue; each mutant
failed its specified invariant with exit 12; witnesses use deliberate
`WitnessAbsent` violations (exit 12), not safety passes.

| Case | Exit | Generated | Distinct | Queue | Expected result |
| --- | ---: | ---: | ---: | ---: | --- |
| [mutant-E-is-current](mutant-E-is-current.log) | 12 | 8 | 8 | 4 | RoleSound |
| [mutant-abort-is-commit](mutant-abort-is-commit.log) | 12 | 8 | 8 | 4 | OutcomeSound |
| [mutant-early-retire](mutant-early-retire.log) | 12 | 9 | 9 | 5 | AuthorityCoverage |
| [mutant-key-is-proof](mutant-key-is-proof.log) | 12 | 8 | 8 | 4 | OutcomeSound |
| [mutant-omit-E](mutant-omit-E.log) | 12 | 17 | 17 | 8 | AuthorityCoverage |
| [mutant-omit-aborted](mutant-omit-aborted.log) | 12 | 17 | 17 | 8 | AuthorityCoverage |
| [mutant-retire-suffix](mutant-retire-suffix.log) | 12 | 30 | 29 | 14 | AuthorityCoverage |
| [mutant-reuse-selected](mutant-reuse-selected.log) | 12 | 37 | 36 | 18 | SourceBound |
| [mutant-winners-only](mutant-winners-only.log) | 12 | 17 | 17 | 8 | AuthorityCoverage |
| [safe](safe.log) | 0 | 2181 | 1200 | 0 | safe, exhausted |
| [witness-abort-route-recover](witness-abort-route-recover.log) | 12 | 182 | 148 | 70 | WitnessAbsent |
| [witness-append-after-retire](witness-append-after-retire.log) | 12 | 315 | 239 | 102 | WitnessAbsent |
| [witness-interleaved-suffix](witness-interleaved-suffix.log) | 12 | 272 | 207 | 91 | WitnessAbsent |
| [witness-reuse-unselected](witness-reuse-unselected.log) | 12 | 339 | 253 | 107 | WitnessAbsent |
| [witness-two-seals-two-recoveries](witness-two-seals-two-recoveries.log) | 12 | 1665 | 983 | 191 | WitnessAbsent |

The repeat witness records `recoveredAt = {1, 2}`: recovery follows the first
retirement and then the second. Thus its success cannot be obtained by crashing
twice before checkpointing. The other witnesses retain the aborted middle node,
observe a later commit through an old alias, preserve a capture-to-seal suffix,
and reuse only an unselected physical slot while E remains exact.

Run from this directory:

```sh
python3 run.py
```

`receipt.json` contains every exact Java command, exit, state count, expected
invariant, and SHA-256 of inputs/logs/TLC jar. Java was OpenJDK 25.0.5.0.3;
TLC reports version 2.19 (rev 5a47802). No Cargo or native suite was run here.

Iteration evidence is retained verbatim. `iterations/01-parentheses-error`
contains the initial invariant-expression error (safe/read cases exit 75),
including the original inputs and receipt with failed statuses.
`iterations/02-basic-witness` passed with 764 safe distinct states, but its repeat
witness did not require separate retire-then-recover episodes. The final model
adds that history condition and reruns every configuration. No earlier failure
was relabeled a pass. Generated TLC state directories were removed; logs remain.
