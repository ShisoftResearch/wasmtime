# Same-call F suffix observations

Bounded model GO for the F-only producer/consumer contract. No runtime edits or
commits were made by this lane. Native implementation and performance remain
separate validation obligations.

## Native mapping

In recovery/nonobject_metadata.rs, retain a private map keyed by global region
whose value is Option<Observation>. Observation contains exact regional scope
(including incarnation), optional selected (id,digest) baseline (None means
authenticated genesis), and a stream map of Option<ClosedLogPosition>.
Missing regional/stream observation differs from an observed empty suffix.

The existing scan_cursor returns the LAST exact Commit position, for every
commit regardless of filtered nonobject payload or application-count changes.
Use the cursor's exclusive after position and final txid, preserving all
incarnation/region/stream/block/generation/sequence fields. AwaitingCommit keeps
the preceding commit; empty, born-empty and discharged replay produce None.
Never seed from a selected baseline endpoint. Install regional observations
only after successful regional scanning; consume only after successful complete
recovery and joining. Merge through append even when nonobject groups are empty.

Regional merge rules (within one recovered result):

| Existing map entry | Incoming entry | Result |
| --- | --- | --- |
| Absent | Any present entry | Incoming entry |
| Some(A) | Some(A) | Some(A) |
| Some(A) | Some(B), A != B | None |
| Some(A) | None | None |
| None | Any present entry | None |

An absent incoming map entry makes no assertion and does not overwrite an
existing entry. A failed/partial attempted rescan of a represented region must
not publish a new complete observation; invalidate that region when required
by the construction path. Optional invalidation adds no new recovery error.
Equality covers the complete scope, baseline and stream map. Do not rebase
endpoint-local blocks. None is absorbing for the lifetime of this result.

In recovery/retained.rs, use an F-only opt-in bool in the private scan_cut
helper. Preserve selected/control authentication, exact baseline comparison,
cohort/incarnation checks, nonpublisher seals, physical inventory and selected
inventory validation, stream-plan validation and cursor construction. Replace
only the per-stream suffix replay loop when its exact observation is available.
Missing observations replay normally. Genesis data-only normalized stream names
are a real reason for this fallback. Generic capture and saved-boundary
validation retain replay: a last endpoint cannot prove an earlier boundary.

In state/retained_closing.rs, opt in only inside the fresh recovery snapshot
callback during continuous F admission. Keep inventory/delta/mapped processing,
anonymous totals, application frontier, roots, materialization, reconciliation
and installation unchanged. Both collectors/addressing modes/MVCC are retained.
No new durable format, backend trait or RecoveredRegion field is required.

The clean representation is the target. Synthetic-origin model cases test the
authentication boundary, not a requirement to retain old internal constructors
or compatibility code. Real unavailable observations retain the replay path.

## Safety assumptions and model limits

F has exclusive state/object access, closed transaction admission, drained active
commits, completed MVCC barrier and joined workers. No native writes or recovery
transition may occur between producer and consumer. Backend operation locks are
released before the callback; callback syntax alone is not exclusion. This is
an audited call-path condition, not a generic cache API or new epoch mechanism.

SameCallSuffix models exact last endpoints, empty/discharged/born/provisional
streams, regional identity, preserved anonymous/frontier data, selected/genesis,
missing observations, generic/saved replay, and bounded freshness disturbances.
Native parser/control/physical validation is abstracted by preflight predicates;
the model does not prove those implementations. Call/frontier/nativeSuffix are
ghost facts, not prescribed native counters. Fallback replay is an oracle for
the existing validated replay behavior. Conflict invalidation in this model is
abstract; regional-merge separately checks the absorbing merge implementation
rule for two regions and up to four arrivals of None or two unequal observations.
That finite algebra does not independently model native scan errors or parsing.

## Derivation and performance boundary

The earlier worker E materialization receipt was rejected for this fixture:
F materialization is only about 9.3ms, and sealed-only receipts can have near-zero
hits when 1024 objects fit the current 512KiB writable tail. No broad worker
interface is justified by that work. Existing frontier counts and selected
plans do not supply exact last suffix positions. The already-running nonobject
cursor does, including commits without retained nonobject groups.

The parent benchmark lane's three pre-optimization cut-capture samples are 46.565323, 41.091863 and 41.309494ms.
These bound the opportunity, not a measured saving: retained preflight still
costs time. The roughly 400ms F close cannot be attributed to this replay.
Profile inputs and native source hashes are recorded separately; those are
observations of a shared, changing worktree, not a claim of a clean pinned build.

## Evidence and reproduction

Current evidence: evidence/report.json, 60/60 matched (13 safe, 30 expected
faults, 17 reachability witnesses). regional-merge/evidence/report.json adds
7/7 (1 safe, 3 expected faults, 3 witnesses). Safe cases exhaust the bounded
state space with zero queued states; faults/witnesses require the named
invariant counterexample, not merely a nonzero exit. See RESULTS.md.

Each evidence directory contains frozen inputs, full compressed TLC logs,
commands, tool versions, jar/input/log hashes and observed git HEAD. To reproduce,
run its frozen inputs/check.py with --jar /path/to/tla2tools.jar and --output-dir
pointing to a NEW directory. Use the recorded jar hash for identical tooling.
SHA256SUMS.json covers current delivered evidence and documentation.

reviewed-53 preserves the successful pre-implementation check. The current
evidence adds repeated-commit and regional-merge checks for 67 matched outcomes.
The design history, fault counterexamples, source review and measurements
record the derivation. Temporary parser and runner diagnostics were removed.

## Native implementation review

The parent has implemented the contract. See native-review/REVIEW.md for the
read-only review, frozen five-file diff/source snapshot and parent benchmark
comparison. No runtime files or Cargo commands were changed/run by this lane.
The parent final feature matrix is separate from these model results.
