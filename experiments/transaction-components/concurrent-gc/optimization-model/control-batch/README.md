# Iteration 4: bounded control preparation batches

**Disposition: trial recorded and reverted.** The parent reports that focused
native tests passed, but final-pause improvement was inconsistent. The two
scoped cache changes remain kept. The design below records the checked
control-batching experiment; it is not a recommendation to reinstate it.
Do not use `copied_objects == 0` as a no-write/no-fence test.
All 40 final TLC checks matched; see [RESULTS.md](RESULTS.md). No runtime code
was changed. This design extends the existing exclusive preparation loop,
not admission or durability protocols.

## Small implementation contract

Add one private, default-false field, `CopyPreparationProgress::can_batch_next`.
Set it true only after the existing step and final exclusion validation both
succeed, and only if the **input and output phase are the same one of
`Validate`, `Verify`, or `Check`**. The early pending-publication return must
leave it false. All other transitions, including moving-source reuse, return
false. No public cursor, config, report, trait, durable format, or algorithm
selection changes are needed.

This implements a stricter interpretation of "stop before a new phase": the
step may transition to another `CopyPhase`, but the batch cannot execute that
new phase. It also stops before `FinalControlCapture::step`. The existing
ready handoff into `FinalControlCapture::from_prepared` may still happen once,
after batching ends, under its unchanged no-gap transfer rules.

A caller loop should:

1. Set `remaining` to the existing validated slice byte budget and an explicit
   positive transition cap, e.g. the existing `slice_work` bound (possibly
   further capped internally). Count **attempts**, including zero-byte steps.
2. Before each call require `remaining >= 56` and attempts below the cap.
   Pass the actual remainder to the unchanged `step`; it already clamps bulk
   increments to `MAX_GC_COPY_INCREMENT` (4096). Never round a sub-56 remainder
   back up to 56. A zero-byte phase still obeys this entry precondition.
3. After each `Ok(progress)`, apply its report deltas immediately and exactly
   once, then subtract `progress.bytes` with checked arithmetic. Keep the
   existing progress validation. Stop on ready, a false continuation flag,
   insufficient remaining bytes, or the transition cap.
4. On `Err`, return immediately with prior successful counter increments
   intact. Do not retry this preparation or undo earlier installed mappings.
   Preserve native exclusion and use the existing maintenance-replay path.
5. Count one successful outer host slice/batch at the existing outer
   `report.slices += 1`, not one per inner transition. On an error, do not add
   a successful slice. `max_slices` continues to limit outer slices; the inner
   transition cap makes the extra zero-byte work explicit and bounded.

The public deltas remain `copied_objects`, `copied_bytes`, and
`reused_copy_certificates`. The model additionally preserves exact internal
`bytes` and `metadata_entries` sums. Those internal counts do not justify
silently charging unrelated public report fields. In particular, bulk copy
increment bytes and complete relocated-record `copied_bytes` are different
counters; do not substitute one for the other. Do not fold all progress into a
local aggregate and publish it only on successful batch return: a later error
would lose the successful prefix's report updates.

Bytes here mean the existing **reported step byte charge**, not total storage
I/O. Fixed metadata reads/writes, allocation and fences are not all charged by
that field. There is no promised wall-clock bound or hard total-I/O budget.
On an error no progress result exists; counts describe acknowledged successful
transitions, not guessed work or physical bytes from an uncertain operation.

## Why the flag is sufficient in this narrow scope

The pending-group drain test runs before the phase match and can publish while
leaving `CopyPhase` unchanged. It drains on full group, scope change, or entry
to `Reuse`, `Check`, or `Ready`. It must return `can_batch_next = false` even
when the old phase is `Check`.

A successful same-phase Validate/Verify/Check transition neither stages a new
copy nor changes the pending group. Under the unchanged exclusive preparation
there is no concurrent actor that can make a drain newly necessary before the
next same-phase transition. Thus a private continuation flag is sufficient;
the caller need not expose or duplicate `pending.is_full`, `needs_flush_for`,
or the phase enum. This implication is an implementation obligation, not a
new public identity/admission assumption.

Unknown/new phases default to false. If broader batching is later desired,
expose a private *next-transition* classification, including pending drain,
raw allocation, raw write, raw finish, and certificate publication. A boolean
set merely by `copied_objects > 0` or phase equality is insufficient.

## Hidden durable work verified in source

Paths below are relative to the worktree root; exact read-source hashes are
in [source-snapshot.json](source-snapshot.json).

