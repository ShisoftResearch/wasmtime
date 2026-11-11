# B conditional source contract: one fresh bootstrap + whole copy-context capture

Design only for NEW `gc-capture-work-2026-11-11` at 7deef7c41d. No native edits,
Cargo, remote actions or measurements. A's four files are owned by Carver; B
must coordinate its small capture-module declarations only after A is frozen.

## Minimal output and API

```rust
// persist/gc_copy: private fields/constructor, no unchecked complete boolean.
struct CompleteControlInitializationFacts {
    selected: ControlSelection, // Option<Arc<ValidatedControlBundle>> + Arc inventories
    context: GcCopyContext,     // actual ALL-version ordinary maps + validated copy index
    bootstrap: CompleteBootstrapObservation,
    observation: InitializationReadObservation, // original native capture identity
}
struct CompleteBootstrapObservation {
    // Exact positional cohort; references existing canonical descriptor owners.
    regions: Vec<(ControlScope, StorageCoordinationKey, AppendPolicyRevision)>,
    installed_head: Option<ControlBatchId>,
    selected_birth_floor: Option<u32>,
    next_stream_floor: u32, // max of actual ordinary headers/C floors/unused RAM issuance
    // Original owner/mapping/slot/op-lock evidence remains in initialization owner.
}

// Source path: append_policy/capture/initialization.rs (new child).
// Capture.rs module/export lines are coordinated with A owner, not edited now.
ControlInitializationExclusion::acquire(session, permit, reader) -> Result<Self>
    // SAME canonical capture mechanism, owned session, primary writer DISABLED.
    // O(cohort) identities/locks only; no verify_unsealed/discovery/full replay.
validate(permit, reader) -> Result<()>

// Source path: persist/gc_copy/initialization.rs or new control_initialization.rs.
ControlInitializationCursor::new(reader, initialization_guard) -> Result<Self>
step(log, runtime, permit, ReadBudget) -> Result<SourcePreparation>
finish(self, log, runtime, permit) -> Result<PreparedControlCapture>
```

The cursor owns the exact closed guard; read facts cannot be rebound to another
capture. Finish checks complete/unpoisoned, attaches actual bootstrap authority,
then transfers the context and enables/binds primary writers without an exclusion
gap. It never calls legacy capture_copy_context/from_scans after its phased join.

State's `ControlCaptureCycle::Initializing(cursor)` comes before Preparing.
`advance_paged_postmark` services it and returns one slice BEFORE its WholeDead/
Mixed match. No cleanup, copying or source selection sees partial facts. Reference
and unbounded calls drain the SAME cursor. No legacy shortcut/fallback protocol.

## Exact read phases (one selection/inventory set)

1. Descriptor/owner acquisition: obtain raw slots, op-lock Arcs, current mapped
   reader, backing/incarnation/geometry and actual execution-owner pins. Preserve
   complete cohort ordering and duplicate backing/mutex refusal. Claim/bind owner
   exactly as old bootstrap; these are process-local effects, not ignored effects.
   Owner claim and bind_execution_owner MUST precede closed native capture:
   the existing owner-claim mechanism itself rejects a captured backing.
2. Acquire closed native capture with writer_enabled=false; keep the existing
   runtime session and no-gap ownership/drop semantics. No ordinary append lease
   is minted. The guard excludes native aliases between bounded calls.
3. Run ONE fresh SelectedControlCursor over that immutable cohort. Some C owns
   its Arc inventories; None requires the same real all-region physical inventory
   discovery. All selected corruption/scope/head gates remain; no F fact reuse.
4. Observe bootstrap headers/floors/revisions by walking those same inventories,
   one stream per work unit. Validate installed slot policy/head against selected
   actual head, complete scopes, owner/geometry, serial overflow and genuine
   unallocated/cohort cases. Include unused issuance and existing shared issuer
   floor so no stream ID can be reused.
5. Complete whole copy-context capture using selected replay builders + shared
   ranged committed metadata reader. No-C uses exact old untrimmed eligibility.
   Ordinary roots are not a substitute for ALL ordinary object-version origins.
   Build regional origin maps and one global equality join incrementally. Dead
   and obsolete equal-version conflicts must reject before cleanup/copy.
6. Read relocation certificates with existing CertificateRecordCursor / exact
   existing stream semantics. Keep full CRC/framing/commit/scope/order checks.
   Preserve the existing OFFSET no-C GCRL refusal and physical serial/epoch
   order checks BEFORE any sorting/admission. Carried proofs come only from the
   selected owner and match its batch. Store
   certificate metadata in ordered (scope,serial) keys; preserve exact duplicate
   idempotence and changed/fork/predecessor/origin/kind/source rejection.
