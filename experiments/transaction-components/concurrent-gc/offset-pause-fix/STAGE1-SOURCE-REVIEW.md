# Stage 1 source review

Verdict: **source GO for native qualification**, not a test or performance result. Reviewed after the 28 model outcomes were frozen and before native test execution by this lane.

Reviewed change:

- `CaptureReadObservation` is opaque, owns the exact capture identity Arc, and rejects another capture before validating the actual reader.
- Mint and reuse require both `preparing == false` and no registered control plan. `CaptureAccess::begin_preparation` irreversibly sets preparing before File/DAX writes, including injected failures before/after their byte effect. No new bypass write path was introduced.
- Barrier validation retains execution-owner, exact native ownership, revision/scope and physical reader backing/incarnation/geometry checks. The execution-owner Arc is immutable in TransactionRegionRuntime's shared inner state (`region_runtime.rs`, field and constructor/accessor); it cannot silently change while the same capture identity remains valid.
- Linear proof retains exact endpoint checks, real recovered-state/undo reconciliation, actual backing-key exclusion and linear pins. Only repeated full metadata hashing and its redundant stored digest/revision fields were removed. Initial selected authority, physical inventory, recovery semantic/CRC/canonical validation remain.
- Linear-memory mappings cannot alias observed log backings: actual storage keys and owner-backed pins are checked before rollback writes. New tests cover both same pathname and hard link with no attempted log write/flush/fence.
- FinalControlCapture now returns independently after reconciliation and metadata snapshot, retaining the same exact barrier. Encoding still runs before reservation, and rollback bytes are charged when reconciliation actually completes. This introduces no intervening writer/admission opportunity. It is not yet a bounded-scan implementation.

New focused tests cover actual alias readers, copied backing rejection, fresh capture on unchanged backing, coordinator revision/geometry rejection, same-byte writes, before/after mapping-write faults, DAX adapter invalidation, control-plan registration before any write, endpoint mismatch, and linear/log alias refusal. Existing linear recovery/fault tests remain in place. DAX adapter test uses a research mapping and does not claim hardware persistence qualification.

Integration consideration: after successful reservation, the read observation is deliberately invalid. No path may return to `publication`/nonobject projection with that proof. Existing `reservation.is_none()` state branching enforces this; on space refusal before registration/write, preserving the proof is valid. Pending/quarantined states reject observation reuse. Retaining the unused proof struct during publication is not authority to reread; dropping it after successful reservation can release redundant RAM/pins once their native protocol permits that release.

Reviewed source hashes:

- capture.rs: `03615fdfc9d004abf2bafaa74650cf4b5505c1763cda139bf5b948fa9294c57f`
- control_linear.rs: `4af53450ad0eaed015457cccfb90cece35b87df6a4221cb02b9028653fff6475`

Parent must run focused native tests, full publication/recovery regressions, feature combinations, and matched before/after Optane measurements. No native builds/tests, remote execution, runtime edits or commits were performed by this review lane.
