# Stage 2: cooperative F capture and bounded final-control preparation

Status: protocol model GO before semantic runtime edits; native source GO requires each concrete scanner to honor the unit contract below. Stage 1 is independent and can land first. No durable record format changes are needed.

## Selection

Use owned synchronous cursors, advanced by the calling host thread. There is no added background worker and no wall-clock sleep. A call with `max_slices=Some(1)` consumes one configured unit. `None` drains the same helper to completion, including the reference collector. A fallback after two invalidations closes transaction admission, but **continues the same bounded cursor**. It never invokes a monolithic recovery helper or expands its per-call work budget.

The two costs are distinct:

- Maximum GC API call: reduce through bounded scans/reduction/materialization/encoding.
- Aggregate transaction-unavailable window: reduce through Stage 1 scan reuse/fusion and preserve private F admission. Merely returning repeatedly while admission is closed does not solve this metric.

## Native interface and independent scopes

The first low-level primitive is an owned `RecoverySnapshotCursor` (or equivalently a narrower `RetainedSnapshotCursor`) in transaction storage recovery, with this contract:

```rust
fn begin(reader: GcPageReader, inputs: Vec<ControlRegionRecoveryInput>) -> Result<Self>;
fn step(&mut self, budget: ReadBudget) -> Result<SnapshotProgress>;
// Progress reports actual metadata work and payload bytes consumed.
// More means no complete authority/result is exposed.
// Complete owns either RecoveredRegion, or the exact smaller F output below.
```

Preferred smaller F output if constructing every recovery field would force needless work: `CapturedRetainedSnapshot { inventory, cut, application_frontier, forgotten_application_commits, layouts, mapped_source }`. All fields are privately constructed from the complete semantic scan, never caller-provided IDs. It must be sufficient for existing F capture without rereading the same input through `recover_region_snapshot`, `current_inventory`, or `capture_current_snapshot`.

Worker B owns the new cursor under `vm/memory/tmemory/recovery/`, its narrowly required helper extractions/tests and exports. Parent owns `transaction/state/retained_closing.rs`, its tests, trait/storage dispatch, and integration into control finalization. Stage 1 worker owns `append_policy/capture.rs` and `persist/control_linear.rs`; coordinate any use of its observation rather than editing those files concurrently.

Reader ownership is an `Arc`-backed `GcPageReader`/mapped source, never a retained borrowed backend view, mutex guard or `Store` reference. Each step reacquires a view for only the bounded work. Reader ownership alone does not pin physical generations: the surrounding retained GC/source-retirement protocol remains mandatory.

## Actual cursor phases

1. Establish cohort identity and collect layouts with explicit accounting. No source scan in `begin`.
2. Discover/validate physical descriptors incrementally. Extract `PhysicalInventory::scan` loop into a cursor; preserve extent/generation/sequence/overlap checks and all stream kinds. If validating an extent loops over its blocks, charge those blocks individually. No full sort hidden at completion; ordered insertion or a budgeted merge is required.
3. Select and validate actual C authority, including publisher-zero/cohort rules and exact replay plans. Existing `ControlSealCursor` is step-based. Existing `ValidatedControlBundle::read_selected` is monolithic: extract its loop stages or visibly account that remaining gap. An opaque already-validated bundle can be reused only inside the exact write-free captured observation that minted it, never across arbitrary application/GC changes.
4. Scan committed stream metadata with existing `CommittedStreamCursor::step(view,index,work,callback)`. Its operations include block transitions and begin/commit events. Persist the cursor between calls; do not wrap `while More` in one GC step. Preserve provisional-tail rules. The callback itself must be bounded: no payload-sized materialization, whole-history clone, or unbounded join in it.
5. Incrementally join **every object ID/version**, canonical ordinary origins, carried origins and relocation certificates before selecting latest versions. A newer version must not hide an older equal-version conflict. Reuse `ObjectCandidate` validation/join semantics. Keep the required all-version RAM maps; no new persistent directory, cap, spill log or cache policy.
6. Build current inventory/version map and E delta with cursors, once per candidate/selected object. `RecoveredObjectMetadata::groups`, `retained_selected`, `current_inventory`, and `changed_versions` currently loop over complete maps; these must not be called wholesale at a new phase boundary and counted as one bounded operation. Transfer ownership of finished maps rather than cloning them.
7. Construct retained stream cut from the same committed suffix observations and same C baseline. Reuse the fresh nonobject/stream observations as `capture_current_snapshot` does. Encode large cut/frontier/layout data in slices or stream into existing page builders. No stale selected bundle and no second full scan for a cut.
8. Return the complete private result. No shared directory installation, durable F write, retirement or application-visible mutation is allowed before this completion and current-stamp handoff.

