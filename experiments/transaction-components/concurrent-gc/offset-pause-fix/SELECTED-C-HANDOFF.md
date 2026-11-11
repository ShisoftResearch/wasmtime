# Selected-C cursor: final coordinated boundary

This handoff refines Stage 2 without changing its authority protocol. Parent owns selected-C staging; Boyle owns physical inventory/canonical joining and the retained snapshot path. Astra remains read-only for runtime code.

## Agreed API

```rust
// In recovery/control/semantic/selection.rs, exported through semantic.
pub(crate) struct SelectedControlCursor { /* private owned state */ }
impl SelectedControlCursor {
    pub(crate) fn new(reader: GcPageReader, publisher: u32) -> Result<Self>;
    pub(crate) fn step(&mut self, budget: ReadBudget) -> Result<SourcePreparation>;
    pub(crate) fn finish(self) -> Result<ControlSelection>;
}
// SourcePreparation reports bytes, work, done; no new parallel progress type.
pub(crate) struct ControlSelection {
    selected: Option<Arc<ValidatedControlBundle>>,
    inventories: Vec<Arc<PhysicalInventory>>, // actual region order, including empties
}
impl ControlSelection {
    pub(crate) fn selected(&self) -> Option<&Arc<ValidatedControlBundle>>;
    pub(crate) fn inventories(&self) -> &[Arc<PhysicalInventory>];
    pub(crate) fn into_parts(self) -> (
        Option<Arc<ValidatedControlBundle>>, Vec<Arc<PhysicalInventory>>
    );
}
```

`new` only checks fixed/cohort facts and stores ownership; no bootstrap scan, sort, inventory walk, or bundle decoder runs in it. All work is charged through `step`. `finish` rejects incomplete/poisoned state and moves the already-finished result without building/reducing/cloning a whole map. Nothing can construct `ControlSelection` from a caller's `None` or unauthenticated descriptors.

The bundle stores Arc inventories, sharing the same maps returned in `ControlSelection`; old getters can return `&PhysicalInventory` via dereference. Boyle's retained snapshot consumes `into_parts()` and does not rescan physical metadata. The cursor builds full inventories even when no control head exists, after complete log-only head discovery; this is intentionally a **cohort recovery query for F**, not a replacement for every generic single-publisher query.

## Exact old cohort rule

`recovery/control_activation.rs::select_bundle` (baseline lines 49–94) is the reference:

1. Check publisher index and complete mapped input count.
2. For every region other than the publisher, scan control seals and require `latest()?.is_none()`. A committed head there is an authority conflict, not a competing serial to compare globally.
3. Only then call `ValidatedControlBundle::read_selected(reader,publisher)`.
4. If selected, require its scope publisher and contract region count to match the entire recovery cohort.

Production passes publisher 0. The parameter supports isolated fixtures with a designated nonzero publisher. Thus the new cohort cursor can mirror the rule for its supplied publisher; F passes 0. Global `None` requires absence in **every** region under one fresh/stable observation, not merely absence in region 0.

`retained.rs::scan_cut` also checks nonzero publisher heads (baseline lines 314 onward), but does so after reading selected region 0 and alongside cut construction. Reusing `select_bundle`'s ordering is clearer and already matches normal cohort recovery. It is not safe to call its existing synchronous loops and count them as one unit.

Keep `ValidatedControlBundle::read_selected(reader,publisher)`'s existing per-publisher semantics unchanged unless explicitly refactored later. Several isolated callers/tests can query a nonzero publisher. Do not silently strengthen that generic method's semantics as a side effect of adding the F cursor.

For all nonpublisher regions only seal presence/absence is needed, not carrier/body decoding: the existing rule rejects *any* committed head. Malformed log metadata also fails closed. Share each region's log-only inventory/attempt scan instead of scanning it twice. Do not call `ControlSealCursor::default().step` before staging its bootstrap: that convenience route currently does a synchronous full scan internally.

## Actual hidden bulk work and minimum extraction

All paths below are relative to `crates/wasmtime/src/runtime/`.

