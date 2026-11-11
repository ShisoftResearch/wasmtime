# Same-barrier final capture: narrow model and source review

Scope: cache-only experiment. No project/native edits. Existing archive and binaries remain unchanged.

Actual TLC: evidence-v1/report.json matched all 18 expected outcomes, frozen inputs unchanged. Seven safe cases (269 distinct states summed), five deliberate fault counterexamples, six positive witnesses. Model SHA c9e7e667f2cc4999d8c62e6c65dcae53098b4f1feaa54e68991decff95bcb72b. Exact commands, tool hash, inputs, and complete compressed logs are in evidence-v1. The harness's git_head is empty because this experiment is outside a repository; it is not a native source attestation.

## Observed cost

Final probe offset Retained peak 833.599ms contains 833.573ms synchronous final capture and zero encoded records. Parallel peak 511.814ms contains 511.787ms synchronous final capture and zero encoded records. This narrows the phase to reconciliation or MetadataSnapshot::read, not publication encoding. Parent is obtaining a native profile to distinguish them. No O(N^2) claim is established.

## Exact remaining chains

- state/control_capture/finalization.rs::FinalControlCapture::step first invokes persist/control_linear.rs::reconcile_linear_for_capture. That reads selected C, scans all physical inventories, observes each application endpoint, then calls recover_region_snapshot before testing has_linear.
- File-backed recovery reaches block_region.rs::recover_file_backed_region_snapshot_with_options -> recovery.rs::recover_region_with_options/recover_region_inner. Both selected-C and unselected paths reconstruct object/nonobject/undo metadata. Selected recovery also calls SelectedCopyMetadata::read. These are full recovery operations even when the workload has no linear memory.
- The next finalization call invokes MetadataSnapshot::read: selected C again, physical inventories again, endpoint observations again.
- Publication invokes CapturedNonobjects::read_reconciled: selected C again, inventory/endpoint work, NonobjectMetadata scan/join/materialize/project. Its exact endpoint validation must remain, but an already authenticated endpoint can be reused under an identical observation.
- Table peak approximately 46ms is prepare_control_retirement, whose synchronous setup reads selected C, ProtectedUncoveredLps, and all resident directory entries.

## Reuse boundary

ControlSelection already owns Arc<ValidatedControlBundle> and Arc<PhysicalInventory> vectors. A private fresh final-capture observation can carry these, authenticated endpoints, and fully validated typed facts. Each consumer must validate CaptureReadObservation against the same barrier and reader before use. Reservation permanently ends this read-only phase. Linear rollback effects still require the existing real write-lock/backing/owner/pin/fence path before plan assembly.

Earlier F output is not this observation. ReadyClosing retains ControlSelection in CaptureOwners, but subsequent F union/view/frontier/seal writes, whole-dead retirement, and copy preparation change native state before the final capture barrier. F NonobjectValidationCursor::finish and UndoValidationCursor::finish both return unit; they do not return reusable projected facts or authenticated rollback payloads. In particular UndoValidationCursor explicitly does not authenticate/copy rollback payloads. Treating these gates as a complete RecoveredRegion or empty rollback result would weaken correctness.

## Narrow model GO, not implementation GO

FinalObservation.tla licenses sharing completed initial validation and immutable facts across the three final consumers. All five abstract validation classes must finish before facts are exposed. Existing CaptureObservation supplies the finer owner/backing/session/revision assumptions; this model adds fact completeness and undo-before-plan composition. Source changes must preserve existing semantic validations and their ordering; this model has one injected bad class per run, so it is not a complete multiple-error precedence proof.

Faults demonstrate rejection of stale reuse, partial fact exposure, omitted object validation, skipped undo reconciliation, and reuse after reservation. Crash loses process-local facts; only durable seal authorizes retirement.

No admission change, F meaning change, new persistent format, global cache, directory, or worker is proposed. Initial full validation remains an abstract action: this model does not establish native cursor budgets or latency. Replacing full recovery with a narrower linear projection needs a separate source proof for every omitted gate; it is not covered merely by this reuse model. Profile evidence must select whether immediate scan fusion is sufficient or a cooperative cursor is also required.
