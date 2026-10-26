# Remove durable object mapping checkpoints: concrete dependency map

Date: 2026-10-26. Status: read-only handoff for the user's revised architecture.
The requested target is a fully resident `ObjectTable` rebuilt by scanning
committed records, with no radix directory and no durable snapshot of the
per-object address map. Cache, lazy-load, eviction and owned-read-facade work is
stopped. Earlier bounded-directory/access contracts are historical proposals,
not the active objective. Source leases, generation-checked record cells and
bounded GC tracing remain correctness/resource primitives; the pure codec is
frozen and can be reused only where independently useful.

Settled user decision: **no backward compatibility anywhere in active GC**.
Remove legacy readers, migrations and fallbacks. Unsupported old storage/record
formats are explicitly rejected; no old checkpoint reader is retained. The
parent's GCRL2 codec/integration remains pending the new graph/composition gate.
Existing scan paths below identify code to reuse or replace, not permission to
keep GCRL1 or other legacy recovery enabled.

Only this document is authored here. No source changes, Cargo, staging or commits
were performed. Inspected worktree: `.worktrees/persistent-gc`, parent primitive
checkpoint `7b1ecdfaef`; parallel edits may move line numbers. Paths below are
relative to `crates/wasmtime/src/runtime/`. `T/` means `transaction/`, and `R/`
means `vm/memory/tmemory/recovery/`. Function names are the implementation anchors.
Tests named below were inspected, not rerun for this document.

## Full removal and settled old-format rejection

| Choice | Result |
| --- | --- |
| Replace DGI3/radix with the old positional `ContextBuilder` directory | Still appends one entry per current object plus indexes, cuts and a manifest. It is a duplicate durable map and **does not satisfy the request**. The historical transitional path is not an accepted final or compatibility solution. |
| Stop only radix leaf/index writes, retain cut capture/publication | Existing manifest requires directory coverage; old map/cuts still grant retirement authority. Unsafe if treated as a complete new snapshot. Not full removal. |
| Fresh directory-free operation | Scan committed application LPs and committed relocation decisions, reconstruct resident winners/table, retain required replay evidence, and write no object-map pages/cut tree/directory manifest. This is the requested target. |
| Read/migrate an old checkpoint, then populate resident slots | Rejected by the user. Remove the reader/migration path; report unsupported format rather than importing its state or falling back to raw records. |

Removal does **not** mean removing the PGC marking manifest/pages, frozen GC
root/frontier context, ordinary object publications, or same-version relocation
decisions. They prove liveness/progress or individual committed changes, rather
than persisting another whole current-object location map. A GC root list is
not an object-address directory. Keep these distinctions in counters and tests.

History matters: `fc3bc847e4` changed directory representation/reuse, while
`cf7cb4c83d` already contained the coupled paged-GC/directory-recovery pipeline.
Reverting only the stable-key increment restores positional mapping writes;
reverting the entire earlier coupled commit can remove required PGC/copy/recovery
behavior. Remove the dependency call graph coherently, not by equating a commit
boundary with the requested architecture boundary.

Resident object metadata is intentionally proportional to the recovered heap.
Do not continue to claim bounded idle slot RAM or enable lazy cache eviction.
Temporary scan/winner buffers may remain resident or use existing derived scratch
sorting; scratch is never durable authority. Shared runtime resident metadata
still coordinates versions/relocation across stores. A method named “directory”
is not automatically a durable checkpoint and must not be mechanically deleted.

## Current critical path and replacement

`T/state.rs::durable_persistent_gc` currently funnels completed mark/cleanup into
`RuntimeDirectoryGc::from_completed`. The latter drops the completed collector,
builds a directory/cuts, publishes `GCRS1`, installs `SnapshotDirectory`, drains
resident state, recovers the proof, then physically retires. Merely deleting
`DirectoryBuilder` leaves both progress and retirement incorrectly coupled.

