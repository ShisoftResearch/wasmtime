# Stage 1: reuse a read-only native capture observation

Status: model GO for the protocol below, before runtime edits. Source integration still requires tests and review. Baseline HEAD 3b62ba9327, production GC baseline 8795. The Optane timing run remains immutable.

## Problem and selected change

`FinalControlCapture::step` currently performs linear reconciliation, metadata capture, nonobject projection, and publication encoding in one unit. `ReconciledLinearCapture::validate` hashes the entire log metadata on every call. There are four post-observation validation calls in the normal path: after reconciliation, before/after nonobject projection, and at publication completion. Each invokes `metadata_stamp`, which scans physical inventory, every block descriptor, every log entry, and data headers.

One exact native `CaptureBarrier` already excludes application/native append aliases, binds the runtime storage execution owner, physical backing, incarnation, geometry and append-policy revision, and remains owned throughout the finalization attempt. Reuse evidence within that barrier's **read-only phase**. This removes repeated full-content hashing; it does not skip CRC, origin conflict, endpoint, layout, linear rollback, or selected-control validation in the initial semantic observation.

## Smallest implementation API

Add an opaque process-local `CaptureReadObservation` beside `CaptureBarrier` in `block_region/append_policy/capture.rs`. Fields private: strong identity of the actual capture (`Arc<CaptureIdentity>`); explicit per-participant facts only if needed beyond the barrier's existing private participants. Do not expose a constructor from IDs, revision numbers, digests, or decoded records.

- `CaptureBarrier::read_observation(&GcPageReader) -> Result<CaptureReadObservation>` calls `validate_reader`, requires `!identity.preparing` and no registered control plan, and captures exact identity.
- `CaptureReadObservation::validate(&CaptureBarrier, &GcPageReader) -> Result<()>` requires identity pointer equality, the same read-only conditions, and `barrier.validate_reader(reader)`.
- `ReconciledLinearCapture` stores this observation in place of the full metadata digest. Mint before reconciliation; revalidate after it and in every existing proof-validation call. Continue storing exact application endpoints, linear pins, rollback byte count, and execution-owner checks (either existing explicit checks or the audited equivalent in `validate_reader`).
- Observation is process-local and never serialized. After crash, recover the existing C/PGC authority; no old token survives.
- Consume/drop read-only evidence before control reservation/publication. Registration alone may conservatively invalidate it even before writes. A refused reservation may retain a read-only barrier only if no plan was registered and no native writes began; otherwise restart/recovery through existing rules.

Existing `CaptureIdentity::preparing` supplies the needed monotonic write invalidation. `CaptureAccess::begin_preparation` sets it **before** either backend calls `write_bytes`, including failed/uncertain writes. Never clear it to permit reuse. A fresh token may not be minted after it becomes true. A control reservation/retry/installation is a separate authority phase, with its existing typed checks.

Validation is independent of log length. The current nested `validate_reader`/`validate_view` implementation can perform O(number of cohort regions squared) checks. Leave that unrelated small-cohort optimization alone; do not call it O(1) across arbitrary region counts.

## Write-scope audit and required tests

`CaptureBarrier::validate` checks the live GC permit/session, execution-owner authority, coordinator revision and scope, `native.active == 0`, and exact `Arc` capture ownership. `validate_reader` additionally checks actual backing key, incarnation, block size and geometry per region.

Normal application/direct append paths acquire native admission and are excluded while this capture owns the backing. Both file and DAX `write_for_capture` call `begin_preparation` before the first byte effect. Production call sites are reservation initialization, record append, retry and stabilization paths; all invalidate the read phase. The existing tests can call scoped capture writes directly: these must also invalidate. Flush/fence alone do not alter logical metadata. Linear reconciliation writes the separate linear-memory backing; retain its original pin/preflight/fencing protocol, and ensure its backing cannot alias the observed log.

Tests required before source GO:

1. Genuine linear undo rollback and no-undo capture, real nonobject projection and full control publication still pass.
2. Token rejects another actual backing, execution owner/session, incarnation/revision and geometry. Keep rejection assertions behavioral; do not preserve an obsolete digest error string.
3. Token from capture A rejects a fresh capture B on the same unchanged storage; same revision is insufficient.
4. Scoped native write invalidates the old token and prevents minting a new one. Test failed write after `begin_preparation` too. Cover file/DAX shared invalidation logic.
5. Registered/reserved/pending capture refuses read-only reuse; uncertain publication keeps exclusion and existing recovery semantics.
6. Existing corruption/conflict tests retain checks at initial observation. Do not replace initial semantic scan with trust in RAM or an unchecked caller payload.
7. Audit raw write, resize, reformat, native aliases, direct records, control installation and recovery operations against the native exclusion gate. Model `UntrackedNativeWrite` deliberately fails: any discovered bypass is a blocker, not a reason to accept its stale result.

## Ownership boundaries for independent implementation

Worker A: `block_region/append_policy/capture.rs` plus directly associated append-policy tests and export; `transaction/persist/control_linear.rs` plus its tests. This is the first independent patch. No F-closing files.

Worker B, after parent assigns: `state/control_capture/finalization.rs`, `metadata.rs`, and `recovery/control/capture_nonobjects.rs` for phase separation and sharing existing inventories/semantic observations. Avoid duplicate raw scans, but never replace endpoint equality or all-version conflict validation. Coordinate any change to `ReconciledLinearCapture` API with worker A. Adding phases alone is not permission to count a whole scan as a bounded unit.

Parent owns integration, final publication/recovery tests, feature matrix, measurements and commits. No worker runs remote timing while baseline is active.

## Evidence and limits

`CaptureObservation.tla`, frozen in `evidence-v1/inputs`, checks read-only reuse, exact owner/backing/revision/session/exclusion, consuming evidence before native writes, and durable seal before reclamation. Safe configurations, intentional faults and positive reachability witnesses are listed in `checks.json`. All 14 capture-observation outcomes matched in the first run (28 outcomes total with Stage 2).

GO licenses this protocol under the audited native write-exclusion contract. It does not prove Rust memory safety, CRC algorithms, linear reconciliation correctness, storage power-fail behavior or latency. It does not authorize token reuse after native writes or across reopened capture sessions. Hardware measurements must establish benefit; removing four hashes still leaves full recovery, selected-control semantic reads, endpoint scans and encoding to optimize.
