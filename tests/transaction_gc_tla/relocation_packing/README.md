# Relocation certificate packing: bounded design check

This models a candidate optimization to certificate publication. It does not
modify runtime code, replace native GC algorithms, or establish a refinement
proof. Runtime qualification is separate from this finite protocol model.

The current model distinguishes **mapped visibility from durable facts**.
The earlier `evidence/final/` model did not cover process-local recovery from
a visible count whose final flush/fence failed. Its append-error qualification
was too broad. `evidence/stabilized-v2/` supersedes that evidence for this case;
the old files remain unchanged for audit history.

The current finite precondition is `MaxProcessFailures = 1`: at most one
**total** event among `AppendError`, `LoseAck` and `PartialError`, independent
of the configured zero, one or two power crashes. All three actions remain
eligible at their normal program locations until that shared budget is used.
Their actions explicitly guard and increment `processFailures`; neither
power loss nor in-process replay resets it. `ProcessFailureBudget` checks the
counter against the three event flags. This is a stated failure-model bound,
not a TLC state constraint or a guarantee for repeated combined process
failures. Each event type has a separate completion witness with a power crash.

`evidence/focused-v4/` is the current focused check set. The three focused
crash/boundary configurations explicitly select `ErrorKind = "append"`,
`"lostAck"` or `"partial"`, each retaining the total one-event failure budget.
The no-crash core and other ordinary cases use `ErrorKind = "any"`. All
focused cases retain `ScopeSplit=3`, all four boundary names, and one power
crash at any modeled stage. Separate completion witnesses force each failure
type together with a power crash; positive searches also include zero errors.

Safety configurations explicitly set `TrackCosts=FALSE`. Only observational
cost-counter increments are erased, via `Bump`; no cost counter appears in a
protocol transition guard. Stage transitions, fences, raw proofs, failure
choices, visible/durable group state, source availability and relied-on facts
are unchanged. This merges histories that differ only in cost bookkeeping.
`TrackCosts=TRUE` is retained for the two exact-cost witnesses. The
`rawFinishFences = rawFinished` bookkeeping check remains an equality of
equally enabled counters; actual finish-before-publication is checked through
the raw state, destination-copy facts and proofs. There are no TLC state or
action constraints silently filtering traces.

The v2 archive retains its broader process-failure combinations where those
searches completed. The combined v3 crash/boundary search was terminated with
a nonempty queue and is marked `NONPASS`. No interrupted search or historical log contributes a pass to the current
suite.

Audited base: `5020bdf0a6c99a5ab46c488f320384ce315ee3d1`, 2026-11-09.
Tool: Codex; TLC 2.19, revision `5a47802`, Java 25, Linux amd64.
The root AGENTS.md and Bytecode Alliance AI Tool Use Policy apply. Nothing
here publishes a PR, issue, review, or comment to Wasmtime.

## Protocol represented

Four live objects have immutable ordinary sources in two source chunks.
Objects are selected in order and relocated at most once after a committed
move. Groups have one or two members. `ScopeSplit = 2` puts objects 1/2 in one
physical region/incarnation and 3/4 in another; `ScopeSplit = 1` exercises a
finished object held across a scope change. Every certificate has epoch 1.

Each object separately passes source validation, raw reservation, copying,
destination readback, and durable raw finish. Only the finished object becomes
a held record and then enters the pending group. The held record represents
certificate + expected mapping + source/destination proofs + replacement.
There is one raw-copy slot. A finished held record is not a live reservation.

On a scope change, the newly finished record remains held while the previous
group publishes and installs. It enters a new group only after the previous
group drains. No second raw copy starts while a held record awaits staging.

`CheckAll` validates every pending expected mapping and both proofs before any
wrapper append. The pending group remains stable through publication. All
frames share physical region, incarnation and epoch, and serials increase.
The wrapper sequence equals the first serial. A frame is exactly 264 bytes.
The codec abstraction rejects empty, truncated, trailing-byte, prefix-length,
reversed, duplicate-serial, wrong-sequence, old-format and mixed-scope groups.
Individual frame semantic validation and the native wrapper CRC are assumed
to remain unchanged.