| Current `T/state/directory_gc.rs` phase/state | Directory-free disposition |
| --- | --- |
| `Discover`: scan previous directory manifests; create `DirectoryCheckpointSession` and `DirectoryBuilder::with_previous` | Remove from runtime GC. Keep only minimal unsupported-format recognition needed to reject old data, not directory body decoding or recovery. |
| `Objects` / `capture_objects`, `SealObjects` | Remove full current-map capture, per-entry source-validation-for-checkpoint, DGL/DGI/positional page writes and builder release transitions. Ordinary source validation needed by copy/recovery remains. |
| `Cuts`, `SealCuts`: `DirectoryCutsCaptureCursor`, `DirectoryCutBuilder`, certify closed cuts and assemble manifest | Remove directory-specific capture and all cut-tree writes. Existing PGC application-frontier context remains necessary to decide whether a liveness proof applies after reopen. |
| `Validate`, `Publish`: `validate_directory_checkpoint_step`, `publish_directory_checkpoint`, `DirectoryPublicationAttempt` | Remove directory publication and its receipts/exact-head recovery state. Do not delete exact outcome handling for PGC publications or relocation decisions. |
| `Install`, `Drain`: `SnapshotDirectory`, `rebase_committed_persistent_winner_directory`, `DirectoryRebaseDrain` | No persistent/external base switch. Retain the resident current sources/versions already established by commits, completed logical cleanup and committed relocation replay. No full-map replacement with an old replay snapshot on a failed prepublication operation. |
| `Reconcile`, `ReleaseRecords` | Retain only the resident-record cleanup actually needed after logical deletion/physical redirection. Do not perform checkpoint-specific base reconciliation; retain alias identity and all independently held source leases. |
| `RecoverProof` | No need to discard/recover the collector merely to make room for mapping builders. Preserve the completed collector and exact acknowledged PGC anchor, or recover it by that anchor if the runtime phase design requires it. |
| `WholeDead` | Reuse `retire_dead_object_chunks_step` under completed liveness, generation/lease checks and conservative copy-endpoint retention. Not authorized by a now-nonexistent directory. |
| `Mixed` | Reuse `MixedChunkCleaner` with resident current mapping and durable GCRL decisions; refresh the resident slot only after the decision commits. Preserve copy/commit/replay failure handling. |
| `Dependencies` / `DirectoryRetirementCursor` | Disable the entire directory-authorized dependency retirement path. Its covered relocation logs, decision payloads and raw-copy chunks no longer have a replacement directory authority. |
| `PgcHistory` | Keep separately, anchored by the selected committed **PGC** manifest and exact transitive mark/context page membership. It retires PGC history, not application origins, directory dependencies or relocation decisions. |
| `Complete` | Clear pending GC and report completion only after the remaining post-mark phases finish. Deleting the directory phase must not strand pending admission or declare physical cleanup complete early. |

`RuntimePagedGc` already carries `retirement: GcObjectRetirementCursor`,
`cleaner: MixedChunkCleaner`, `anchor`, `history` and `cleanup_done`. These are
the natural home for a directory-free post-mark phase cursor (logical cleanup,
whole-dead, mixed, PGC history, complete), rather than adding another mapping
publication. Inspect their actual initialization/recovery semantics; field
existence alone does not mean their old execution path is still enabled.

Specific `T/state.rs` rewiring points:

* `advance_paged_gc_cycle` currently stops at completed logical cleanup with the
  comment requiring a replacement directory before retirement. Replace that
  stop with the conservative non-directory post-mark state machine.
* The `cleanup.done && !directory_done` loop removes dead entries from the shared
  runtime map using `next_persistent_directory_candidate`. Preserve resident
  logical cleanup; rename/rework the cursor to mean resident runtime cleanup,
  not durable capture. Removing it without equivalent cleanup can resurrect
  resident entries or make the cleaner see stale current mappings.
* `durable_persistent_gc` must stop constructing/advancing `gc_directory` and
  handle `report.complete`, root-handle recapture and slice limits directly.
