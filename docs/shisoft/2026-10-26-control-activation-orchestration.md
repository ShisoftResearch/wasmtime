# Production control capture and recovery activation: implementation proposal

Status: historical implementation proposal. Its missing-join table and proposed
APIs describe the pre-activation baseline, not current executable behavior.
The active capture/recovery/retirement implementation and remaining completion
work are recorded in [the runtime checkpoint](2026-10-27-scan-gc-runtime.md) and
[execution ledger](2026-10-26-gc-execution-ledger.md). The accepted 138-case
allocation gate remains unchanged. This proposal is retained as design history.

Path shorthand below uses `crates/wasmtime/src/runtime/` as the base:
`recovery/` and `block_region/` are under `vm/memory/tmemory/`;
`persist/`, `state/` and `region_runtime.rs` are under `transaction/`;
`tmemory/` means `vm/memory/tmemory/`. `store.rs` is directly under the base.
Proposed names are explicitly marked; they are not APIs that already exist.

## Current executable boundaries

| Existing seam | What it actually supplies | Missing production join |
| --- | --- | --- |
| `transaction/state.rs::gc_capture_slice`, `advance_paged_postmark` | Durable-root, host-handle and bridge tracing; PGC mark; copy/cleanup stages | Exhaustive replacement coverage for the proposed application cuts; not merely completion of the eligible-chunk cleaner |
| `transaction/persist/gc_copy.rs::{begin_gc_object_copy,gc_copy_object_step,finish_gc_object_copy,verify_gc_copy_step}` and `gc_copy/publisher.rs::publish_gc_copy_certificate` | Real ranged validation/copy/readback and committed GCRL2 publication | Copy preparation coordinated with all aliases; selected-control provenance after original LPs have already disappeared |
| `recovery/control/capture_nonobjects.rs::CapturedNonobjects::read` | Barrier-authenticated, strict complete-transaction scan; global canonical root/table/size reduction and selected-body validation | Join with object, layout, linear/undo, PGC and inventory obligations; this type is intentionally not global completeness |
| `persist/gc_control_writer.rs::ControlPublicationPlan::new` | Ordered encoded carrier/LP intents, seal last, framing/closure checks | Actual reserved publication, acknowledged selected closure and installation |
| `block_region/control_reservation.rs::ControlReservation::{reserve,initialize_next_extent,append_next_record}` | Exact physical claims, actual attempt/head checks, routed writes and genuine LP receipts | Backend dispatch from `TxDurableLog`, selected semantic readback, typed cohort installation/resolution |
| `block_region/append_policy/capture.rs::CaptureBarrier` | Actual backing-key/scoped/revision exclusion, borrowed real GC permit | Successful preparation resolution; after writes, Drop intentionally leaves pending quarantine |
| `recovery/control/semantic.rs::ValidatedControlBundle::read_selected` | Fresh selected closure, scope/canonical checks and replay plans | Production replay integration; `recovery.rs::recover_region_inner` still rejects control streams |
| `store.rs` recovery installation and `region_runtime.rs` installers | Individual layout/object/root/frontier installation operations | One prepared cohort, failure-atomic publication and admission for every alias |

## Required production order

1. **Resolve the prior state and hold genuine maintenance admission.** Select the
   latest committed authority, finish required undo rollback/recovery, and keep
   the old authority and its dependencies allocated. Bind all mapped backings,
   not only a region-zero view or matching incarnation UUID. Snapshot allocator
   issuance through `capture_durable_stream_allocator`, including assigned leases
   without headers. Invalid/incomplete transactions must not become closed cuts.