**64 KiB is a producer target, not a new decoder limit.** `GroupSize` is the
small finite producer bound, not a decoder bound. `CodecAcceptsBeyondTarget`
accepts a well-framed 249-frame wrapper larger than that target. The production
decoder retains the existing u32 length, mapped-range and native bounds; those
overflow/range checks are not reimplemented by this finite model. There is no
GCRL1 or separate singleton decoding branch. A singleton is one whole frame.

Publication actions preserve the existing ordering:

1. Append one data wrapper; flush and fence data.
2. Append one LP; flush and fence the entry before exposing its count.
3. Write the count; flush and fence count visibility; acknowledge.

`WriteCount` immediately adds a mapped-visible group. `FenceCount` separately
adds it to the durable groups. A write/flush/fence error after the mapped count
changes can therefore leave a valid visible group without a durability
guarantee. The model represents a final-fence error that may already have
persisted the count by allowing that dirty group to survive or disappear on
subsequent power loss; the caller cannot assume either outcome.

Old runtime aliases remain until acknowledgment. `InstallOne` then changes
one mapping at a time, under closed admission. An error after a proper subset
of a group has installed poisons the cycle. Lost acknowledgment and an append
error also poison it. Ordinary work and reopening admission are forbidden
until a full scan and replay finish. These errors are separate from crashes.
An append error retains mapped bytes. In-process scan sees a dirty visible
count, even when that count is absent from the guaranteed durable set.

Full groups, scope changes, end, `controlFinalCheck` (the inventory check),
`controlReuse`, `cleanerReleaseCaches`, and `cleanerRetire` require drainage.
The four named boundary requests use the same drain guard. Passing a boundary
requires an idle publication, no pending frames, no held record and no live
raw copy. Chunk retirement additionally requires every resident alias in that
chunk to have moved. This prevents obsolete-source cleanup from treating old
aliases as references merely because a certificate is still buffered.

## Crash and recovery abstraction

Power crashes are enabled between every pair of modeled actions, including
scan, stabilization and replay, up to the configured limit of one or two.
Completed raw destination facts and durable groups survive. Any subset of
dirty visible groups may also survive; the rest disappear. Pending groups,
proofs, held records and RAM aliases do not survive. Finished uncommitted
destinations can remain orphaned.
The model's `copies`, `round`, counters and failure flags are history variables,
not proposed persistent records, directories, caches, caps or spill storage.
`visible` represents actual mapped bytes and `groups` the durability guarantee;
these are not two proposed on-disk logs.

Count visibility requires the data and LP prerequisite fences. Before count is
written, neither a process refresh nor a power crash can expose the group.
Recovery scans every mapped-visible group, but **scan alone is not authority to
install aliases, reclaim sources, pass a control/E-cut boundary, or resume
ordinary work**. `StabilizeObserved` must first successfully flush the observed
valid relocation-log prefix, including its mapped count, and fence each
physical region. It upgrades the observed groups to durable facts. Initial
cycle capture takes the same scan/stabilize gate as recovery after a failed
append. No source can retire before that gate.

Only after stabilization does replay apply every frame, including a lost-ack
group or one partially installed in RAM before failure. There is no
recovery-prefix success case. The entire scan is one abstract step;
interruption discards the partial scan and restarts it. Stabilization is an
acknowledged flush/fence action: if it fails, no successful transition to
replay is modeled. Failure may stutter or power loss may force another scan.
This is a required recovery obligation, not a claim that the existing runtime
already provides it. A runtime qualification requires the actual stabilizer.