* `durable_gc_needs_root_handles`, `start_paged_gc_capture`, `flush_paged_gc`,
  `recover_paged_gc`, `prepare_durable_gc_recovery` and mutation admission need
  consistent completed-mark versus unfinished-maintenance states.
  `recover_paged_gc` currently derives pending state from completion and
  `gc_maintenance_replay`; do not let a completed mark release admission while
  an uncertain relocation still needs replay.
* Remove directory-specific `gc_directory_publication`, `gc_directory_replay`,
  `RuntimeDirectoryReplay` and `PublicationResolution` only after routing
  uncertain copy/relocation recovery through resident committed-record replay.
  `gc_maintenance_replay` still has meaning for a poisoned mixed cleaner.

## What replaces each publication dependency

| Fact previously supplied by a directory checkpoint | Replacement / conservative rule |
| --- | --- |
| Current object -> exact durable source | Reconstruct from original committed application publications plus committed GCRL redirects. Resident table/current runtime metadata hold the result; no periodic map publication. |
| Absence after completed collection | Completed PGC liveness and its birth/application-frontier context, plus validated allocation/block-generation retirement state. Resident absence alone is not a proof. |
| Permission to retire original data after moving a live object | Durable copy -> committed relocation decision -> conditional resident current-source refresh -> release obsolete record/source users -> exact generation-bound physical retirement. Original application LP and all required decision evidence remain retained. |
| Relocation cut permitting removal of old decisions | No replacement in the existing scan path. Keep relocation decision logs/data; do not advance a fabricated cut from PGC completion or newest relocation epoch. |
| Exact current-source membership permitting copy-chunk retirement | Resident current membership alone is insufficient for replay. Preserve the existing non-directory conservative copy-stream retention, including dead/superseded final endpoints. |
| Allocation/directory/version frontiers | Derive committed maxima from retained log envelopes before source/liveness filtering; retain scalar PGC birth frontier. Preserve live-process burned reservations and existing recovery guarantees; do not infer allocation from maximum surviving object. A new durable reservation protocol is not authorized by this change. |
| Selected previous/attempted directory head after uncertain write | Directory head resolution disappears with that write. PGC/relocation publication uncertainty still needs exact discovery; failed-before-commit replay must preserve newer resident version assignments. |

Keep `SourceLeaseRegistry`, physical retiring-span exclusion, unresolved intent
quarantine and parent `gc_state` wrappers on all physical-transition paths.
Generation-checked record cells continue to reject stale handles. Fully resident
slots do not eliminate old record guards/mapping references or make arbitrary
`free`/record discard a physical-retirement proof.

## Existing scan/recovery mechanisms to reuse, not legacy readers

The inspected path below predates the new GCRL2 authority protocol. Reuse its
transaction scanning, identity checks and resident installation mechanics;
replace legacy eligibility/redirect parsing with the gate-approved GCRL2 path.
Do not ship dual GCRL1/GCRL2 dispatch or a GCRL1 fallback. Old DGC/checkpoint
recovery branches likewise become explicit format rejection. Earlier runs and
tests remain historical evidence, not authorization for new integration.

`vm/memory/tmemory/recovery.rs::recover_region_with_options` already has a branch
without an authoritative directory. Its useful chain is:

1. `discover_region`: find application/log storage and selected PGC metadata.
2. `replay_streams_into_index` / `replay_streams_with_sink`:
   `R/relocations.rs::recover_relocations` builds the committed redirect chains
   **before** application publication payload reads.
3. `replay_stream` groups application entries through the final committed LP,
   counts application commits, and calls `RelocationIndex::redirect` on the
   original publication. Keep original origin coordinates in winner reduction.
4. Validate surviving publication bytes, reduce winners, classify roots/layouts/
   memory/object records, then populate the complete resident table. Existing
   `committed_object_winners` and selected/reachable rebuild APIs are available.
