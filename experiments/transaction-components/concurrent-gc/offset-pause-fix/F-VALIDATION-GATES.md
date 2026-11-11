# F validation gates: source audit and implementation obligations

Status: frozen source-audit contract, 2026-11-11. The narrow object-only F snapshot
is not by itself a replacement for the old pre-cleanup validation gates. This
audit did not run native tests or edit native code. Paths below are relative to
`crates/wasmtime/src/runtime`; line numbers identify the audited source and may
move during concurrent implementation. The companion JSON records source hashes.

## Old call chain and ordering

`transaction/state/retained_closing.rs::RetainedClosing::capture` (201)
calls `with_recovered_region_snapshot`. Single-region
`transaction/persist.rs` (3172, 2674, 2688) calls `recovered_region_input` /
`recovered_region_input_inner`, loading type layouts and running full recovery
before invoking the callback. The callback then calls `current_inventory` (208),
computes E/F delta, and calls `capture_current_snapshot` (213).

Under `vm/memory/tmemory/recovery.rs::recover_region_inner` (404):

- With selected C: `recovery/control_activation.rs::recover_selected` (269)
  validates selected authority, performs committed suffix replay and raw undo
  classification, then `RecoveredRegion::merge_region_set` (recovery.rs:884).
- Without C: discovery, unsupported-directory rejection, latest PGC manifest,
  nonobject metadata scan, ordinary/certificate replay, object provenance,
  generic winner checks, GC identity checks, selected root/size validation and
  required undo validation all finish before returning `RecoveredRegion`.
- Multi-region no-C recovery calls `recover_region_part` with deferred
  nonobject materialization, then globally merges canonical metadata before
  selected root/size and undo bodies are validated (recovery.rs:999-1013).

`current_inventory` (retained.rs:692) performs object canonical joins/latest
selection, including carried/moving baseline checks. `capture_current_snapshot`
calls `scan_cut` (324): exact cohort/selected envelope, publisher-zero rule,
physical inventories, certified replay starts and application boundaries. Fresh
suffix observations may be reused only inside the same stable recovery snapshot.

F seal (`retained_closing.rs:717`) precedes resident/object cleanup
(`state.rs:6912-7070`). Postmark WholeDead/Mixed retirement happens at
`state.rs:6665` onward, before final-C `FinalControlCapture::step` invokes
`reconcile_linear_for_capture` in the later Control phase. Consequently, final-C
validation alone does not preserve the old rejection-before-cleanup ordering.

## Required gates and the minimum data to retain

### 1. Physical inventory and authority

Preserve complete selected-C semantic authority, exact publisher/cohort rules,
physical generation/extent/header checks, certified replay eligibility, LP CRC
and role validation. Full `PhysicalInventoryCursor::stream` already rejects
`REMOVED_DIRECTORY_STREAM = 0x1fff_fffa` for logs and masked data owners.
There is no current `DirCheckpoint` decoder; do not add a compatibility reader.
There also was no blanket rejection of every unknown packed publication domain.

No-C ordinary replay skips exactly PGC, GC_RELOCATION, REMOVED_DIRECTORY,
GC_CONTROL and GC_CARRIER streams (`recovery.rs:2058-2070`). It does **not** skip
physical log streams GC_COPY or `0x1fff_fffe`. `is_application_log_stream` is
therefore not an adequate filter for this validation pass. Application cut
enumeration remains app-only; preserve existing final-entry-role count semantics.

### 2. Canonical root/size metadata and selected bodies

`recovery/nonobject_metadata.rs::insert` (383) retains all normalized key/version
groups across the cohort. Ordinary equality includes region, entry position,
full committed-publication identity and the complete entry. Carried versus
ordinary evidence at the same version conflicts even if values match. A later
version cannot hide an earlier conflict. Only after global joining may highest
versions be selected and their bodies validated (`decode_selected`, 597).

Carried facts must come from the opaque validated selected-C bundle, once per
cohort at its designated publisher. Evidence binds its batch ID; retain the
same owned bundle, digest/scopes and outer stamp/pin. For moving mode, physical
root evidence takes precedence over logical carried root evidence only for an
identical key/version; all other versions still participate in joining.

Selected ordinary validation includes incarnation, block generation/kind,
chunk-member identity, record extent/published tail, outer role/logical ID/version
and expected kind. Sizes are exactly eight bytes and normalize to the expected
owner/memory key. Global roots contain exactly one nullable slot; table roots
must have valid slot framing; decoded IDs fit the persistent namespace.