| Transition | Event not captured by copied-object count | Safe batch policy |
|---|---|---|
| Allocate, object-table mode | `begin_gc_object_copy` reserves a raw extent; allocation fences framing/identity, and reused tails flush/fence their header | Singleton |
| Copy | `gc_write_copy_extent` writes, flushes and fences **each increment**, before advancing its token | Singleton even when it stays in Copy |
| Finish | `gc_finish_copy_extent` writes the chunk tail header, flushes and fences, consuming the reservation | Singleton |
| Pending group drain, before phase match | One certificate wrapper/final-LP transaction; then resident installation, potentially failing after durability | Singleton; false continuation even if phase unchanged |
| Publish phase body | Stages a pending certificate in RAM; it does not itself commit that group | Singleton; phase changes to Select |
| Reuse / in-place Allocate | RAM certificate/directory updates; no new standalone copy LP; in-place witness waits for main seal | Singleton |
| Validate / Verify / Check, same-phase continuation | Source/readback/check reads and progress, no new durable copy event in the inspected code | Repeat within both budgets |

Source anchors:

- `state/control_capture.rs`: `step`, early pending drain, and all phase arms.
- `copy_batch.rs`: `GcCopyBatch::publish` commits before installing each member.
- `persist/gc_copy.rs`: `begin_in_region`, `copy_in_region`, `finish_in_region`.
- `vm/memory/tmemory/block_region/gc_copy.rs`: `gc_reserve_copy_extent`,
  `gc_write_copy_extent`, `gc_finish_copy_extent` and their flush/fence calls.
- `persist/gc_copy/publisher.rs`: `publish_gc_copy_group`.
- `state.rs`: Preparing report additions, ready handoff, and outer slice count.

A publication can commit all certificates, install zero/one/all residents,
and then return an error or lose acknowledgment. `copied_objects` is only
returned after successful group processing and later validation. Even the
phase need not always remain `Poisoned` on error: entry validation can fail
before replacement, or final validation can fail after phase restoration.
The **caller must stop on every error**, not infer retry safety from a phase
or zero counters. Neither copied certificates nor Ready authorize source
retirement or admission reopening; final control publication/installation is
unchanged and outside this batch.

## What TLC checked

[ControlBatch.tla](ControlBatch.tla) executes existing abstract transitions in
order and groups their acknowledgments into host batches. Its independent
oracle sums each acknowledged tape entry and compares all five progress
counters. It checks ordered prefix, byte/transition limits, same phase, no
continuation across phase changes, singleton write/publication boundaries,
closed admission, exact slice accounting, raw-effect and certificate prefixes,
and stopping after error. A certificate commit on error is separate from
acknowledgment and can have an installed prefix of 0, 1, or 2 objects.

Faults detect missing counters, rollback of earlier counts, fabricated counts
on committed-but-unacknowledged publication, per-transition slice counting,
phase crossing, copied-object-only boundary detection, byte/count overrun,
reopening admission, and blind retry. Witnesses reach a multi-transition
batch, zero-byte count exhaustion, byte exhaustion, phase/publication/hidden
fence boundaries, failure after progress, raw effects before error, committed
ack loss, partial installation, and Ready.

The fixtures are a 17-transition object-copy path (two-member group drain),
an 8-transition reuse path, and a 7-transition in-place path. They deliberately
include zero-byte transitions and same-phase fences. The budget matrix checks
byte targets 2..6 and transition caps 1, 2, 4, plus the principal (5,3) cases;
minimum byte input 2 abstracts native 56, and bulk outputs 0..2 abstract
bounded native increments. See each config for exact constants. A failure is
injected at any enabled transition; Failed is terminal and replay is not
modeled. Errors may leave raw effects or committed certificates unacknowledged.

This is finite schedule/prefix checking over representative tapes, **not a
proof of arbitrary native state-machine paths or sizes**. No state constraints
truncate the explored spaces; terminal deadlocks are intentional. No liveness,
CRC/page decoding, physical flush atomicity, allocator correctness, source
pin lifetime, Rust integer overflow, native counter overflow, moving-offset
recovery, error replay correctness, or final control installation is proved.
The state-machine implementation and replay protocol supply those assumptions.
The model does not claim speculative raw bytes grant authority or disappear
on error. It does not execute real I/O or measure speed.

## Expected value and native acceptance

The gain should come mainly from repeated Check iterations and from source/
readback steps that leave both byte and transition budget. Small objects
that immediately change phase still take separate calls. A full 4096-byte
increment at a 4096-byte slice has no byte headroom for another. Allocation,
copy, finish, and publication fences are deliberately not coalesced. Measure
preparation-only host calls, longest call, total reclaim time, phase counts,
returned byte charges and actual flush/fence counters; do not promise the
remaining reclaim cost will disappear.

Before landing runtime changes, compare one-step and batched executions on
all report deltas; test remainder 55/56, zero-byte progress, ready transfer,
full/scope-changing pending drains, raw-copy failures, acknowledged publication,
post-commit errors after 0/1/all installations, and poisoned/validation failures.
Verify admission stays closed and existing replay reconciles durable evidence.
Keep finalization/install/retirement outside this optimization and retain the
existing collector/addressing/feature tests. No runtime tests were run by this
model-only task.
