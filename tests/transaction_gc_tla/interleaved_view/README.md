# First-phase interleaved GC view model and graph oracle

This is a bounded **logical design check**, not a runtime/concurrency proof.
Everything needed to run it is in this directory except Python, Java and an
existing TLC jar. It changes no Rust, Cargo inputs, other runners or design
documents. There are ten configurations, one GC cycle, five object IDs, up to
three application steps per history, and at most two GC-worker crashes or one
whole-process crash at batch boundaries. There are no state constraints,
symmetry reductions or depth caps.

## Candidate and non-circular safety check

`InterleavedView.tla` models the proposed candidate:

```
BaseLive = Reachable(GraphE, RootsE)
PostE    = IDs with any committed object publication after E
Keep     = MarkedE union PostE
```

`Capture` is an exclusive initial cut with no active transactions or frames. It
explicitly registers **all** runtime roots, persistent roots, host-root
obligations, and persistent targets of rooted volatile bridges in `RootsE`.
Marking starts with those root IDs and scans one object's outgoing slot per
batch. Neither `Capture` nor root admission inserts their transitive closure.
The collector uses `GraphE` until completion. `PostE` is updated atomically by
the object-publication actions, using their changed IDs rather than their
targets, a birth filter, or the current reachable closure. Updated old IDs count.

The closed-reference API assumption is explicit: application handles come from
captured roots, new objects, and typed reads of valid handles. There is no
fabrication of an old ObjectId, unregistered opaque external lookup, or
unregistered escape/handoff. Root admission explicitly publishes its root and
an admission fact together; a host obligation is released only after that
handoff. A newly admitted valid old handle is already in BaseLive or PostE, so
root admission does not automatically mark it or enumerate its closure.
`RootAdmissionOrigin` checks that fact for the represented admissions.

`ClosedReferenceContainment` independently computes current reachability and
checks `CurrentReachable subseteq BaseLive union PostE` for the three histories.
This is a checked property of these scripts, **not a theorem for arbitrary
transactions** or a constraint restricting TLC's states. `TraceComplete` checks
the result of actual E-view scans. `LiveSafety` computes a separate transitive
closure of the **current application graph and all current root classes**, then
checks that no reachable ID has been reclaimed. It never defines live objects
from the collector's marks or forces all current roots into those marks.

There is zero universal read logging. `Read` models an ordinary nonescaping typed
read of X and changes only witness instrumentation (`readDone`/`event`). It
changes no marks, publication facts, roots or admission facts. The oracle checks
that its read transitions preserve protection state. Captured root closure and
registered handoffs are essential assumptions, rather than a claim that every
possible read/host API needs no barrier.

## Objects and ordinary histories

IDs are A=1, B=2, X=3, V=4 and D=5. `AllocatedE = {A,B,X,D}`;
the next-ID cut is **6**, strictly greater than every allocated E ID. V is a
rooted volatile object before first persistence, and its persistent target X
is registered through the volatile bridge at E. V=4 is below the next-ID cut.
D is always unreachable and unpublished.

| History | E roots/edges | Three application steps |
| --- | --- | --- |
| move | Runtime A; persistent B; A.next=X, B.next=null | Atomic move B.next=X/A.next=null; two newer payload/version commits to A |
| handoff | Runtime A; persistent B; **host X**; all edges null | Admit persistent X; release host X; update A's payload/version |
| promotion | Runtime A; persistent B; **volatile-bridge target X**; A.next=X | Move A's edge to B; first-persist V.next=X and publish V as a host root; admit persistent V and release its host root |

No new persistent object at/above cut 6 is allocated. The positive first-
persistence case is promotion below the cut; this suite does not claim overall
allocation coverage. Volatile-bridge scanning, transaction execution and host
handle storage are abstracted by the shown root inventories and scripts.

## Durable batches, finalization and progress

`d` contains the durable cycle context (E, graph, captured root classes' union,
next-ID cut), marks, scanned set, batch sequence and finalization flag. `w` is
working state and `journal` records the last intended committed image. A scan
prepares one batch. `CommitBatch` publishes marks **and** scanned progress
together; `Ack` resolves the response. A prepared-boundary crash discards the
uncommitted scan. A committed-boundary crash can lose the reply; `Recover`
restores the full durable checkpoint. A committed application can occur between
scan and commit, after commit before acknowledgement, and before recovery.
Safe recovery does not reset the application frontier to E or lose PostE.

The original eight configurations use **GC-worker crashes with application/root
obligations retained by the environment** (`CrashScope = "worker"`). Host roots
there are logical registered obligations. The two new configurations set
`CrashScope = "process"`, with at most one crash at the same batch boundaries.
`ProcessCrash` clears volatile **runtime, host and bridge** root inventories,
abandons the remaining application script without advancing its committed step,
and retains committed application bodies, allocation state, persistent roots,
admission facts, PostE and the durable E/mark/scanned checkpoint. `Recover`
restores that checkpoint; captured E roots survive even when current volatile
roots disappear. Root loss can shrink current reachability, while marking still
finishes the original E closure. No application action or typed read resumes
after abandonment; finalization may proceed at the abandoned script position.

