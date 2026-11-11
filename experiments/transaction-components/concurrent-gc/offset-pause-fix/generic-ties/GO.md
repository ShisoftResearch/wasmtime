# Generic regional-winner tie correction: model GO

Status: GO for implementation of the rule below, after real TLC execution.
This is an explicitly authorized correction to an order-dependent source bug,
not an exact behavioral refactor. No native code, Cargo tests or benchmark runs
were performed by this design lane.

## Frozen implementation rule

1. Preserve each region's existing all-version generic checks and its latest
   winner per raw logical ID. Typed object and root/size canonical joins remain
   unchanged. Do not feed every raw historical version into this new global gate.
2. Among those **regional latest candidates**, group by `(raw logical ID, version)`.
   Compare checked, **rebased** physical origins `(data_block, data_offset)`.
   Exact identical origins are idempotent; any different origin is an error.
3. Finish this conflict gate before selecting the maximum version per logical ID.
   A higher version never hides a conflicting pair of regional latest candidates.
4. Stage one input/group/reduction element per charged work unit. Keep output
   private until the entire gate passes; poison on error. No whole-history sort
   or draining loop hidden in constructor, finish or one budget unit.
5. The existing SlicedCut stamp and source-pin contract still applies before
   every slice and handoff. This model adds no native publication authority.

An ordered map `(logical ID, version) -> rebased physical origin` suffices for
the gate, followed by a staged ordered reduction to latest versions. No new
persistent format, compatibility path or worker is needed.

## Source diagnosis and rejected alternatives

`recovery.rs::merge_region_set` rebases regional winners and then calls
`reduce_recovery_winners_vec` (lines 999 and 580 in the audited source).
The reducer sorts unstably by logical ID only, skips versions older than its
current candidate, and rejects equal-version differing addresses. The source
does not define stable ordering between equal logical IDs.

For one logical ID, regional latest candidates A=`v1@region0`, B=`v1@region1`,
C=`v2@region2` cause rejection in order A,B,C but acceptance in order C,A,B.
This is a counterexample to order-independent reduction, not a claim that a
particular Rust sort/build produces both orders for one identical input.

Rejected: deterministic region-order replay labeled as equivalent; checking only
the global maximum version; comparing local block numbers without rebasing;
rejecting identical repeated origins; grouping without the version component.
The accepted correction may reject ambiguous histories an old ordering accepted.
It cannot accept a history rejected by any old reduction order: an old equal-
version/address conflict is necessarily one of the pairs the new gate examines.

## Executed checks

`GenericTies.tla`, configs and the runner are copied into `evidence-v1/inputs`.
`evidence-v1/freeze.json` records SHA-256 inputs, Java, TLC jar, seed, fingerprint
index and repository HEAD. Complete logs are retained as `.tlc.log.gz` and
`report.json` records exit statuses and the exact expected invariants.

13/13 expected outcomes matched:

- Four safe checks: exhaustive bounded inputs/permutations, hidden lower-version
  tie, exact duplicate origin, and separate logical keys.
- Five intentional faults: omit rebasing, check only latest version, skip ties,
  reject identical origins, and ignore the version in grouping.
- Four reachability witnesses: old accepts/new rejects; old rejects/new rejects;
  identical origins accepted; separate keys accepted with correct maxima.

The exhaustive case covers 1,332 regional-latest input assignments, three input
slots, two keys, two versions and three regions. It nondeterministically explores
all six slot orders for each input: 29,304 distinct states, queue exhausted.
The four safe runs total 29,370 distinct states counted per run (not deduplicated
across runs). Every completed order equals the same declarative conflict/result
function. Witness cases deliberately violate `NotWitness`; that is success for
those reachability tests, not a safety failure in the design.

## Limits and native qualification

This finite model does not prove arbitrary-cardinality behavior, allocation
latency, crashes or the regional reducers. Regional validation, correct checked
rebasing and the previously checked SlicedCut protocol are prerequisites.
The bounded domain uses local block 1 and offset 0; preserving offset equality
and checked arithmetic needs native tests. The general pair argument above
explains why old rejection is not weakened beyond this finite enumeration.

Required native regressions: all permutations of the three-region hidden tie;
same-origin idempotence; equal local offsets in different regions; differing
offsets; separate keys/versions; regional old-version conflicts; checked rebase
overflow; budget-one progress and no result before successful completion.
Implementation review/test GO remains separate from this model GO.

## Research ledger

2026-11-11: source audit identified unstable logical-only sort as an order-dependent
generic global tie gate. Parent explicitly authorized the deterministic
strengthening among regional latest candidates only. Ran all 13 TLC cases before
issuing implementation GO. No runtime edits or remote activity in this lane.