If the smaller F output avoids unrelated linear-body work, that is valid only because linear reconciliation remains mandatory before final C capture/retirement. Do not fabricate an empty undo result for a `RecoveredRegion` that claims complete recovery. A distinct result type avoids that mistake.

## F wrapper and admission

Add a capture/preparation state before `RetainedClosing` becomes ready. It owns the cursor, the stamp, and retry count. Preserve existing E marks while restarting F.

Under real GC admission, capture `PreparationStamp` (runtime identity, local log publication instance/revision, full cohort authority). `gc_preparation_authority` currently requires exactly one attached store and no active user commit; this is essential for the local publication revision to cover commits. Do not generalize this stamp to multi-store execution without a shared mutation revision.

Before **every** cursor step, compare the stamp. On mismatch discard private cursor/output before dereferencing a saved physical cursor. Restart from current metadata. Also validate at exclusive handoff; if a mutation happened after the last slice, discard and retry. Revalidate after a step if implementation allows any concurrent writer during that step; the current exclusive per-call admission prevents one.

For the first attempts, return with admission open after each private slice. On two invalidations, retain exclusion between calls and restart the same cursor. Work/byte budgets remain unchanged. Once complete and current, collect current host/volatile roots, preserve existing root-membership checks, then execute existing F installation and seal stages. There is no admission gap between validation and first shared effect. Partial capture is process-local and lost on crash; recovery follows the existing durable E/F protocol and starts a new private scan. An unfinished private cursor cannot authorize omission or reclamation.

The existing no-transaction/full-reference paths drain this exact cursor synchronously. They do not create workers or intentionally yield. Native errors stop before exposing a partial result; restart a poisoned cursor, never continue after its error.

## Final control cursor

Parent's immediate split of `FinalControlCapture::step` into reconciliation, metadata snapshot and encoding return points is model-compatible under the retained read-only barrier. It is a useful attribution/control-flow patch, **not** a bounded-unit claim.

Then consume the shared captured inventory/selected authority in endpoint observation, linear metadata recovery and nonobject reduction, instead of each subconsumer discovering storage again. Each consumer's semantic validation remains mandatory. Keep one snapshot proof tied to the same read-only capture token. Final C carries all required proof and seals before retirement exactly as today.

Control native writes start only after the complete plan exists. At reservation, invalidate/consume read-only observations. Existing reservation/publication/retry/installation proofs remain authoritative. Resume on uncertainty from the corresponding owned native ticket; do not reopen application admission or reenter a stale observation.

## Required correctness and performance checks

- Same snapshot/result as existing synchronous recovery across budgets 1, small and unbounded; first/no C, selected C, multi-region, ordinary/copy/moving records, offset/table, MVCC/no-MVCC.
- Conflicts in obsolete versions and across regions, malformed CRC/framing/extent, missing selected source, provisional suffix and loose undo keep original failure rules.
- Commit between every pair of F slices (including direct-offset full-inventory republish), root change immediately before handoff, source/authority change and crash at each phase. Stale cursor is discarded before its next physical access.
- Force two invalidations: assert fallback still performs at most the same work and bytes per call, admission closed until completion. No internal draining loop or fullscan fallback.
- Known huge single records/cuts: every CRC/body/cut encoding path must be byte-sliced, otherwise report residual maximum atomic work honestly.
- Exact graph integrity/reopen/recovery after all three collectors. No source or on-disk-format compatibility branch.
- Matched Optane trials: API max/p50/p99, sum API, longest and total closed host windows, total GC/application/recovery time, and per-phase counters. Separate improved call length from aggregate admission latency.

## Proof scope

`SlicedCut.tla` checks the phase protocol with budgets 1/2/3, application publications and cohort changes between units, exact-stamp handoff, source pin, crash/restart, two-retry closed fallback and durable seal before reclamation. All 14 outcomes matched in `evidence-v1`: three safe exhaustive runs, seven expected fault traces and four completion/overlap/fallback/crash witnesses.

The model's `Scan` action is an abstract bounded primitive. It does not prove that a Rust helper called by that action is bounded. The source audit must close every hidden bulk operation listed above. The model proves safety and reachable progress in finite schedules; it does not promise starvation-free open preparation under endless commits, nor real-time OS/filesystem latency bounds.