| Location | Hidden work | Required staged form |
|---|---|---|
| `vm/memory/tmemory/recovery/control/attempts.rs::inventory` | Every physical block, then sort/window-check of control/carrier logs | New log-only bootstrap cursor, one descriptor per work unit; ordered insertion plus budgeted transfer rather than final full sort. Must not inspect data headers during head selection. |
| `control/attempts.rs::ControlAttemptCursor::step` | Already bounded metadata operations when provided inventory | Reuse with remaining work. `finish` moves vectors into Arc and is suitable. Account Vec allocation/capacity costs honestly. |
| `control.rs::ControlSealCursor::step` | Standalone/default path initializes a whole inventory | Always use `from_attempts` after staged bootstrap/attempt completion. Its reduction loop is bounded metadata work. |
| `control.rs::ControlSeal::read_envelope` | `with_publication_payload` authenticates a whole record before callback checks fixed length | Envelope is fixed-size, but reject an oversized physical record from its header before any full CRC/copy; otherwise malformed input remains an unbounded operation. |
| `control/carriers.rs::CarrierScanCursor::reduce_one` | Reads/authenticates a whole LP payload, decodes every carrier in the group, loops all frames into accumulator | Owned payload/CRC cursor with byte budget, frame decoder and staged accumulation. Existing `step` is explicitly **not byte-bounded**. Keep the group private until every frame and wrapper validates; error poisons the whole partial group/result. |
| `persist/gc_control.rs::ControlCarrier::decode_group`, `ControlPayload::decode` | Whole frame group and variable-length roots/contracts | Stream frame boundaries, then root/stream/scope elements. One large frame cannot count as one unit. Reuse decoding validation rather than inventing a relaxed parser. |
| `persist/gc_control.rs::ControlBatchAccumulator::finish/verify` | All contracts/cuts, all records, ordinal/class counts, all encoded carrier bytes for digest, then collect | Owned finalization cursor: per-record checks and canonical digest byte chunks; no success until exact closure matches selected envelope. Avoid repeated `encode()` of the same giant frame. |
| `control/semantic.rs::read_selected` selected_carriers and payload dispatch | Full filter/collect, `root.object_ids`, per-frame work | Move/reduce bounded metadata/root slots with cursors. Selected-carrier evidence stays complete for later authority protection. |
| `semantic.rs` physical inventory phase | Full `PhysicalInventory::scan` per region | Boyle's `PhysicalInventoryCursor`; preserve all header/generation/overlap/sequence checks. Share finished Arc maps. |
| `semantic.rs::validate_floor_bounds` | Nested floors/streams/certificates and all root IDs | Maintain per-scope aggregates while reducing; finalize one scope/record/root at a time. Exact checked arithmetic and allocation floors preserved. |
| `semantic.rs::build_replay_streams` | All captured/born streams; per-stream whole validation, `log_entry_counts` collects all blocks | Staged stream-plan builder; per-log count capture/validation, ordered keyed lookup, then exact plan insertion. A stream with millions of blocks must be splittable. |
| `semantic.rs::validate_stream`, `inventory.rs::validate_endpoint` | Windows/checks across a whole stream; certified-start construction scans entire index | Per-stream validation cursor and staged certified start described below. Do not weaken abandoned/empty-prefix endpoint checks. |
| `semantic/v4.rs::validate_current_authority` | Every covered PGC log entry, all selected carrier protections | Cursor over streams/logs/entries/selected records; protect actual chosen C/carrier positions from their own retired prefixes. |
| `semantic.rs` certificate provenance | Sort every certificate, canonical origin join for all object/versions | Ordered keyed insertion, cursor over completed order, preserve serial predecessor/origin semantics and old-version conflicts. |
| `semantic.rs` ordinary suffix verification | Every region/stream; repeated `validate_selected`; full cursor drain | Per-plan preparation and bounded `CommittedStreamCursor::step`; preserve canonical committed publication identity. |
| `semantic.rs` selected copy construction | All certificates, `covers_origin`, final collect | Bounded joins and moving ownership into final vectors/maps; no one-shot collect. |
| `semantic/direct_move.rs::validate_moving`, `validate_trace_rebind` | Source lists, full physical record/edge validation, root slots, graph catalog, trace checkpoint recovery | Separate owned phases with source/body byte budgets. This feature must not silently use the old full helper. Exact physical offsets/generations and complete E rebind proof still mandatory. |
| `CommittedStreamCursor::from_certified_start/from_certified_prefix` | Entire log index in constructor, including all header/sequence and exact required-tail checks | A builder that stores start/ordinal/previous/first and visits one index entry per work unit; finish constructs the cursor only after all checks. |
| `SelectedStreamReplay::cursor/validate_selected/validate_log_snapshot` | Full stream checks even after outer cursor appears bounded | Parent adds staged plan preparation; calling these unchanged inside one step would reintroduce unbounded work. Reuse completed validation only under exact outer stable observation. |

`SourcePreparation` is accounting, not a real-time guarantee. BTree operations have size-dependent CPU cost, allocator behavior and a bounded read can still fault; the target is removal of unbounded input-sized work from one GC invocation.

## Minimum certified replay helper

Extract existing logic in `committed_scan.rs` into an owned builder (parent or Boyle only after explicit ownership agreement):

```rust
CertifiedReplayCursorBuilder::from_start(start: CertifiedStreamStart, region: u32)
CertifiedReplayCursorBuilder::from_prefix(start: CertifiedPrefixStart, region: u32)
.step(view, index: &dyn RecoveryLogIndex, work: usize) -> Result<ScanProgress>
.finish() -> Result<CommittedStreamCursor>
```

Do not hold view/index references. Store only the existing start witness, ordinal, previous sequence, first matching descriptor, and terminal state. Preserve checks for strict index ordering, uncovered sequence gaps, retained cut identity, cut entry count, exact required tail/empty frontier and entry bounds. Only complete builders mint a usable cursor. Existing synchronous constructors may drain this same builder; no alternative compatibility parser is needed. The outer plan builder still validates actual selected bundle identity and log snapshot.

## Integration and test gates

- Stamps before each slice and handoff cover *all* head/physical/semantic stages. NoC checked at one time and inventory captured after a mutation is not a single snapshot; reset the whole private construction.
- Never expose a partly validated `ValidatedControlBundle` through public crate APIs. Keep a private building struct until all canonical joins, physical validations, supersession checks, moving checks and closure are done.
- Compare complete selected/None/error results against existing synchronous semantics on stable fixtures, including two publisher heads, designated nonzero fixture publisher, newer corrupt selected envelope/carrier with older valid head, no C with malformed unrelated data, and post-C ordinary suffixes.
- Parent owns selected staging source. Boyle owns physical inventory and F canonical/noC work. Existing synchronous recovery remains an oracle until equivalence is established. No runtime source changes are made by this handoff lane.
