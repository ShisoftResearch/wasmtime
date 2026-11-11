# Bounded advisory pressure observation

2026-11-10, logging-addressing research worktree. Scope: automatic persistent-GC
pressure sampling and the scheduler's tracing interleave default. No durable
format, native allocator, shared-runtime synchronization, or retirement
protocol changes.

## Source investigation and decision

The old `StoreOpaque::transaction_gc_sample_space` scanned every block of every
region while holding `TransactionRegionRuntime::with_gc_observation`. It ran
before an application call, outside the GC slice budget. Storage size therefore
set an unbounded amount of metadata work at a single boundary.

`GcPageReader` / `MappedGcReadBackend` expose mapped block metadata, but no
allocation revision covering all reservations, failed attempts, GC pages,
retirement, and growth. `AppendPolicyRevision` tracks control authority;
`persistent_gc_epoch` tracks directory changes. Neither authenticates a complete
allocation image across application calls. Reusing either as an allocation
revision would be unsound.

An initial design considered invalidating a partial scan on every mutable
transaction access and forcing a new scan before the next guest. That would
strengthen an advisory watermark into an expensive admission condition and was
rejected before implementation. The accepted design retains rolling observations
while the policy is clear. It requires no new Store mutation hooks. Native
reservations and the runtime's durable-GC admission check remain authoritative.

## Implemented policy

- One batch reads at most 1,024 raw block metadata entries. Region transitions
  also consume the remaining budget, including empty regions, so a batch visits
  at most 1,024 regions. The cursor, free count, and adjacent free-run length
  survive batches. No whole-storage fallback exists.
- Initial admission waits for a complete sample or a current-batch headroom
  witness: every region must have more than the watermark of free blocks read
  in that single batch under `with_gc_observation`. Counts from previous batches
  never contribute. An unvisited or empty region cannot supply a witness. The
  witness permits admission without publishing any partial geometry; the full
  rolling sample continues. Disabling the watermark disables this condition.
- Subsequent probes start at the configured attempt interval and advance at
  every boundary until complete. While pressure is clear, guest calls proceed
  between batches. Guest mutation never restarts this rolling observation.
- Only a completed pass replaces `status.space` and evaluates the watermark.
  The public documentation explicitly describes this geometry as a rolling
  sampled observation, including the adjacent-run count. It is not an atomic
  snapshot and cannot reserve capacity or reopen native GC admission.
- Ordinary clear-pressure observations retain their cursor across both guest
  and maintenance churn. While pressure is active, automatic maintenance
  discards partial observations; a pressured completed cycle always starts a
  fresh bounded probe. Application calls
  remain deferred and no further automatic cycle starts until that probe
  finishes. If pressure persists, it establishes the same pressure hold as
  before. Subsequent partial probes cannot release that hold; only a completed
  changed geometry, relief, reconfiguration, or an explicit request can do so.
- A failed observation discards the cursor and keeps admission deferred until
  a fresh complete pass succeeds. Failed attempts are included in observation
  cost accounting. Explicit requests can override a pending post-cycle hold.

A boundary that completes pressured collection may execute an ordinary sampling
batch and a fresh post-collection batch, for at most 2,048 block metadata reads.
Reader construction and the completed per-region vector still depend on region
count; this is a metadata-work bound, not a wall-clock or RAM guarantee. A guest
can consume arbitrary capacity in one call, and rolling counts can combine
states that never existed simultaneously. The native allocator must refuse an
unsafe reservation regardless of this policy's observation.

## Model checking

`PressureSampling.tla` models two regions with two blocks each, arbitrary initial
free/allocated layouts, unlimited guest churn, native admission closure, native
capacity refusal, observation errors, and up to two pressured collections. GC
can change any block geometry and must discard an existing sample before a
post-collection refresh. A retained hold receipt checks that partial observations
cannot release a hold.

The base advisory model and its initial controls were checked before production edits.
The final model adds post-GC geometry mutation, a stale-probe negative control,
and weakly fair scan progress under unlimited guest churn. All eight final
checks matched; source and JAR hashes are in `evidence/report.json`:

| Check | Result | Distinct states |
| --- | --- | ---: |
| Safe | exhausted, invariants hold | 76,066 |
| ChurnProgress | exhausted, scan eventually completes | 11,724 |
| NativeAdmission | expected native-gate violation | 831 |
| InitialAdmission | expected first-observation violation | 18 |
| NativeReservation | expected capacity-authority violation | 20 |
| PartialHold | expected premature-hold-release violation | 10,444 |
| StaleReprobe | expected stale-post-GC-image violation | 6,128 |
| RollingChurnWitness | reached completed rolling sample containing guest churn | 5,665 |

The five unsafe configurations deliberately violate one invariant. The witness
also uses an expected invariant counterexample, to establish reachability of a
completed scan with intervening mutation. The progress check excludes GC and
observation errors: an endless stream of actual failures can prevent progress.
The model does not prove the native allocator implementation, bound OS latency,
or claim atomicity during ordinary rolling observations. Its frozen-publication
check assumes the guest is the mutator while deferred; arbitrary out-of-band
host storage modification is not authenticated by a missing allocation revision.

Reproduce without Cargo:

```sh
python3 experiments/transaction-components/concurrent-gc/pause-reduction/pressure/check.py
```

The runner uses the existing TLC JAR read-only and writes only this pressure
folder. Native test execution is serialized by the parent task.