5. Validate completed GC live coverage, select by applicable PGC proof or retrace
   when application frontier changed, and restore allocation/version frontiers.

`R/relocations.rs::{insert,redirect,validate_origins}` enforce a contiguous
expected-source chain, equal logical object/version/layout across a physical
move and a matching original committed application LP. `redirect` validates the
final replacement before ordinary source reads; original/intermediate bytes may
already be retired. `RelocationScanCursor::default` requires retained contiguous
decision logs beginning at sequence zero when no checkpoint cut is provided.
Deleting that prefix and then selecting this route will fail recovery.

Important existing behavior: `validate_entry_data_block` returns false for
non-active/sealed storage, wrong kind or generation mismatch, and non-GC entries
can be skipped by `replay_stream`. Do not call this a universal fail-closed
negative lookup. Retired obsolete data may legitimately be skipped, but a
missing live object must still fail completed-live coverage/root validation.
Keep the liveness/dangling-root checks, retained original envelopes and strict
missing-final-relocation error. Do not silently fall back from corrupt committed
authority or drop a needed current record as “collected”.

`store.rs::transaction_open_file_backed_storage_for_test` contains the current
checked-module open implementation. Its non-external branch already calls:
`prepare_durable_gc_recovery`, `committed_object_winners`,
`validate_durable_gc_recovery_winners`,
`ObjectTable::rebuild_from_mapped_recovered_object_winners_selected` or
`rebuild_reachable_from_mapped_recovered_object_winners`, then shared runtime
resident installation. Wire the requested path here and through region-set
recovery; remove eager-via-external-base/lazy/cache experiments rather than
retaining them as the default. A mapped payload can remain source-backed;
“fully resident table” requires all slots/current metadata, not gratuitous copies
of every object payload.

`T/state.rs::recover_gc_maintenance_directory` already has a non-external branch
that scans recovered winners, checks completed liveness and uses
`reconcile_recovered_persistent_object_winner` plus
`install_persistent_object_directory_entry` to refresh current resident sources
while preserving aliases. Reuse/adapt this branch for uncertain relocation;
remove the external-base `RuntimeDirectoryReplay` branch from fresh operation.
Do not replace a resident table wholesale while aliases still refer to it.

## Retention paths that remain valid, and limits

`T/persist/gc_retirement.rs::retire_dead_object_chunks_step` /
`retire_objects_in_region` conservatively retain all physical versions of a live
identity, retain nonobject/mixed records, and explicitly skip `GC_COPY_STREAM`
chunks. The caller must supply complete marked/birth-frontier evidence. This is
the initial whole-dead policy to restore, not the directory source callback.

`T/durable_gc/cleaner.rs::MixedChunkCleaner::step` has the required copy decision
ordering: verify expected resident current source, append/finalize replacement,
`publish_gc_relocation_auto`, conditionally apply the committed relocation,
install the resident record, release obsolete handles, then retire the source.
`T/persist/gc_copy.rs` documents the non-directory limit: copy chunks and
relocation log/data records remain protected, including dead endpoints, because
recovery resolves final locations before applying liveness. Preserve the
copy-stream exclusions in chunk selection/record reading and whole-dead APIs.

`retire_mixed_object_chunk_step` checks records and generation but does not itself
prove that surviving application/replay evidence can be discarded. Supply the
existing retained-origin/decision policy and exact source leases around it.
Current source membership is useful to avoid retiring live resident backing;
it cannot replace replay dependency protection.

`T/persist/gc_retirement.rs::retire_gc_history_step` is anchored to a PGC manifest
and checks surviving log references before freeing GC metadata. Retain the
collector's exact page closure and positional **GC root/frontier** context.
These positional contexts must not be mistaken for a positional object-map
checkpoint simply because both used `ContextBuilder` historically.

In contrast, `T/persist/gc_directory_retirement.rs::retire_directory_dependencies_step`
must not run in directory-free mode. It uses a `CommittedDirectoryCheckpoint`,
covered relocation cut, exact directory/cut membership and directory source
membership to remove logs/decision payloads/raw copies. Neither completed mark
nor a resident map implements that durable authority.

