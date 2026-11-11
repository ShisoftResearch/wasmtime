# Retirement authority and synchronous inventory reuse

**GO for reusing `selected.inventory(scope)` inside the same synchronous
`prepare_control_retirement` call.** Keep the per-poll semantic reread unchanged.
The exact two-line adapter and its read-only source proof are in
[SAME-CALL-INVENTORY.md](SAME-CALL-INVENTORY.md).

**NO for a drop-in seal-only or no-scan substitution justified solely by the
existing `PreparationExclusion`. Conditional GO for reusing the initial
retirement proof during a continuously held, retirement-only interval.**
The generic bound primary can currently perform raw/header writes which do not
change the append-policy revision. A local capability guarantee therefore needs
a retirement-only primary grant; that grant does not exist in the inspected
runtime. The model assumes this restriction rather than proving its enforcement.

The frozen TLC matrix matched **56/56 expectations**: seven exhaustive safe
runs, 32 deliberate fault counterexamples, and 17 reachability witnesses. The
original 49 retirement cases include five safe runs (29,660 distinct states);
the seven added cases check same-call inventory reuse. Astra independently inspected source and model.
This is a bounded protocol result and source argument, not a Rust refinement,
implementation approval, crash-repair proof, or measured speedup.

The task wrote only this directory. No runtime edits, commits, PRs, or issue/PR
comments were made. This work is independent of control-reservation readback,
copy batching, and F preparation. The inspected commit is
`9e2d9fab4b9f1eced8f27220b6c36b12a00c37ea`; exact source snapshots and environment
are in [the freeze record](evidence-final/freeze.json).

## Smallest concrete adapter and its gate

For the two inspected production retirement paths, the minimal code shape is:

1. Leave `prepare_control_retirement` intact: acquire the same owned session
   and preparation, fully read/validate the selected bundle, derive uncovered
   protection, scan and validate candidates, and order all logs before bodies.
   Keep the selected bundle and candidate vector private to the cursor.
2. Add a read-only `PreparationExclusion::validate_reader(&GcPageReader)`
   delegating to the existing wrapped `CaptureBarrier::validate_reader`.
   This checks the *actual current* reader cohort against the captured backing,
   incarnation, geometry, scope, coordinator revision and session. The current
   cursor-owner comparison alone does not bind `self.storage` to that cohort.
3. On every retirement poll, including a pending-token retry, keep the owner
   check, validate preparation/current reader, and require the retirement-only
   interval to remain valid. Remove only the clean-poll
   `ValidatedControlBundle::read_selected` plus envelope comparison block.
   Do not replace it with a constructor for a new validated bundle.
4. Keep `runtime.source_retirement_authority(permit)` on every poll. Keep
   `try_begin(candidate.key)` for each new candidate, every backend extent and
   current-tail check, all flush/fence operations and allocator admission,
   exact pending-token retention, and existing progress/blocked behavior.
5. Transfer the *same* preparation to capture only after every candidate and
   token is acknowledged. Do not drop/reacquire it between polls or before
   optional forgetting. A new session, storage cohort, authority, or GC epoch
   requires fresh preparation, not adoption of this cached proof.

This shape is **conditional**, because `validate_reader` does not restrict
primary writes. The direct-moving path is a prepare/retire loop; the paged
`ControlRetire` branch only prepares/steps and transfers to forgetting after
completion. Those branches support feasibility. They are not a complete audit
of every alternative internal GC API callable between slices. A production
patch relying on call-graph discipline would need that complete audit as a
separate prerequisite, including error paths and between-poll operations.

For a locally enforced adapter, add an explicit retirement-only mode to the
existing capture identity, without replacing its identity or releasing either
exclusion. Enter it after successful candidate preparation, while no native
operation or reservation is active. Generic bound-primary mutation admission
must refuse in this mode. A private exact-retirement entry point accepts the
cursor-owned candidate and its live retirement token, verifies the same grant,
and permits only that candidate's metadata transition, persistence and allocator
acknowledgment. Nested native metadata writes need that same narrowly scoped
operation capability; an unrestricted temporary `writer_enabled` window would
reintroduce the gap. Reads and required persistence remain possible. Ordinary
raw writes, allocation/reuse, header repair, growth, and control publication
must not use this capability. Leave the mode only by completed same-identity
capture transfer, or terminal abandonment/recovery. The scope must also keep
resident/root dependencies from being installed or rebound during retirement.

That mode is the smallest *capability-level* addition identified here. No API
or implementation for it was added or compiled. A monotonic primary-mutation
stamp is an alternative, but is more subtle: every generic/nested mutation and
uncertain outcome must invalidate the stamp; only exact owned retirement can
advance it; compare on pending retries too, fail closed on wrap, and cover
runtime dependency mutations. Neither append-policy revision nor
`persistent_gc_epoch` is already such a stamp.