7. After ALL ordinary maps/global equality checks complete, consume certificates
   in existing required serial order, one/work, into GcCopyOriginIndex, preserving
   original missing-predecessor identity semantics. Observe selected serial
   floors one scope/work. No sorting a bad physical chain into a legal chain:
   the old per-stream physical certificate-order gate runs before admission.
8. Seal CompleteControlInitializationFacts by ownership transfer. Scratch maps
   drain per entry or transfer to explicitly accounted cleanup; no terminal
   full Vec sort/global join/drop. Typed outputs are process-local provenance,
   never permission to omit history or return fake ordinary publication proof.

## Hidden verify_unsealed gate MUST be preserved

Old `publication_bootstrap_region` calls append_policy_slot -> verify_unsealed,
which may scan every block. An initialization-only raw descriptor accessor can
avoid doing that scan before the cursor, but must preserve its result policy:

- An installed selected policy must match current selected seal/cohort/revision.
- Without installed policy, physical control/carrier headers cannot be treated
  as unsealed app storage or implicitly adopted just because a newest C validates.
- Required recovery/quarantine/missing-policy/authority_required states reject.
- Use real ranged inventory facts to decide this; do not add a public skip flag,
  force unsealed_verified=true, or weaken ordinary/cold bootstrap entrypoints.

## Exact issuer-install helper and deadlock review

Existing `share_stream_issuer` calls native.check_unclaimed, which rejects any
capture. A direct reordering of current functions therefore DOES NOT WORK.

New private helper in append_policy/issuer code, called only from guard.finish:

```rust
share_stream_issuer_for_initialization(
    actual_guard: &ControlInitializationExclusion,
    facts: &CompleteControlInitializationFacts,
) -> Result<Arc<DurableStreamIssuer>>
```

1. Check facts' original capture identity, all actual reader/backing/scope/
   incarnation/geometry/revision facts, owner and immutable read phase.
2. Acquire the EXISTING canonical per-region operation mutexes in backing order,
   then slot/native locks in the established order. No callback or runtime
   registry lock is held here. Validate all participants before first mutation.
3. Instead of check_unclaimed, require EACH native capture pointer equals this
   exact guard, primary writer is disabled, active mutations/append leases are
   zero, and every slot is nonquarantined with the expected scope/revision/head.
   Presence of an arbitrary capture is never sufficient.
4. Reuse old issuer rules: one established identical issuer/cohort on every slot
   or one fresh issuer attached to the entire cohort; floor never decreases;
   selected cohort and overflow checks unchanged. Extract only the common
   merge/install body if needed; existing unclaimed bootstrap path stays strict.
5. RELEASE native/slot/operation locks BEFORE
   runtime.attach_durable_stream_issuer, as existing bootstrap does. The closed
   native guard remains installed throughout, so releasing mutexes is not an
   admission gap. Runtime attachment merges actual unused RAM issuance/floors
   and compares full revision authority; no fabricated cached authority token.
6. Revalidate source guard/facts, enable primary preparation writer and bind the
   actual native backend, then transfer to PreparedControlCapture. Enablement
   cannot happen before complete context/issuer gates. Do not drop/reacquire the
   native exclusion, fabricate an application publication binding, or add live
   cold adoption.

Unwind: before enablement no persistent storage effects occur; claim/session/
issuer attachment are RAM effects and must retain existing monotonic/error/drop
semantics. A failed cursor yields no usable context; dropping partial owners
releases only this actual capture/session. A partial issuer attachment error must
not enable writers or expose a half-cohort context; existing recovery/quarantine
and admission remain authoritative. If binding fails, retain existing original
preparation cleanup behavior; no empty-context fallback.

## Conditional GO / remaining audit blockers

- Effect-order model must cover owner claim, exclusion acquisition, whole context
  complete, issuer attachment, primary enablement, cleanup/copy and errors.
- Source compare old no-C/selected namespace and origin/certificate rules, plus
  unsealed-header guard, selected installed-head identity, cold floors and all
  overflow checks. Selected diagnostic order may change only under parent's
  accepted independent readonly-class reorder; no local role/CRC precedence loss.
- Source confirm all raw descriptor/acquire helpers truly O(cohort), especially
  append_policy_slot/verify_unsealed or an accidental bootstrap call in a wrapper.
- Preserve first-capture fixture paths where no issuer exists; never assume a
  preceding user commit or a preexisting valid cached registry attachment.
- If a required lock/authority split cannot be implemented narrowly, keep B as a
  proposal rather than claim that cursorizing just the context fixes its peak.

Ready handoff additionally moves large GcCopyContext/scratch owners into an
explicit disposal owner/phase. Replacing Preparing with Finalizing must not
implicitly destroy all historical maps in an unbudgeted prepare call. Existing
GcCopyOriginIndex::discard_one supports a narrow per-entry RAM cleanup path.

No implementation or latency claim. This is the smallest whole bootstrap +
context sharing contract identified from actual source, conditional on Astra's
model and parent-approved ownership assignment.