Consequences must be reported plainly: application origin logs, relocation
decisions and conservative copy endpoints can grow with history. Full directory
removal can be correct without solving sustained disk reclamation. Do not claim
a bounded obsolete-storage envelope from this removal. Any future replacement
must prove recovery from surviving committed records and must not quietly
reintroduce a full per-object address snapshot under another name.

## Old formats are rejected, never migrated or downgraded

M2 may already have retired application/relocation prefixes under committed
`GCRS1` authority. Such a file may not contain sufficient committed records to
reconstruct its resident table without that checkpoint. Removing
`directory_replay::discover` and blindly taking the non-directory branch is not
a migration. It can lose objects, reset identity frontiers or fail contiguous
relocation-origin validation.

The decision is settled: reject unsupported old storage/schema versions and
legacy GC records with an explicit unsupported-format error before using them
for recovery, admitting transactions or authorizing retirement. Do not keep a
read-only checkpoint decoder, migration fixture, export/import path or same-file
activation fallback. Do not attempt raw-log recovery from an unsupported file
even when its retained records appear sufficient. Recognize a rejected format
only far enough to report the error; do not reconstruct its authority.

A same-file activation marker cannot restore deleted records and is not an
authorized migration. Unlogged bytes alone never grant committed authority;
unsupported version detection follows the storage/record framing, not arbitrary
magic matching inside object payloads. Current supported PGC/root/context
formats remain necessary evidence; “old” means an unsupported format/schema,
not merely a previous generation of a supported current record.

Corrupt current authority fails as corruption; unsupported old authority fails
as unsupported format. Neither condition permits selecting an older/raw state.
Retained old-format files are negative fixtures for rejection only.

### Mandatory storage-format gate before record decoding

Rejecting GCRL1 or directory manifests alone does not establish the no-backward-
compatibility boundary. A directory-free old file may contain neither record
kind. Inspection confirms `vm/memory/tmemory/durable_log.rs::RegionHeader` has
`magic`, geometry/metadata fields and `storage_incarnation`, but no explicit
format-version field; the current header is 48 bytes and checks use
`REGION_MAGIC` (`0x5452_4547`). Incarnation identifies a storage instance, not
its interpretation/version.

The final scan-native switch must establish a new region magic/schema identity
at creation and require it at every open/validated-view boundary. With no
compatibility requirement, changing the magic is the minimal discriminator;
an explicit schema version is also possible if the parent deliberately changes
the header encoding. Do not accept either old or new magic, infer version from
whether a GCRL2 appears, or rewrite an old header in place as an “upgrade”.

Required exact hooks in `vm/memory/tmemory/block_region.rs`:

| Hook | Requirement |
| --- | --- |
| `region_header_for_num_blocks`, file/DAX `initialize_region_image` and header writes during growth | Emit only the selected new schema. Keep all creation/growth variants consistent; audit `RegionHeader` literal constructors and synthetic fixtures too. |
| File `open_from_mapping` / `validate_region_header`; DAX `load_region_image`, `load_region_image_with_linear_payload` / `validate_region_header` | Reject the old/unknown schema **before** loading/rebuilding allocation state, orphan repair, record recovery, GC publication or any destructive maintenance. Do not modify rejected storage. |
| `BlockRegionBackendView::storage_incarnation` and read-only mapped GC backend `block_meta` | Require the same new schema; a direct recovery/GC view must not bypass the native open gate. Validate the region before interpreting any GC/control record. |
| `file_backed_region_storage_incarnation` | Use the same schema gate during shared-storage identity/discovery, rather than accepting an old header merely because its incarnation/block size look valid. |
| Region-set open/recovery and direct helper entry points | Validate every constituent region consistently; no supported region can import an old region's records through an already-open mapping/helper. |