## Why retained seal/receipt checks are insufficient by themselves

`PreparationExclusion::acquire` enables the primary writer. The mapping routes
its native operations through `begin_preparation_mutation`, checking session,
owner and capture identity, but not the mutation's target or purpose. On return,
the active-operation count returns to zero. `PreparationExclusion::validate`
checks that count and the captured coordinator; it has no generic write epoch.
Both file and DAX primary `write(offset, bytes)` paths can therefore modify
bytes while this validation continues to succeed. Ordinary append leases are
separately denied by `acquire_writer -> check_unclaimed`; this finding is about
the broader raw/header capability, not an assertion that ordinary application
appends pass capture admission.

A retained `ControlSeal::read_envelope` checks the exact LP, its physical
position/generation/framing, and the envelope CRC and identity. It neither
selects the newest head nor validates the carrier closure. Thus:

- Change a carrier while leaving the seal and envelope intact: Head and Cached
  accept stale authority; Full rejects on a clean poll.
- Install a later visible head while leaving the retained seal readable:
  retained-position Head and Cached accept stale authority. A fresh log-only
  bootstrap would detect this, but would still miss the carrier mutation.
- Alter unrelated semantic inventory: Head and Cached may accept where Full
  rejects. This is checked separately as `SemanticAgreement`, rather than
  calling every acceptance difference unsafe reclamation.
- Change primary state during a pending retry: even today's Full variant skips
  the general scan and depends on the same no-other-mutation premise. The
  `FaultLegacyPendingPrimary` case exposes that trust boundary; it is not a
  claim of a reachable public Wasmtime bug.

Receipts do not make these checks a new complete authority. Under an enforced
retirement-only interval, a seal/LP/envelope reread can be additional checking,
but is not needed for the bounded preservation argument. No-scan and Head have
the same mutation-restriction prerequisite. Asynchronous media corruption,
external file writers and hostile kernel/storage mutation are outside that
argument. Removing scans removes some incidental corruption detection.

## Preservation argument and source mapping

The initial semantic validation authenticates selected authority A and candidate
set C. Every candidate is a whole obsolete extent excluded from A's live
closure, resident replacements and uncovered dependencies. During the proposed
interval the only storage transitions are exact members of C from Active/Sealed
to Retired, with original kind/owner/span/generation preserved. No new LP,
allocation, root/directory reference, seal or carrier can appear. Consequently
these transitions cannot change A or create a new dependency on C. A new clean
semantic read would rediscover the same authority and accept the remaining
image. A partially changed extent has a unique retained token and is not used
to derive another candidate. All obsolete logs precede their former bodies.
This gives an induction over acknowledged candidates and exact-token retries;
the finite model checks its bounded representation.

| Obligation | Inspected native evidence / adapter requirement |
| --- | --- |
| Initial authority | `persist/control_retirement.rs:81` performs `read_selected`, uncovered protection and authenticated per-region inventories before constructing the cursor. |
| Selected seal and carrier logs/bodies | `recovery/control/semantic/v4.rs:77` validates current authority; `protect_record` puts selected LP sequence, attempt ID and body sequence beyond supersession cuts. Retained maintenance LPs are also protected by `ProtectedUncoveredLps`. |
| Uncovered/provisional dependencies | `control_activation/retirement_dependencies.rs` protects uncovered logs, addressed data, and all current PGC data when a suffix exists. `false` is not itself retirement permission. |
| Copy/move and online references | Preparation excludes every selected copy/move replacement and the entire resident directory, including host-only sources and physical backing/range identity. Immutable layouts are not eligible candidate kinds. |
| Native and runtime exclusion | `append_policy/capture.rs` retains captured participants and owned runtime session across calls; generic primary mutation remains the identified gap. |
| Actual reader binding | Existing `CaptureBarrier::validate_reader` checks actual cohort count, backing, incarnation and geometry. Add forwarding access through preparation. |
| Current permit and runtime | `source_retirement_authority`/`lock_source_maintenance` check permit runtime, active/pending GC, no retained graph, one Store and no active user commits. Session validation checks registered identity and current quiescence. |
| Epoch limitation | This step does not directly compare numeric `persistent_gc_epoch`; preserve outer epoch/lifecycle checks. The model's `Session` drift represents invalidated session/lifecycle authority, not numeric epoch arithmetic. A cached cursor must never cross a changed lifecycle. |
| Source leases/intents | `source_leases.rs::try_begin_retirement` excludes overlapping leases, live/quarantined intents and exhausted intent capacity. Overlap ignores generation; intent serials protect registry reuse. |
| Current physical identity | Native `control_retirement::retire` checks incarnation, region routing, reserved bounds, kind/owner/generation/start/span for every member; only Active/Sealed/Retired allowed. It refuses the current appendable tail. |
| Durability before reuse | Even uniform Retired is flushed and fenced again before free-list admission. Keep the token until successful acknowledgment. |
| Error/crash | No next increment on backend I/O error. Existing source token drop quarantines its intent. A process restart cannot recreate authority from cursor RAM or torn inventory. |

