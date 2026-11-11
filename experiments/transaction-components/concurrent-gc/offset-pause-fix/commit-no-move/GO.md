# Commit reference plans: model GO, implementation obligations open

2026-11-11. Real TLC ran 15 cases: four safe state-space checks, six intentional
faults, five reachability witnesses. All matched the expected outcomes. Safe
runs explored 208, 162, 208 and 64 distinct states with empty queues. Inputs,
tool hashes and compressed logs are frozen in `evidence-v1`.

## Source defects and minimal policy

`vm/libcalls.rs::transaction_commit_impl` unconditionally takes
`begin_direct_reference_relocation` for every offset commit. The guard requires
exactly one attached Store. Thus even linear-memory-only commits are rejected
when two Stores share the runtime, before the MVCC inside-install hook. This is
a real overrestriction; removing the overlapping-commit test is not a fix.

Separately, `StreamPublisher` unconditionally selects native direct graph
reservation in an offset build. The default in-memory backend explicitly reports
volatile publication and has no native regions. A pglobal commit therefore
tries to reserve a nonexistent durable offset. This is a capability routing
defect, not evidence that ordinary in-memory pglobals require file storage.

Use the existing `TxDurableLog::is_volatile()` / backend
`publication_is_volatile()` capability, never absence of regions as a fallback.
Model three immutable plans per prepared transaction:

* **Volatile:** retain resident object payloads and stable `DirectRef::Volatile`
  handles, publish the in-memory transaction/root state through its normal
  transaction protocol. No native direct reservation, physical relocation map,
  source offset installation, durable graph closure or stack-reference rewrite.
* **Native no move:** finalized object drafts and persistent root delta are both
  empty, so no direct graph can be emitted. Linear-memory and size publications
  retain their normal binding, ordering, MVCC and recovery protocol. No physical
  reference relocation guard is needed.
* **Native graph:** retain the existing exclusive sole-Store relocation guard
  before observing/preparing the physical graph and through publication and all
  root writes. Native multi-region object publication remains unsupported.

An empty final relocation map can verify a no-move plan, but cannot retroactively
justify bypassing admission after graph preparation or RAM installation.
Prepare the plan after all relevant promotion/root discovery, before graph
capture/installation, or use a conservatively sound earlier predicate. Scalar
tmemory size publications must not accidentally turn into graph work merely
because they are appended to the publication vector later.

## Mandatory implementation contract

1. Bind the plan to the actual backend and transaction/prepared batch. Do not
   let backend replacement, later promotion, root staging or object allocation
   silently escalate no-move to movement. Reject/reprepare before effects.
2. In-memory persistence remains resident. Do not convert vector-index markers
   into `PersistentDirectRef`, install a fake mapped record source, or accept
   `Volatile` tokens in a durable direct record. Internal in-memory draft records
   are not a backward-compatible native disk format.
3. Preserve local object escape, promotion, root ownership, rollback and MVCC
   visibility work. Skipping relocation is not permission to skip root retention
   or ordinary transaction lifetime management.
4. Persist the prepared plan in any terminal state that survives a returned
   error. Every resume/forced-completion entry must reestablish required admission
   before continuing effects; several libcalls call the MVCC implementation
   directly. Do not rely exclusively on the ordinary commit wrapper.
5. Keep the relocation guard across the durable publication/root-fixup boundary.
   The model permits a pre-publication parked attempt only when its installation
   remains unpublished under the existing transaction protocol. It does not
   license releasing authority after an uncertain LP before fixing roots.
6. Generic GC admission, active transaction/source pins, publication binding,
   read/write conflict validation and multi-region durable refusal are unchanged.

The finite model shows two linear transactions simultaneously in installation,
the old sole-Store rejection of linear work, successful volatile-root commitment
without changing its resident reference representation, successful native movement,
and a retried native transaction. Intentional faults detect classifying before
promotion, omitting movement admission, resuming without reacquisition, dropping
the guard before fixup, inventing physical offsets for volatile roots, and backend
drift after classification.

## Limits and remaining review

This is GO for the abstract three-plan design, not blanket native implementation
GO. Two Stores/two attempts are modeled. Classifier soundness, object identity
and reachability, physical serialization, byte durability, MVCC certification,
exception cleanup and native GC algorithms are not proved by this small model.
The stable resident reference is abstract; a native lifetime/alias regression is
still required. Promotion and backend-routing source changes must be reviewed
against the contract above before qualification. No native code was changed or
native tests run by this lane.

Required regressions: default Store pglobal create/read/update/abort; escaped
volatile aliases across commits; two-Store disjoint tmemory overlap with the
existing hook; native graph guard refusal with another attached Store and no
effects; unchanged multi-region direct rejection; terminal retry on each plan;
native graph root fixup/reopen and rollback after injected failures. Test both
MVCC and single-version paths where their semantics permit the scenario.

## Ledger

Rejected: force all default Stores to files; reinterpret missing regions as
volatile; permit physical moves with multiple attached Stores; skip guards based
only on final target-map emptiness; remove overlap assertions; encode resident
slot indices as persistent offsets. The selected design reuses the existing
explicit backend capability and preserves movement's original exclusive guard.