This is a prerequisite to enabling the GCRL2 publication/replay switch. The
264-byte certificate codec's magic rejection is an additional record-level
check, not a substitute for storage-level rejection. Preserve source generation,
layout/framing and committed-LP validation after the format gate; a new magic
does not itself certify a record or transfer publication eligibility. Existing
runtime/provenance paths stay unenabled for the new protocol until the graph
and composition gate plus integration tests pass.

Add rejection tests for an otherwise well-formed **old-magic, directory-free**
image with no GCRL1 at all, as well as old directory/GCRL1 images. Exercise file,
DAX-supported open and direct backend-view/incarnation helpers; assert failure
precedes record callbacks/repair writes and leaves file bytes unchanged. Cover
unknown magic/schema, new-schema create/reopen, growth, and mixed region sets.
Do not retain successful old-file reopen or migration fixtures.

## Removal inventory outside the phase machine

| Area | Fresh-path changes / retained pieces |
| --- | --- |
| `durable_log.rs::RegionHeader` / `REGION_MAGIC`, block-region creation/open/view validation | Change and consistently enforce the storage-format identity before any GC record decoding or image repair. Old files without legacy GC records must still be rejected. |
| `T/durable_gc/directory.rs`, `directory/radix.rs` | Remove all object-directory builders, root dispatch, runtime base use and old-format readers/migrations. Do not replace with a positional writer. |
| `T/persist/gc_directory.rs` | Disable/remove `begin_directory_checkpoint`, page-store/capture certification, validation and `publish_directory_checkpoint` call graph. `DirectorySourceRef`/source span validation may be retained or relocated as general source-safety helpers, not checkpoint writes. |
| `T/persist/gc_directory_retirement.rs`, `persist_region_set.rs`, `persist.rs` storage trait/adapters | Remove fresh directory retirement/publication plumbing and callbacks; retain general PGC/object/relocation/undo paths. Do not weaken stream ownership or allocator/generation checks while removing match arms. |
| `R/directory_replay.rs`, `R/object_index.rs`, recovered `object_directory`/checkpoint/frontier fields | Remove external durable-base recovery and its old-format readers, not just default dispatch. Keep only generic scan/reducer functionality genuinely needed by the supported scan-native path. |
| Legacy DGC/GCRL1 decoders, old storage/schema dispatch and migration helpers | Remove active readers and success fallbacks; retain minimal explicit rejection. GCRL2 integration requires the new graph/composition gate, not old-format acceptance. |
| `T/region_runtime.rs` external base, rebase/drain, resident entries/version reservations | Remove external base/eviction integration; preserve resident current source/version authority and process-local burned reservations. Do not delete `directory_version` semantics merely because durable directory publication is removed. |
| `T/object_table.rs` refresh/external initialization/loading/reconcile | Fully install selected committed winners at reopen. Preserve resident source refresh on cross-store update/relocation, aliases/type bindings and record cell generation checks. No demand cache or eviction on ordinary misses. |
| PGC reports/config and measurements | Remove checkpoint-only builder minimum reservation and directory write/reuse claims, or keep deprecated counters explicitly zero for fresh mode. Keep mark/context I/O counted. Assert no new DGL2/DGI2/DGI3, tagged Directory/DirectoryCuts context pages or `GCRS1` publications. |
| Reserved stream `GC_DIRECTORY_STREAM` and format discriminators | Never repurpose the numeric stream or old magics as application data. Discovery must reject unsupported old authority explicitly; no backward reader remains. |

## Tests to preserve and retarget