`ProcessRootsCleared` checks volatile root loss and `ProcessDurableState` compares
the retained application frontier/bodies/persistent roots/PostE with `atCrash`,
a ghost pre-crash observation, not an additional physical record. `ContextStable`,
`CapturedRootClasses` and `CommittedRecovery` continue to check the retained E
context and checkpoint. These invariants do not substitute current roots for E
roots. `LostPostE` changes only protection retention at this process crash: the
durable promoted V/root and E checkpoint survive, but PostE is erased. Its
counterexample requires `AdmitPromotedRoot` **before** the process crash; losing
only a volatile V host handle before durable admission does not create a false
live-object witness.

This is a logical whole-process composition check. Physical application-log
replay, identifying committed records, root reattachment, new writers after
restart, and machine/process crash execution remain outside this suite. The
batch is an atomic absolute image; decoding, torn writes, duplicate physical
log delivery and commit detection are not implemented here.
`CommittedRecovery` checks the abstract image/restoration contract, while the
split-checkpoint control demonstrates why mark discovery cannot be omitted.

After the finite three-step writer script, or after process-crash abandonment,
finalization closes writes, takes the current frontier F, and installs Keep. A captured E body may be reused only if
its version equals the current committed version; otherwise the current F body
is preserved. `visible` is the installed authority, and `app` is the independent
latest committed application history. `NoStaleOverwrite` compares their full
edge/version/payload records. Marking the E graph is not permission to install
old E values. Concurrent writers during finalization/sweep are outside this
model; a finalization/admission barrier is assumed.

`Progress.cfg` uses weak fairness of GC steps and application steps, finite
writers, and the two-crash bound to check termination and eventual reclamation
of D. It does not promise to reclaim every object that becomes garbage during
the cycle: BaseLive and PostE can conservatively retain floating garbage.

## Ten checks

| Configuration | Required TLC outcome |
| --- | --- |
| Safe | Exit 0; all safety, context, recovery, root-origin and containment invariants hold; all three histories, up to two crashes |
| Progress | Exit 0; same invariants plus eventual completion and reclamation of D under weak fairness |
| Ragged | Exit 12, **LiveSafety**: scan B; ordinary move; scan A; reclaim X. PostE contains A/B but not X |
| BirthOnly | Exit 12, **LiveSafety**: first-persist V below the cut, admit it, then incorrectly reclaim V when protection filters by birth |
| StaleFinalize | Exit 12, **NoStaleOverwrite** after ordinary newer commits and stale E-copy finalization |
| SplitCheckpoint | Exit 12, **RecoveredLiveSafety** after scan/commit, crash, recovery and reclamation of X with lost discovery but retained scanned state |
| WitnessPromotion | Exit 12, **NoPromotionWitness**, while all safe invariants hold: ordinary move, below-cut promotion/root handoff, read, two crashes/recoveries including lost reply, successful completion and reclamation |
| WitnessHost | Exit 12, **NoHostWitness**, while all safe invariants hold: captured host-only X, persistent admission, host release, read, lost-reply recovery, successful completion; X was never PostE |
| WholeProcessSafe | Exit 0; all safety/context/containment invariants plus volatile-root clearing and durable-state retention, termination and reclamation of D; all three histories, up to one whole-process crash |
| LostPostE | Exit 12, **LiveSafety**: promote V, admit its durable persistent root, process crash erases PostE while retaining the root/E checkpoint, recover, then incorrectly reclaim V |

The two witness invariants negate desired reachable states and are reachability
witnesses, not unsafe controls. `checks.json` binds exact expected invariants
and ordinary event subsequences. Parse errors, generic nonzero exits,
deadlocks, timeouts and missing counterexamples cannot satisfy them.

`oracle.py` separately enumerates all interleavings for the same small histories
using Python's standard library. Application bodies/root inventories are
computed from script position, independently of collector marks; graph closure
uses a worklist BFS rather than TLA's bounded expansion. It checks safety,
the intended fault/witness states and event sequences. For positive checks it
also topologically checks the complete graph without stuttering: it is acyclic
and every sink completes and reclaims D. Together with the stated weak fairness
this supplies an executable finite progress check. The oracle projects away
batch sequence/full context copies, so its state counts differ from TLC's. It
is a second executable specification, not an implementation/refinement proof.

Whole-process model/oracle correspondence is explicit: TLA `abandoned` and
the Python flag both freeze the script position and suppress future application
and read actions; all three volatile root classes become empty while persistent
roots remain those of that committed position. TLA's stored `app` and `atCrash`
body history correspond to Python's independently computed body history at the
frozen step. Python checks each post-abandonment transition preserves that step,
application bodies, persistent roots and protection facts. TLA `published` is
the Python effective protection set; only `lost-poste` erases it, while the
oracle's separate publication history still contains V. E roots/context are
unaffected in both. The runner validates all four TLA config constants against
the oracle manifest and records their equality in each result.