Offset roots also validate every direct slot's target allocation/generation,
outer and inner object identities, version/layout/record length/kind/direct flag,
and nonzero layout (`recovery.rs::validate_direct_root_addresses`, 1437).
These are prefix/framing checks, not a demand to decode every target object body.
No selected root/size body CRC existed. Validate ranges/slots without allocating
complete values. Missing or corrupt superseded bodies must remain permissible;
missing/corrupt selected bodies must fail before F authority.

### 3. Generic publication metadata and fallback bodies

Preserve per-region `ResidentWinnerBuilder` checks for all TObjectPub logical IDs
and all versions. Its equality is winner plus original physical origin, less
strict than the typed nonobject full-publication identity. Do not silently apply
the stricter typed rule to generic records.

No-C replay additionally validates each present nonobject/non-root/non-size
publication's framing/header role/ID/version, including obsolete versions, and
rejects a missing publication if it equals that region's latest winner
(`recovery.rs:2138-2172, 476`). This fallback includes TMemory, TTableSize and
unknown domains. Selected-C replay does not perform these generic body reads;
retain that distinction. No invented unknown-domain rejection.

Global merge rebases regional winners and reduces them (`recovery.rs:999, 580`);
it is not only a rebase. Its old unstable logical-only ordering could hide an
equal-version generic conflict behind a newer candidate. Parent explicitly
authorized the separate deterministic correction in `generic-ties/GO.md`:
among regional latest candidates, reject conflicting `(logical ID, version)`
rebased locations before max selection. Regional/typed rules remain unchanged.

### 4. Opaque application-stream GC records

Both old paths validate committed application-stream Gc record geometry, full
wrapper/header CRC, role/ID/version/encoding/stream identity and chunk-member
identity, then reject duplicate `(epoch, sequence)` across the cohort
(`recovery.rs:2196, 542, 1000`; `control_activation.rs:333`). The no-C reserved
streams discussed above also need their old replay coverage.

A ranged opaque wrapper validator may discard inner payload bytes. Old F did
not semantically decode every DGC payload. Do not impose GCRL2 singleton/group
constraints on arbitrary application GC transactions. Relocation GCRL2 keeps
its own complete framing/CRC/serial/scope/commit checks and offset restrictions.

### 5. Undo validation without payload materialization

Committed-only events miss abandoned undo. Preserve raw transaction
classification, cohort-wide maximum committed version per logical ID, and
required-pending selection (`recovery/undo_recovery.rs`).

For a retained committed record, validate LinearUndo kind, header role/ID/version,
TMemory kind and published tail. A legitimately retired/reused committed body
is permitted. A pending version above the global committed floor needs a
present valid body and framing/header checks; superseded pending bodies need
not be read. The old path has no body CRC or deep payload parser here, so F
need not copy undo bytes merely to preserve these rejection gates. Actual
rollback materialization/application may remain mandatory in final C. That
later action does not replace the pre-F checks.

### 6. Latest PGC manifest

No-C `LatestManifestCursor` (`recovery/manifests.rs:73-109`) selects the latest
per-region candidate, rejects conflicting duplicate identities, and validates
the selected record's CRC, checksum/reference/sequence and GCM1 envelope.
Merge preserves the cross-region selection checks. Superseded PGC payloads
are not all decoded; page dependencies remain collector-lookup obligations.

Selected-C `recover_selected_manifest_requiring` (control_activation.rs:474)
also checks the exact replay plan, singleton final GC records, no unresolved
suffix, supersession epoch fence and required anchor when requested. Reuse a
completed selected-bundle validation only if it actually established these facts
under the same outer stamp and source pin. A prior E observation does not prove
a changed post-E suffix. The old cursor's final read is bounded by 64 KiB, not
by an arbitrary byte-one budget; adapt it before claiming byte-one slicing.

## Integration and verification contract

All necessary gates must complete privately before F can authorize cleanup.
Check owner/source/publication/control revision and pins before each slice and
handoff. Discard stale partial work. Two-retry fallback stays cooperative and
closed; no monolithic fallback. No weakening is justified merely because normal
writers currently emit known classes. Reuse only exact scoped proof, never a
cached replay start detached from its complete selected bundle and observation.

Native differential regressions should include malformed committed GC wrapper,
duplicate GC identity, latest PGC corruption, selected root/size corruption,
offset-root wrong target generation/header, absent superseded body, cross-region
obsolete nonobject conflict, required versus discharged pending undo, invalid
retained committed undo header, no-C generic missing regional winner, and the
authorized generic tie permutations. Each error case must fail before F seal
or cleanup. Existing old recovery is the oracle except the explicitly authorized
generic tie correction. Budget-one tests must expose all body/metadata work.

Work ownership communicated by parent: Boyle opaque GC and F integration;
Popper nonobjects/generic gates; Darwin undo/PGC; parent selected-C pipeline.
This audit is a prerequisite list, not a claim those implementations are done.