| Existing test location/name | Required disposition |
| --- | --- |
| `T/persist/gc_copy/tests.rs::gc_copy_backend_relocation_replays_after_source_retired_and_reused` | Retarget the physical retire/reuse and unchanged-frontier oracle to GCRL2. Do not keep a successful GCRL1-reader fixture to preserve this test. GCRL2 must also recover when an independently replaced original LP is gone. |
| `R/paged_tests.rs::relocation_chain_recovers_before_reading_retired_original_or_intermediate`, `relocation_rejects_stale_expected_source_and_keeps_duplicate_policy`, `relocation_missing_final_destination_is_corruption_not_dead`, `redirected_destinations_do_not_hide_distinct_publication_origins` | Preserve semantic oracles in current-format tests: redirect/eligibility before source read, canonical origin, strict reachable missing endpoint and ordinary duplicate-origin distinction. Replace old-format success fixtures with GCRL2 cases or rejection cases. |
| `R/paged_tests.rs::production_recovery_spills_history_and_returns_only_current_winners`, bounded committed-scan tests | Reuse scan/reducer semantics. Fully resident winner/table output is now intentional; bounded historical scan steps can remain useful without a slot-cache claim. |
| `R/paged_tests.rs` `pgc_latest_manifest_*`, `pgc_torn_latest_committed_manifest_fails_closed`, `pgc_latest_after_retired_log_prefix_keeps_shared_page_address`, `pgc_duplicate_manifest_identity_conflict_rejected` | Preserve PGC publication/retirement correctness and exact shared GC pages; these are not radix directory tests. |
| `T/durable_gc_integration_tests.rs::durable_gc_public_batches_slices_and_blocks_mutation_until_complete`, `...resumes_partial_array_after_reopen`, `...completed_checkpoint_preserves_later_publications`, `...repeated_process_exit_resumes_committed_batches` | Preserve completed/unfinished PGC, admission and changed-frontier behavior, with no directory phase required for progress. Rename ambiguous “checkpoint” labels only when they mean object mapping rather than PGC proof. |
| Public mixed chunk tests `...evacuates_mixed_chunk_preserving_alias_and_reopen`, `...recovers_uncertain_relocation_without_changing_aliases`, `...retries_unpublished_copy_without_changing_aliases` | Require the same physical retire/reuse and alias/version behavior with a resident scan rebuild and zero directory publications. |
| Public detached-host-alias/shared-store/budget/capture tests; source-lease and record-cell tests | Preserve roots, exclusive admission, stale handle/generation rejection and exact lease/quarantine behavior. No new read facade is required. |
| Public `...empty_directory_reopen_preserves_allocation_frontier`, `...preserves_sparse_identity_frontier_after_reopen` | Retarget to empty/sparse resident rebuild. Derive frontier from retained committed envelopes and PGC scalar evidence, never max live ID. |
| Public `...reuses_unchanged_directory_pages` and directory-specific lost-ack/rebase tests | Replace fresh-path write-reuse expectations with **zero mapping writes on every collection**, including changed objects; remove obsolete directory publication fault hooks. Keep analogous PGC/relocation uncertain-outcome and resident-version preservation oracles. |
| `T/persist/gc_directory/tests.rs` physical orphan/v1-migration/two-move tests; directory cases in `R/paged_tests.rs` | Remove migration/old-reader success tests. Replace with explicit unsupported-old-format rejection fixtures, and port useful physical safety scenarios to GCRL2 scan-native tests. Their directory-authorized retirement is not evidence for the new protocol. |

New decisive cases: create/reopen a fresh file with no committed directory
manifest; collect unchanged/hot-update/delete/empty heaps repeatedly while tracing
zero mapping/cut/manifest bytes; physically retire/reuse an original object chunk
and recover through retained relocation decisions; lose a relocation commit ack
and preserve resident aliases/versions; change application frontier after PGC
completion and retrace safely; corrupt a required final endpoint; present an old
checkpoint-dependent or GCRL1/legacy file and require explicit rejection without
any migration, older-authority selection or raw-log fallback.

Run both default and MVCC qualification after the parent completes the coherent
removal. Record actual log/copy retention growth and accepted resident-memory
costs. Formal cases tied to directory-cut retirement no longer justify that
operation; check the revised post-mark/recovery/retirement transitions before
enabling any replacement authority. This sidecar reports no newly executed tests
and authorizes no code changes beyond the user's existing parent work.