The source paths above are under `crates/wasmtime/src/runtime`; the VM paths are
under `vm/memory/tmemory`. Exact copies are in
[evidence-final/runtime-source](evidence-final/runtime-source). Line numbers
refer to that frozen snapshot, not later concurrent worktree edits.

## Retry and recovery limits

A pending token permits only the same saved key/kind/owner/span/generation under
uninterrupted preparation and fresh admission validation. It does not permit a
new inventory-derived candidate. Mixed extents reject general semantic scanning;
retry the exact attempt first. A clean refusal keeps the candidate; I/O error
keeps its token. A successful backend fence followed by registry completion
failure remains quarantined. The present implementation takes the token before
`finish_committed()?`; if that operation fails, the cursor lacks a pending token
and the registry blocks progress. This optimization neither fixes nor bypasses
that existing failure behavior.

Abandoning a cursor is not successful retirement. The source intent is
quarantined; do not claim its preparation exclusion survives ordinary Drop.
Cold recovery must independently select and validate durable authority and use
the existing authenticated repair path or reject. `FreshRecoveryRequired` in
this model means precisely that fresh work is required; it is not a model of
successful recovery validation. Torn recovery is allowed to reject. There is no
fallback to an older seal when the newest selected authority is invalid.

## Model coverage and limits

[RetirementAuthority.tla](RetirementAuthority.tla) begins after successful full
preparation. Candidate derivation and byte decoding are assumptions connected
to the source argument above, not reimplementations of those validators.

- Full, retained Head, and Cached run under the same restricted transition set;
  all satisfy safety and clean-poll semantic agreement. A separate Full case
  permits generic primary mutations only on clean polls and checks rejection.
- Bounds are two or three candidates, seven distinct protected source classes,
  one selected identity and one changed identity, one environmental/primary
  perturbation per trace, and one or two uncertain outcomes per cursor.
- Metadata has Active/Sealed, mixed, and Retired classes. Logs are one atomic
  metadata member; bodies abstract two members. Crash chooses a persistence
  prefix for the outstanding extent, with old/new only for single-member logs.
- Lease arrival can occur after Poll and before intent acquisition. Backing,
  permit, owner, session and generation drift are also tested during a pending
  retry. Such drift is adversarial stale-input modeling, not a claim that real
  valid session admission allows these changes.
- Generation represents exact backend extent identity; numeric owner/kind/span,
  geometry, CRCs, lease registry ABA and multi-region translation are not each
  independently encoded. Source checks for them must remain unchanged.
- Fault configurations deliberately omit checks or inject a protected candidate;
  they show checker sensitivity, not reachable application exploits. Safety
  flags record a bad authorization/transition before physical reuse where possible.
- Witnesses establish reachability, not temporal liveness. There is no fairness;
  stuttering, leases, refusal and crash can prevent progress. `WitnessTwoErrors`
  means two errors somewhere in the cursor, not guaranteed repeated same-span
  completion. `Harmless` is a scheduling flag, not proof that a particular
  concrete write is harmless.
- Quarantine and recovery are terminal abstractions. No allocator repair,
  persistence-hardware correctness, Rust aliasing, byte corruption coverage,
  feature build, latency bound, bounded RAM claim, or complete GC proof is made.

## Frozen evidence and reproduction

[RESULTS.md](RESULTS.md) lists exact outcomes and state counts.
[evidence-final/report.json](evidence-final/report.json) records commands, exit
codes, expected invariants, traces and counts. Every run has its full compressed
TLC log. Frozen inputs, 18 runtime source snapshots and the exact TLC jar are
included; the inspected sources remained unchanged during the final run.
`SHA256.json` covers the evidence files, `ARTIFACT_SHA256.json` covers the complete
owned deliverable, and `archive.sha256` identifies the distributable archive.

Run from this directory, choosing a new output directory:

```sh
python3 check.py --output-dir evidence-recheck \
  --jar evidence-final/tools/tla2tools.jar
```

To rerun with frozen source attribution instead of the current worktree, add
`--source-root evidence-final/runtime-source`; git metadata will still resolve
to the containing repository. Source bytes used by TLC are the copied model and
configs, not Rust. The runner rejects an existing output directory and accepts
safe runs only with exit 0 and a drained queue; fault/witness runs require exit
12, the exact expected invariant and a multi-state trace. Parser failures,
timeouts and unexpected violations never count as success.

No performance measurement was performed. The immediately supported same-call
adapter removes one redundant complete inventory scan per region per preparation.
Cross-poll reuse would remove repeated semantic reads, but first needs the
stronger mutation restriction described above. Runtime implementation and
measurement remain outside this task.
