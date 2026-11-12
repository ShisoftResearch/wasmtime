# Cut classification and omitted-root admission review

The 15-run ChainCheckpoint model requires complete authority for every retained
alias. It does not prove that a native root-ID walk discovers all required raw
aliases, or implement numeric transaction cut classification. This separate
bounded branch/admission model checks those bindings. Earlier receipts are not
modified.

## Source conclusions

`persist/direct_chain_recovery.rs` now validates selected member bodies against
scope, generation, immutable bundle hash, identity/layout, predecessor, timestamp
and publication key. Selected entries survive ordinary winner supersession.
Detached E entries are excluded from current-chain roots, successor construction
and current-head selection. These changes address the prior review's missing
selected-member consumer and detached-root rejection.

The closed-cut boundary comparison is correct: `CapturedStreamState::Closed`
returns `final_txid + 1` from `next_txid_floor`. A body at that value is in the
uncovered suffix, so the test must use `>=`, not `>`. Actual committed membership
is joined first; only unmatched bodies use the anti-join classification. Genesis
and BornUntrimmed require complete history. Abandoned permits omission below
its endpoint floor but grants no suffix classification at or above it. Unknown
streams remain fail-closed; maintenance-prefix treatment is not generalized to
application streams.

This relies on existing validated replay boundaries, complete retained suffix
LP scanning, per-stream nonreused transaction identities, and the writer's footer
binding to its actual transaction. Checking that the footer stream equals the
physical application stream does not independently prove the transaction number
was issued correctly. Numeric keys are classification positions, not commitment
proof. These underlying byte/replay/issuance properties are premises here, not
newly proved by this small model.

Omitting an unmatched covered-prefix body is permissible only when selected
replacement authority plus retained suffix inputs preserve every required alias,
predecessor and E member. It must not mean classifying that body Aborted. Closure
of retained predecessor links and latest application payload edges is necessary.
Historical routing payload edges need not be traversed after old application
snapshots die; E uses its exact logical inventory. Those exclusions remain as
previously scoped.

**Remaining native admission gap:** `validate_current_application_edges` seeds
its DFS with `recovered.root_object_ids`. This establishes an available committed
head for each identity but does not establish that each winning recovered root
raw word belongs to the retained current chain. The earlier
`recovery.rs::validate_direct_root_addresses` checks generation, allocation,
header and cached identity, not exact selected chain membership. A physically
present but omitted old record can pass those checks while another retained
head has the same identity.

Minimal correction: decode every **winning recovered application root slot**,
including ordinary/uncovered root publications and carried/normalized roots.
For each persistent raw reference, require exact membership in the reconstructed
`versions`, `current_chain=true`, and matching cached identity before seeding
the ID/head DFS. Permit an aborted routing alias when its chain leads to a
committed head; do not require the alias node itself to be committed. Keep scalar
and null handling unchanged. Do not inspect every historical root publication or
use E roots as application roots. If another admission path supplies this exact
check, bind that explicitly rather than relying on the ID-only walk.

This is a source-binding counterexample, **not a reproduced native execution**.
It assumes a selected topology has omitted a still-used root alias. A producer
proof of complete raw-root normalization could rule that state out, but the new
DFS alone does not establish that proof. No final native GO is given here.

## Model scope

The finite branch matrix contains five stream kinds, transaction IDs immediately
below/at/above floor 4, presence/absence of exact LP evidence, root raw 1 or 2,
and no edge / raw edge 1 / raw edge 2. Retained current membership is `{2}`;
physical old address 1 still has a valid allocation and the same logical identity
as head 2. Frozen E is assumed separately certified. Classification precedes
admission. The model checks classification semantics and exact root/edge
membership, not capture construction, graph normalization, byte integrity,
replay parsing, concurrent readers, transaction atomicity or complete GC.

The `id-only-root` mutant reproduces the reviewed validation strategy. Its actual
trace uses Closed, txid 3 below floor 4, no LP, root raw 1, no application edge:
classification is `omit`, then admission succeeds despite raw 1 not being in the
current topology. Adding exact root membership rejects this state. Separate
mutants reject the strict-greater boundary and treating covered unknown bodies
as Aborted. Witnesses demonstrate a committed boundary member, an unsealed
boundary member, permitted omission with valid roots, and rejection of an
omitted root alias.

No runtime files or committed model inputs were edited. No native tests were run.

## Actual TLC results

All eight expected outcomes matched.

| Case | Exit | Generated | Distinct | Queue | Result |
| --- | ---: | ---: | ---: | ---: | --- |
| [mutant-covered-is-aborted](mutant-covered-is-aborted.log) | 12 | 181 | 181 | 179 | BoundaryCorrect |
| [mutant-id-only-root](mutant-id-only-root.log) | 12 | 361 | 361 | 179 | RootClosure |
| [mutant-strict-greater](mutant-strict-greater.log) | 12 | 193 | 193 | 179 | BoundaryCorrect |
| [safe](safe.log) | 0 | 540 | 540 | 0 | safe, exhausted |
| [witness-boundary-committed](witness-boundary-committed.log) | 12 | 382 | 382 | 179 | WitnessAbsent |
| [witness-boundary-orphan-admitted](witness-boundary-orphan-admitted.log) | 12 | 376 | 376 | 179 | WitnessAbsent |
| [witness-covered-body-omitted](witness-covered-body-omitted.log) | 12 | 364 | 364 | 179 | WitnessAbsent |
| [witness-covered-root-rejected](witness-covered-root-rejected.log) | 12 | 361 | 361 | 179 | WitnessAbsent |

Run `python3 run.py` from this directory. `receipt.json` records exact commands,
input/log/jar hashes and raw outcomes. Witness exit 12 deliberately violates
`WitnessAbsent`; it is not a safe-run pass. Generated state directories removed.