For `WholeProcessSafe`, the oracle additionally requires completed process-crash
witnesses for an abandoned host script, an abandoned volatile-bridge script,
and a retained durable promoted V root. These are compact paths in
`oracle.json`'s `process_witnesses`, not additional configurations or claims of
runtime process execution. TLC independently exhausts the corresponding state
space and checks fairness-based progress; `LostPostE` supplies the actual TLC
process-crash failure trace.

## Reproduce and inspect evidence

From the worktree root, select a fresh output directory outside the repository:

```sh
python3 tests/transaction_gc_tla/interleaved_view/check.py \
  --jar /home/shisoft/.cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar \
  --workers 2 --timeout 60 \
  --output-dir /tmp/interleaved-view-review
```

That cached jar is also the runner's default; there are no downloads. The runner
uses direct `java -cp ... tlc2.TLC` and follows the adjacent retirement-repair
runner's frozen-input pattern. It captures itself, the oracle, model, manifest,
all configs and jar once, hashes those bytes, and executes the copied runner
against read-only captured inputs. Reused nonempty output directories are
rejected. `--check Ragged` (repeatable) selects cases. Standalone oracle use:

```sh
python3 tests/transaction_gc_tla/interleaved_view/oracle.py \
  --output /tmp/interleaved-view-oracle.json
```

`freeze.json` binds input and jar hashes. `report.json` records actual exit
codes, exact observed invariant names, counterexample presence, checked event
subsequences, tool versions, commands, state counts, timeouts and log hashes.
The oracle's actual exit, report/log hashes and self/manifest hashes are checked
as well. The final gate fails unless every selected TLC case and oracle case
matches and captured inputs remain unchanged. Full TLC traces are in each
case's `tlc.log`; `oracle.json` contains compact graph/root/mark witnesses.

Validated frozen run:
`/home/shisoft/.cache/wasmtime-gc-tlc/interleaving-first-batch-2026-11-04/report.json`.
A byte-identical report is preserved in
[the repository evidence](../../../docs/shisoft/gc-evidence/2026-11-04-interleaved-view-model.json).
Runner exit
**0**, **10/10 expected TLC outcomes** plus **10/10 oracle outcomes**. Safe and
Progress each explored 17,153 generated / 7,036 distinct states with empty
queues. WholeProcessSafe explored 5,647 generated / 2,960 distinct states with
an empty queue, and checked both temporal properties. These three positive
configs returned 0; all five controls and two reachability witnesses returned
12 with exactly their configured invariant and required ordinary-action trace.
LostPostE's actual TLC trace includes promotion, durable V root admission,
process crash, recovery, finalization, and reclamation of V. The oracle checked
2,960 WholeProcessSafe states and 1,126 LostPostE states. Live/frozen input
equality, all ten TLC/oracle parameter bindings and TLC log hashes, oracle
report/log hashes and report-to-freeze binding were also verified.

| Artifact | SHA-256 |
| --- | --- |
| InterleavedView.tla | `e01f7d80626b6802d510a1740b52bdde49e4a47f735a3a6ae2f3954b1f837555` |
| check.py | `f719f37e84f946db780d740f5e358b3072f75cfaf8c91b938aa5363fbec3b926` |
| oracle.py | `7f7b2e9709b1e583ae744e70fb873d04f245cd025c9dfc7b94cff7477bb3777d` |
| checks.json | `8afb097b36e4f44f7478b96d2020ea97bd75d8d9ad5e2469807d13321b20c255` |
| freeze.json | `ee6e5e7dad4d1ee949b9734b97398762a0a4b7ea742b528e55bdbc9e2a2ac054` |
| report.json | `587049ee25b29d963cbd82340fc31541097c360af9ff6e9b50d55f8eb3ddb4aa` |

README is informational and excluded from the executable snapshot. Earlier
eight-case runs and process smokes are superseded by the named ten-case final
run. It retains next-ID cut 6 and the initialized `recoveredSplit` flag.

## Open implementation assumptions

This model **assumes** retained logical GraphE reads and all E bodies remain
available. It does not provide source/version pins, historical MVCC lookup,
physical region/extent retention, durable encodings, log cut selection,
physical application replay or a recovery implementation. The whole-process
composition check assumes durable commit/root selection has already succeeded;
it checks the resulting logical state retention/loss and GC continuation. A real collector must retain
the E view, root/protection facts and matching mark/scanned context together,
then merge current F winners without stale authority. There is no machine-
checked connection to current Wasmtime source, full concurrent execution,
unbounded writers/crashes, arbitrary graphs, repeated cycles or resource bounds.
Design review must validate these boundaries before implementation.
