# Native classifier and commit-entry review

2026-11-11. This supplements the frozen model GO; it does not change its inputs
or evidence. Source review only, with native qualification owned by parent.

## Classifier proof from existing producers

After `promote_persistent_references_before_commit_with_adapter` and
`finalize_transaction_local_objects_after_promotion`, the latter has recorded
every retained local object in `staged_objects` and cleared `local_object_table`
and `escaped_objects`. Both object publication builders iterate staged objects.
The single-version builder invokes finalization again, but it is inert when
staged/local/escaped state is empty. Allocated/promoted sets alone do not emit
publications. Thus empty staged/local/escaped state plus an empty persistent
root delta is a sound no-graph predicate if no work can be staged before effects.

`staged_persistent_root_delta` inserts a root key even for a null persistent
global or table element. Checking the map is empty does not mistake a null-root
tombstone for no work. Tmemory size publications are appended later and do not
introduce object or root records. A no-move plan validates the actual drafts and
root delta again, but that later check supplements the initial proof.

Rejected shortcut: conditional admission only at `close_direct_publication_graph`.
The single-version path has already installed memory/global values by then.
Admission must be selected after promotion/finalization and before those effects.

## Candidate implementation checked

`PreparedDirectCommit` binds mode to active transaction and backend publication
instance. The explicit volatile capability is checked again; no region-count
heuristic provides a fallback. The no-graph classifier above selects native
no-move, otherwise native graph retains exclusive admission.

Both implementation entry functions now preserve stack/global references before
promotion, including callers that bypass the ordinary commit wrapper. MVCC
terminal retries skip restaging and use the stored prepared plan. Initial graph
admission precedes certification/predecessor/undo installation; the certified
single-version path checks pending work before effects. Terminal driving checks
backend/transaction/drafts and retains the owned relocation guard across parked
errors and uncertain LP outcomes. Native graph closure and the LP boundary also
check admission. Volatile operations retain reference/lifetime preparation even
though no physical root rewrite occurs.

The sink uses explicit volatile capability to append its internal logical drafts
without native reservation. Those in-memory markers cannot become physical
reference targets. Committed volatile objects install serialized resident
payloads, not mapped source records. Existing stable volatile handles remain
the address representation. This is an internal storage capability distinction,
not compatibility acceptance in the native durable decoder.

Single-version uncertain publication retains its relocation guard in state;
normal abort/clear-active does not discard that field. Resolution or Store
destruction must own eventual release. MVCC uncertainty retains the entire
terminal, including its guard, and blocks further effects until the existing
publication recovery requirements are satisfied. The review does not authorize
self-waiting reacquisition, releasing a guard before root fixups, or weakening
native multi-region object refusal.

## Qualification obligations

Source review found no blocker in the materialized path at this checkpoint.
A final source hash receipt and native tests remain separate evidence. Required
tests include real default-Store pglobals and escaping aliases, unchanged native
graph refusal, concurrent linear-memory installation, backend/transaction drift,
null-root escalation, MVCC parked/uncertain retries and single-version rollback.
The four added plan tests inspect classification, null-root escalation, backend
instance drift and resident handles; they do not replace public Wasm scenarios.
Ordinary Wasmtime GC algorithms are unchanged.