2. **Obtain the complete live set, then make actual replacement copies.** Reuse
   the PGC snapshot's durable roots, host handles, volatile bridges and transitive
   tracing. Preserve birth-frontier objects, required active/MVCC versions and
   source pins. Enumerate every current publication needed by that set across
   all regions. A cleaner that scanned only eligible mixed chunks is not proof
   that every live publication below a proposed cut has a certificate.

   An already validated carried copy can supply canonical provenance. Otherwise
   bind the actual ordinary final-LP/ordinal identity, validate/copy/read back,
   then publish genuine GCRL2. No same-address synthetic certificate. Extend
   `GcPageReader::capture_copy_context`/`GcCopyContext::from_scans` to consume the
   selected replay plans and carried witnesses: today's untrimmed ordinary scan
   cannot be the sole source after prior LP retirement. Recheck selected current
   source/version before installing each relocation.

3. **Choose a supported copy/barrier schedule, not an impossible combination.**
   The present `ControlReservation` explicitly requires copy/progress bodies
   already durable. Once `CaptureBarrier` is held, ordinary copy allocation and
   `publish_gc_copy_certificate` cannot bypass its native exclusion. There are
   two legitimate schedules:

   * Pre-copy before the final barrier, using the existing copier **only if** its
     admission and source-pin protections actually cover every backing alias.
     Keep originals/LPs; under the final barrier reselect all canonical metadata
     and verify exhaustive current-live coverage. If new work appears, discard
     the read-only capture and prepare again before any control preparation.
     A same-runtime GC permit alone is not cross-alias exclusion.
   * If that all-alias preparation exclusion is unavailable, extend the owned
     reservation with explicit copy/progress write intents and typed ranged
     validation/readback acknowledgments. Those operations execute through the
     capture access capability before carriers become eligible. Current
     successor-only extras cannot stand in for copy proof.

   The first schedule minimizes code only when its exclusion premise is real.
   Do not release a write-started barrier to run the old copier. Do not count a
   forever-retained uncopied LP as satisfying complete history reclamation.

4. **Build one class-complete capture under the final barrier.** Re-read selected
   authority and actual physical inventories. Use strict `boundary_after` or the
   exact selected cursor for each application stream; preserve the prior stream
   union, known genesis state and both data floors. Include every mapped scope,
   physical maintenance stream and headerless issued lease as required by the
   capture/birth contracts. Join the following obligations before producing cuts:

   | Class | Required durable evidence or action |
   | --- | --- |
   | Objects | Canonical latest live publication represented by a real acknowledged copy, or explicitly outside the proposed retired prefix; obsolete/dead publications must not resurrect through surviving older evidence |
   | Globals/tables | Typed normalized key, winning version and nullable/empty replacement from `CapturedNonobjects`; never use only the GC root iterator |
   | Sizes | Exact `(instance,memory)` key, version and pages, plus actual linear storage extent consistent with that size |
   | Layouts | Globally consistent immutable definitions for every selected/restart-needed object; validate registry identities and retain their actual fixed metadata blocks until an explicit replacement is committed |
   | Undo/linear effects | All proposed transaction boundaries complete; committed in-place effects fenced; abort/recovery rollback completed and fenced before exposure; pending undo or deferred cleanup cannot be silently discharged |
   | PGC | Exact selected manifest/context/page closure for unfinished or uncertain work, or an authenticated completed-epoch replacement described below |
   | Frontiers/counts | Cumulative application counts and checked object/name/copy/control/nonce/epoch floors; no per-ID durable floor index; maintain maintenance txid maxima through actual retained newer LPs or explicit durable evidence |

   Classify every LP in mixed transactions. A root replacement plus an object
   certificate is not permission to discard unresolved undo or layout evidence.
   Never convert a scanner error into an empty class. Global canonical conflicts
   remain errors even below newer selected versions; obsolete bodies remain
   unread, but selected body failures are fatal.

5. **Reserve and publish the complete replacement while old authority is pinned.**
   Encode the final accumulator once, fix required successor addresses before
   encoding cuts, then reserve the full cohort geometry. Derive fresh attempt
   identities from actual observed committed/provisional LPs under the barrier;
   the plan's caller-supplied arithmetic is not provenance. Initialize every
   required successor before publishing the carrier/seal records. Dispatch by
   `next_extent`/`next_record_scope`, checking exact backing membership, never TLS
   region reselection or ordinary allocator fallback. Data fence precedes LP;
   exact LP bytes fence precedes count publication; seal is last.