## Native validation and default

Prior native evidence in `../../optimization-verification/RESULTS.json` records
47 passing filtered table tests, 46 offset tests, 46 offset+MVCC tests, and
46 parallel-only offset tests, with zero failures. The parent also confirmed
seven focused table and offset baseline tests before the default changed.
The scheduler now selects `interleave_transactions: true` for both addressing
modes and collectors; the configured collector still validates the policy.

Seven new tests in `transaction_gc_schedule/pressure_tests.rs` exercise:
initial bounded deferral and exact quiescent geometry across batch boundaries;
completed observations during continuous guest mutation; unchanged hold across
partial probes; observation failure and fresh retry; the tracing default; and
real pressured collection followed by a multi-batch refresh without another
collection or guest execution; and a real initial call admitted from the
current batch on a 3,089-block store without partial geometry publication. The
failure test also verifies that a positive initial witness cannot bypass an
observation failure. A watermark of 1,024 in the initial full-pass test prevents
any single 1,024-entry batch from supplying a sufficient witness.

Parent qualification passed table 15, offset 16, and offset+MVCC 16 tests,
all with zero failures and one ignored subprocess helper. The table run included
five new tests and preceded the sixth real post-collection refresh test; both
offset profiles include all six. These are filtered qualification runs, not the
full feature matrix. `native-results.json` records counts, log hashes, and final
production/test source hashes; `native-logs/` preserves the completed logs.
No Cargo command was run by the pressure worker.

The parent is running the baseline A/B benchmark separately. No performance
claim is made from these correctness runs. The source hashes in that native report describe the pre-headroom-witness
revision; they are retained as historical qualification, not relabeled as tests
of the extension below.


## Initial headroom refinement

The user identified an initial admission opportunity after the first handoff:
when one current batch already observes `free > watermark` in every region,
waiting for the remaining metadata adds host deferrals without strengthening
native capacity authority. This extension was modeled before its production
edit. `InitialHeadroom.tla` models two regions with two blocks each, batch widths
of one through three blocks, ordinary guest churn, initial observation errors,
post-GC refreshes, existing holds, and closed native admission.

The witness is a lower bound formed only from blocks actually read in the current
batch. The implementation uses the same rule for any region count: a large
single-region store commonly qualifies immediately; an unvisited region prevents
admission for a larger cohort. This is neither a single-region special case nor
a cumulative cross-batch count. `free > floor` avoids `floor + 1` overflow at
`u64::MAX`. Once admitted, subsequent batches remain advisory rolling samples.

Only a previously uninitialized, clear, successful initial observation can use
the witness. Failure retry, post-GC refresh, and pressure-hold observations still
require a complete pass. Native admission is independently checked before guest
entry even after an initial witness succeeds. No public geometry is published
until the full pass finishes.

`evidence-headroom/report.json` records six matching checks:

| Check | Result | Distinct states |
| --- | --- | ---: |
| Safe | exhausted, witness and gate invariants hold | 10,650 |
| WeakWitness | expected violation when one region is unwitnessed | 194 |
| RestrictedWitness | expected violation when errors/refresh/hold permit a witness | 299 |
| PartialPublication | expected violation for publishing incomplete geometry | 306 |
| NativeAdmission | expected native-gate violation | 676 |
| PositiveWitness | reached a positive initial witness before full publication | 306 |

The earlier pressure model retains the base full-pass initial policy; the added
headroom model verifies the refined initial policy and its restricted gates.
Neither claims native reservation correctness or capacity guarantees beyond the
native allocator's existing authority. Reproduce the extension without Cargo:

```sh
python3 experiments/transaction-components/concurrent-gc/pause-reduction/pressure/check-headroom.py
```

`headroom-handoff.json` records the revised source and model hashes. The parent
runs native qualification; the pressure worker does not run Cargo.


## Latest core qualification and maintenance progress refinement

The parent corrected ordinary clear-pressure scan starvation across repeated GC
maintenance ticks. These observations remain advisory, so maintenance preserves
their cursor. While pressure is active, partial observations are discarded before
maintenance, and a completed pressured cycle always starts a fresh probe before
it can establish or release a hold. The parent checked four additional cases in
`maintenance/evidence/report.json`: safety, weakly fair progress, the old reset
policy's temporal counterexample, and a native-GC-closed witness. That model and
its evidence remain parent-owned.

The parent then ran the filtered core suite in four profiles:

| Profile | Passed | Failed | Ignored | Test execution seconds |
| --- | ---: | ---: | ---: | ---: |
| table | 68 | 0 | 2 | 13.42 |
| table+MVCC | 70 | 0 | 2 | 13.51 |
| offset | 67 | 0 | 2 | 22.29 |
| offset+MVCC | 69 | 0 | 2 | 23.27 |

Every profile includes all eight pressure-module tests, including initial
headroom and `automatic_gc_pressure_rolling_sample_progresses_across_gc_ticks`,
and all seven volatile-module tests. `core-qualification.json` links the canonical
`../volatile/core-qualification/report.json`, which preserves exact test names,
raw-log hashes, gzip archives, and relevant source snapshots. The logs do not
contain complete Cargo command lines; the manifest states that limit rather than
reconstructing them. These are correctness results, not benchmark improvements
or the parent's still-running final qualification. No Cargo was run by this worker.