Runtime qualification requires the guard before fresh/recovered GC snapshot
capture when no capture/cycle is active, and after failed-GC refresh before
object replay: an actual mapped-metadata scan under the storage lock, followed
by stabilization of active PGC and GC relocation log prefixes with a fence per
physical region. See the [runtime stabilization regression](../../../crates/wasmtime/src/runtime/transaction/persist/gc_copy/publisher.rs#L493),
`gc_copy_visible_count_before_failed_final_fence_requires_stabilization`.
PGC is assumed to obey the same data/LP/count three-fence primitive and its
existing validity/dependency authority. PGC record contents, control-generation
publication and scanner semantics are outside this certificate model.
Stabilizing a visible PGC count therefore relies on the same already-durable
data and LP preconditions.

This is a scan-native recovery abstraction. The complete RAM block table,
allocator refresh, retained C/dependency authority, immutable source identity,
ordinary provenance, incarnation checks and body contents are assumed to obey
their existing contracts. Dependencies remain protected. It adds no directory
or cross-cycle cache. It does not model concurrent application transactions,
storage corruption, independent unsynchronized owners, allocator reuse,
repeated relocation cycles, or machine-word overflow. It does not claim
bounded allocator latency, global optimality, or byte-level persistence
refinement. Positive checks are safety checks without fairness or a liveness
claim. Completion and recovery witnesses separately exclude vacuous success.

## Invariants and controls

Positive configurations check:

* every object still has its ordinary source or a committed finished copy;
* every new RAM alias names a committed certificate;
* whole, uniform, ordered groups and finished destinations;
* complete committed-group recovery and no duplicate relocation facts;
* no retirement before drainage and installation;
* no resumed work or open admission while poisoned;
* the data and entry fences precede every visible count;
* replay facts are durable before installation, and durable groups remain
  visible;
* facts relied on by installation/replay remain observable after power loss
  (`NoLostFact`).

The explicit count-fence action is required before acknowledgment; cost
witnesses count it separately. Raw finish fences equal raw finish operations.

Negative configurations intentionally fail an invariant:

| Control | Expected violated invariant |
| --- | --- |
| premature alias | `NoUncertifiedAlias` |
| premature source free | `SourceRecoverable` |
| retire while another group is pending | `DrainBeforeRetire` |
| publish LP before the data fence | `NoFenceWeakening` |
| recover only the first frame | `FullGroupRecovery` |
| continue ordinary work after lost acknowledgment | `ReplayBeforeResume` |
| accept a dirty count without stabilization, reclaim, then lose power | `NoLostFact` |

The continue-after-lost-ack control requires an actual lost-ack event rather
than accepting an
earlier append error as its witness. Reachability checks use deliberately false
`Never...` invariants; their expected counterexamples are successful witnesses,
not safety failures. They reach held-scope changes, all four named boundaries,
complete recovery from lost ack, partial installation and uncertain append,
orphaned destinations, two crashes, dirty mapped visibility, stabilization
followed by power loss/recovery, and the exact costs below. The dirty-accept
negative enables power loss only after a source chunk has retired so its trace
demonstrates the reclaim hazard explicitly; positive runs have no such
restriction on power failure.

## Exact cost witnesses

Four objects, two regions, no crashes/errors or optional boundary flushes:

| Modeled operations | Single-frame groups | Two-frame groups |
| --- | ---: | ---: |
| Certificate data-wrapper appends | 4 | 2 |
| Certificate LP appends | 4 | 2 |
| Certificate data fences | 4 | 2 |
| Certificate entry fences | 4 | 2 |
| Certificate count fences | 4 | 2 |
| Total core certificate fences | 12 | 6 |
| Raw reservation fences | 6 | 6 |
| Raw copy fences | 4 | 4 |
| Raw finish fences | 4 | 4 |
| Total modeled fences | 26 | 20 |

These are exact for this abstraction. Each small object takes one raw copy
increment; each region's first raw reservation uses two initializer/Active
fences and its second uses one existing-tail reservation fence. Larger objects
require more copy increments, identically in both modes. Certificate allocator
birth/rollover fences and metadata work are outside the core publication cost
and remain unchanged in implementation. This is not a prediction of wall time
or a claim that all real publications cost exactly three fences including
allocator events. Forced early flushes can reduce packing efficiency.
The happy cost witnesses include one initial empty capture/stabilization probe
and zero extra stabilization fences. Recovery or a capture with existing tails
adds one modeled prefix fence per observed region, separately counted as
`stabilizeFences`. Those rare-path costs are outside certificate publication
and do not change any per-copy raw or publication fence.

## Reproduction and evidence

The jar must have SHA-256
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.
The new external cache used here is:

```
/home/shisoft/.cache/wasmtime-gc-tlc/relocation-packing-2026-11-09/
```

Run from this directory with the verified jar at `<cache>/tla2tools.jar`:

```
python3 run.py --cache /path/to/new/external/cache
python3 run.py --cases quick crash1 bad-recover-prefix cost-pair
```

The runner uses one TLC worker, a 768 MiB heap, fixed seed/fingerprint settings,
and a per-case timeout. TLC state and Java temporary files stay in the external
cache. Rechecks default to `evidence/recheck/`, leaving frozen evidence intact.
Each result records the exact command, input/log hashes, exit status and state
counts. It accepts negative/witness runs only when TLC exits 12 and identifies
the specified invariant; parse failures and timeouts cannot count as success.

All expanded evidence history is packaged in
[`evidence/evidence.tar.gz`](evidence/evidence.tar.gz). Member paths are relative
to this model directory and retain their original `evidence/...` prefixes.
Frozen file bytes, log whitespace and historical hash records are unchanged.
No TLC state databases or jar files are included. The live README is edited
independently; frozen README snapshots retain their original bytes.

[`evidence/index.json`](evidence/index.json) inventories every archive member
with its size and SHA-256, archive identity and history classification.
[`evidence/handoff.json`](evidence/handoff.json) contains the 32 final outcomes,
model/config/log hashes, exact counters extracted from the cost witnesses,
qualification assumptions and clearly excluded historical nonpasses. Only
`evidence/focused-v4/` inside the archive counts as the final suite.

Verify the package without rerunning TLC:

```
python3 verify_evidence.py
```

List or extract the original paths from this directory:

```
tar -tzf evidence/evidence.tar.gz
tar -xzf evidence/evidence.tar.gz evidence/focused-v4/SUMMARY.md
tar -xzf evidence/evidence.tar.gz evidence/focused-v4/inputs evidence/focused-v4/results.json
```

Important paths **inside the archive**:

* `evidence/focused-v4/SUMMARY.md`: final-only results and bounded qualification.
* `evidence/focused-v4/results.json`: exact TLC commands, outcomes and hashes.
* `evidence/focused-v4/DIRTY_COUNT_COUNTEREXAMPLE.md`: dirty-count loss trace.
* `evidence/focused-v4/cost-single.log` and `cost-pair.log`: exact-cost traces.
* `evidence/focused-v4/inputs/`: matching model, all 32 configs and runner.
* `evidence/QUALIFICATION.md`: historical qualification corrections.
* `evidence/first-safe/`, `evidence/parent-first-crash/`, and
  `evidence/parent-dirty-zero-historical/`: historical inputs and logs, excluded
  from final totals.
* `evidence/final/`: original visibility-conflating model; insufficient for
  dirty-count process recovery.
* `evidence/stabilized-v2/`: completed visibility/durability extension checks
  before the shared total process-failure budget.
* `evidence/failure-budget-v3/NONPASS.md` and its partial log: terminated combined
  crash/boundary search with a nonempty queue, explicitly not a safety pass.
* `evidence/failure-budget-v3-controls/`: historical targeted witnesses.
* `focused-crash1-boundaries.cfg`: obsolete v3 root config, preserved at its
  original path and removed from the runnable current configuration set.

The current TLA source and 32 runnable configs remain outside the archive.
No TLA source changed during packaging, so the recorded TLC outcomes are reused
without a rerun. The model makes no claim about unbounded repeated failures or
byte-level refinement of the runtime implementation.