6. **Read back fresh authority and stage the whole installed cohort.** After the
   final seal fence, read the actual newest selected seal and complete carriers,
   match the actual final-LP receipt and complete expected envelope, then run
   `ValidatedControlBundle::read_selected`. A matching batch ID alone is weaker
   than matching the plan and receipt. Any error/lost acknowledgment keeps pending
   quarantine; rediscovery determines the outcome, not an assumed failed append.

   Construct all new region append policies/cursor states, allocator floors,
   object candidates/sources, roots, sizes, layouts and PGC state before exposing
   them. Under canonical cohort coordinator locks, revalidate captured revisions
   and install the prepared state as one admission transition. No fallible
   allocation or I/O after the first shared-state publication. A dedicated typed
   resolution path must consume the owned reservation/barrier; neither dropping
   it nor `complete(true)` can release pending preparation.

7. **Release admission only after installation, then retire from installed authority.**
   New appends must use the installed revision and valid successor floors. Source
   retirement intents and stream leases still guard each physical reclaim;
   replacement installation does not waive them. Retire only whole extents whose
   complete contents are discharged, preserving mixed extents with uncovered
   entries and required boundaries. Revalidate generation/identity at retirement.
   Physical reuse must not make a stale writer or source reader valid. Descriptor
   forgetting remains a separately accepted transition, not part of initial
   control activation by deleting names from the union.

## Minimal missing types and APIs (proposed, not implemented)

* `state/control_capture.rs::PreparedControlCapture`: private constructor driven
  by the actual live snapshot, selected metadata, complete boundaries and class
  checks above. Owns facts plus source/revision dependencies; no public constructor
  from a payload vector or `complete` boolean. This is the next useful independent
  producer lane after parent reviews ownership. `CapturedNonobjects` becomes one
  input, not a replacement for the producer.
* `TxDurableLog::publish_reserved_control(ControlReservation)`: production exact-
  backing dispatch through existing reservation operations. Its terminal result
  must remain under exclusion until selected readback and installation. Add a
  private `VerifiedControlPublication` containing real receipt, expected closure
  and freshly validated selected bundle, not an unreserved publisher.
* `PreparedRecoveredCohort`: one all-region replay/materialization/install result
  prepared behind admission. Production `recovery.rs` must use selected replay
  plans for objects, root/size groups, counts, undo and GC consumers. Global
  canonical joins precede body selection. `ObjectCandidate::from_carried` and
  `NonobjectMetadata::include_carried` already supply parts of this path.
* `ControlReservation::install_and_resolve(PreparedRecoveredCohort)` (name pending
  native owner review): authenticate actual selected publication and all backing
  revisions, atomically install then clear pending exclusion. An analogous
  recovery-owned resolution must safely settle uncertain attempts after reopening;
  it cannot be a general API to clear quarantine.
* `InstalledControlAuthority`-bound prefix retirement entrypoint: separate from
  the current PGC-only `retire_gc_history_step`. Requires exact class-complete cuts
  and real source retirement guards. An append receipt, a plan, or a selected
  scalar alone cannot construct it.

The parent can implement replay/cohort activation while a side lane implements
`PreparedControlCapture`; the native owners implement reservation dispatch and
resolution. Do not add another model merely to defer these code joins. Existing
accepted cross-stream/inventory/birth/allocation gates are obligations; extend
one only for a demonstrated missing protocol transition.

## The staged retention policy cannot be the final state

`CaptureDependencyPolicy` currently has only `RetainImmutableLayoutsAndPgc`.
That can support a restricted first batch but cannot satisfy full maintenance
history rollover. The codec and semantic reader need explicit replacement facts:

* Layout authority identifies the actual immutable registry and its definitions
  across mapped scopes. The present registry lives in reserved metadata blocks
  (`tmemory/metadata.rs::{load_type_layout_registry_from_block,append_type_layout_to_block}`),
  not an application LP history. Preserving the live registry itself is necessary;
  retaining unrelated historical publication dependencies forever is not. Any
  move/replacement needs a committed identity/closure before old bytes retire.
* PGC replacement must distinguish `Resume` with a real manifest and complete
  context/page closure from `Completed` with an exact completed epoch/cut binding,
  next-epoch floor and no remaining restart dependency. Uncertain relocation
  reconciliation still needs captured host/bridge roots even after mark completion
  (`state.rs::durable_gc_recovery_required_roots`). A bare completed boolean or
  simply omitting old PGC streams loses that distinction.

These facts are absent from the current dependency-policy variant. Define their
concrete codec/reader contract before claiming unrestricted capture completion.
Do not mark the whole objective done while the only executable mode pins every
old PGC authority. Completed-epoch replacement and eventual old-control/carrier
rollover need actual physical-retirement tests.

## Admission bootstrap: implemented; full recovery join remains

Commit `c42d8d9912` implemented the fresh-stream allocator bootstrap. Do not
reimplement it as a missing activation dependency:

* `persist/publication_binding.rs::TxDurableLog::bootstrap_publication_allocator`
  reconciles all observed ordinary stream names, selected global birth floor and
  process-local issuance against the exact mapped cohort and current revision,
  including the unsealed/no-selected-authority case.
* `TxDurableLog::prepare_publication_target` calls bootstrap **before** obtaining
  its own user permit and constructing `PreparedTarget`.
* `state.rs::ensure_publication_allocator_initialized` runs before outer admission;
  `vm/libcalls.rs` invokes it at transactional admission hooks as well.
* `region_runtime.rs::attach_durable_stream_issuer` joins the shared exact-cohort
  issuer. Runtime-held publication slots retain the issuer for the runtime's
  lifetime, preventing aliases from creating independent colliding namespaces.

The remaining work is the **full object/PGC/control-floor atomic recovery join**:
prepare selected object sources, PGC restart/completion state, control/copy/attempt
floors and log/object/undo cursor state together with the recovered cohort, then
install and release admission atomically. Reuse the existing bootstrap and its
cohort/revision validation in that join. An unsupported/missing newest committed
authority must reject rather than become an unsealed-empty fallback.

## Cross-runtime host ownership: unresolved activation prerequisite

The shared numeric issuer does **not** establish complete live-root or source-pin
coverage. The inspected admission APIs do not require independent runtimes on the
same backing to share one GC coordination state, nor reject the second attached
runtime at the physical cohort boundary:

* `region_runtime.rs::GcCoordinationState` owns `attached_stores`, user admission
  and `source_leases` within one runtime. `attach_store` only increments that local
  count. `begin_gc_with_policy(true)` and `ensure_quiescent_cleaner_admission`
  enforce one attached Store only in that runtime.
* `state.rs::set_shared_region_runtime` registers the Store with the supplied
  runtime; `store.rs::transaction_attach_region_runtime_for_test` installs that
  supplied runtime. Shared-runtime adoption is supported, but these paths do not
  prove uniqueness across independently constructed runtimes for the same file.
* `state.rs::gc_capture_slice` reads its runtime's durable roots and the supplied
  Store's handle/bridge state. It does not enumerate other runtime owners.
* `CaptureBarrier::acquire` authenticates the calling permit through
  `validate_capture_admission` and excludes backing writes/append leases.
  `AppendPolicySlot::SharedState` and `SharedIssuerBinding` contain no host-owner
  registry or global source-lease coverage. Native write exclusion does not stop
  another Store from retaining a host handle or an already acquired source pin.

Consequently, runtime A with one Store can pass its local GC check while runtime
B also has one Store and a host-only live object on the same backing. If B has no
active writer, native capture exclusion alone does not reject this situation.
A's mark can omit B's object; even copying it would require coordinating B's
resident source references before reclaiming the old address. This is an
unclosed admission proof, not a demonstrated actual-file corruption test.
The earlier all-alias pre-copy prerequisite includes this ownership obligation;
the primary GC permit alone never discharges it.

**Minimal proposed fail-closed check, not a root-sharing architecture:** associate
an actual execution-owner token with the existing exact physical backing/cohort
coordination slots. Register it before a Store can expose recovered objects,
acquire host/source capabilities or execute against that storage. Admission must
reject a different runtime identity overlapping any owned backing; sharing the
same runtime remains subject to the existing one-attached-Store GC restriction.
Register/validate the complete cohort under canonical coordination locks, with
no partial registration on failure. Capture/retirement require an opaque owner
capability matching their real runtime and all mapped slots, held throughout
mark, copy, installation and reclaim. Merely testing a foreign runtime's counter
at capture time is insufficient and races future attachment.

Keep ownership alive through outstanding host/source capabilities, not merely
until the last Store detaches: source leases can outlive user admission and must
not disappear from the reclaim proof. Owner release must leave no such pins or
pending maintenance. Metadata-only allocator/unit-test runtimes with zero
attached Stores may share numeric issuance without execution ownership; they
must acquire execution ownership before later attaching/exposing live objects.
This check must use physical backing identity, not filenames or incarnation alone,
and reject overlapping cohorts as well as exact-cohort aliases. It is a proposed
in-process check; no cross-process host-root guarantee is established here.

Required actual-file regression: attach A and B independently to the same file,
retain an otherwise unreachable object/bridge or source lease in B, and attempt
A's complete capture/retirement. Reject B's execution attachment or A's GC before
persistent retirement writes. Also test attachment racing capture, pin lifetime
after Store detachment, accepted metadata-only issuer aliases, and permitted
shared-runtime attachment with the existing multi-Store GC rejection. No runtime
changes are made while the current tests run; producer activation must await this
proof or a concrete existing equivalent demonstrated by its owner.

## Abandoned streams: required finite-history producer input

Verified in the current code: `TxLogEntryRole` has only TObjectPub, TMemoryUndo
and Gc. `persist.rs::StreamPublisher::abort_transaction` is a no-op; its
`abort_does_not_publish_lp` test asserts zero final LPs. `state.rs::abort` /
`clear_active` release workspace/lease state, while
`region_runtime.rs::release_log_segment` changes RAM accounting and burns the
numeric name. None of these operations produces a durable abort certificate.
`clear_active` correctly rejects uncertain commit outcomes rather than guessing
that they aborted.

Recovery's `replay_stream` collects loose-end undo at txid changes and stream end;
`loose_end_tmemory_undo_rollbacks` reads undo payloads.
`TMemory::apply_recovered_tmemory_undo_rollbacks` restores selected granules via
`commit_range_within_capacity`; the file-backed implementation writes, flushes
and fences. That is a storage effect, not a durable closed-stream descriptor.
The existing recovery helper skips invalid-generation undo references; it cannot
by itself certify that a missing undo obligation was safely discharged.

`capture_nonobjects::require_complete_transactions` and `closed_cuts` therefore
correctly reject provisional/abandoned transactions. But keeping that as the only
capture path strands immutable streams after ordinary abort churn. Retaining
those streams forever is not the completion protocol.

Proposed extension, requiring protocol/schema review before implementation:

1. Under real execution-owner/admission exclusion, enumerate every physical LP
   transaction, including abandoned interior transactions and terminal provisionals.
   Resolve uncertain final-LP publication using actual committed metadata. Require
   no assigned writer lease/token for a stream certified permanently closed.
2. Derive complete current linear state across committed and aborted transactions.
   Resolve rollback and deferred cleanup, validate required undo bodies, and fence
   correct current bytes and size before sealing. Do not blindly replay an old
   abandoned undo over a later committed update. Missing required evidence is an
   error; an earlier selected discharge can replace it only through actual authority.
3. The private producer returns an opaque abandoned-stream discharge tied to the
   exact scoped physical endpoint: header generations/sequences/counts and observed
   transaction identities, committed prefix/count (possibly absent/zero), paired
   object/undo floors, and global name floor preventing rebirth. Include complete
   object/root/table/size replacement coverage for any committed entries in the
   same stream. Uncommitted object/root bodies never become publications.
4. Encode that endpoint as a distinct capture state, not `Closed(ControlCut)` with
   a fabricated final LP, and not `GenesisRetained` forever. The complete selected
   control seal is the durable discharge receipt; no per-abort receipt is required
   merely because the original stream lacked an Abort role. Reader validation must
   distinguish retained endpoint validation from legitimately fully retired bytes.
5. Only after verified selected closure and atomic installation may physical
   log/object/undo extents retire. Until sealing, old undo/restart evidence stays
   usable; after sealing, readers must exclude discharged provisional undo so it
   cannot roll back the new authoritative linear state. Stale writers cannot
   reopen the certified abandoned name. Descriptor omission is a later forgetting
   transition, not automatic permission from this discharge.

Keep the ordinary committed scanner strict. Add a producer-side raw transaction
classification/discharge path and a typed selected replay-plan consumer; never a
`skip_incomplete` boolean. The capture model currently rejects pending/abandoned
capture unless resolved, but does not encode a certified physical provisional end.
That distinction needs an explicit finite transition/control before activation.

Actual-file acceptance: repeat undo-before-in-place-write followed by abort on
fresh names; include abandoned A then committed B, same-granule later commits,
provisional object/root records, and uncertain final-LP acknowledgment. Seal a
complete replacement, retire and reuse every discharged extent, reopen, and check
current linear bytes, roots, counts and fresh names. Inject crashes before/after
rollback fences, seal, installation and partial retirement. Assert no post-seal
stale undo application, no leaked live pins, and reclamation progress under repeated
abort cycles; cumulative descriptor forgetting remains a separate measured bound.

## Producer API boundary for the next assignment

Proposed `state/control_capture.rs::PreparedControlCapture` remains private and
unimplemented pending the allocation-fix checkpoint and parent assignment.
Its constructor should borrow the real `CaptureBarrier` and `GcPageReader`, take
publisher region plus an internally obtained completed live snapshot and genuine
acknowledged copy evidence, and itself reselect authority and validate complete
boundaries and all class obligations. It must not accept a caller-certified
payload vector, trusted completeness flag, or synthetic ordinary origin.

The output should own the typed accumulator/envelope inputs plus the captured
scope/revision and source dependencies; encoding can then produce the existing
`ControlPublicationPlan` using freshly observed attempt frontiers. A consuming
handoff to reservation must retain those dependencies through publication and
installation. Exact live-snapshot/copy-proof parameter types require the parent
assignment's API review; no new public proof constructor is proposed here.
This producer neither restores the already-working stream allocator nor grants
permission to trim. Unimplemented layout/PGC replacement obligations above must
remain explicit errors or an explicitly restricted capture mode, not claimed
whole-goal completion.

## End-to-end actual-file acceptance

Use two mapped regions, independent aliases and production entrypoints. Commit a
shared cyclic graph, a host-only live alias, global/table null and empty updates,
size changes and mixed linear-memory/undo transactions. Finish real copies and a
class-complete control batch, install/release it, physically retire **and reuse**
original LP/data and obsolete maintenance extents. Verify the running host alias
still works; close/reopen through the public API and verify rooted graph aliases,
typed bindings, layouts, sizes, linear bytes, counts and new append frontiers.

Inject failure before/after every reservation initialization, LP/count fence,
seal acknowledgment and installation boundary. Before a new committed seal, old
authority must suffice; after it, recovery must use the replacement. Corrupt newest
closure or a reached replacement body must fail without old-authority fallback.
Old/unreachable body corruption must not cause reads. Installation failure must
leave admission closed across aliases, including same-incarnation cloned files
being rejected as foreign backing. Repeat capture/retirement so control and PGC
history are actually replaced, not just original application LPs hidden once.
Measure physical extents, reads/writes and retained history honestly; this proposal
and finite tests do not establish a general storage bound.
