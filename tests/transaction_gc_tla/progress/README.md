# Atomic progress batching: finite TLA+ checks

`Progress.tla` is a standalone protocol model for the atomic progress requirements
in `docs/shisoft/2026-10-21-transactional-gc-meeting-design.md`. Its only module
dependencies are TLA+ standard modules. The models were checked before runtime
implementation began. These results check a finite abstraction, not Rust correctness.

## Graph and state bounds

The protected graph is fixed and quiescent for one epoch. The fixed root is
object 1. Objects are `1..3`; object 1 has two independently selectable outgoing
slots, and objects 2 and 3 have one each. Every slot selects `0..3`, where 0 is
empty: all 256 graphs are initial states in both positive configurations.
Self-edges, cycles, repeated outgoing aliases, empty slots, unreachable objects,
and unreachable cycles occur. This is not every unrestricted three-node graph:
objects 2 and 3 cannot each have multiple outgoing slots.

Reachability is computed independently by three graph expansions from `{1}`.
Live objects are not hardcoded. For example `[a=2,b=2,c=1,d=3]` has the root
aliasing object 2, a cycle `1 -> 2 -> 1`, and dead object 3. Thus
`EventuallyReclaimed` has nonvacuous cases. `[a=2,b=2,c=3,d=2]`, called `Chain`,
reaches all three objects and is used only by the negative configurations.

`seen` means discovered, `done` means fully scanned, and `pending = seen \ done`.
Cursors count consumed source slots, including empty slots and repeated aliases.
One scan operation consumes one slot; completion consumes another operation.
There are at most four scans and one completion per successful epoch, hence at
most five committed batches. `MaxStep = 5` is checked by `TypeOK`, not imposed as
a TLC state constraint. No state constraints or symmetry reduction are used.

Working and durable progress are separate. Several scans can accumulate before
`Prepare`; `Publish` installs all fields and the step in one atomic transition.
`Ack` releases the batch. `LoseReply` requires recovery instead, and scanning is
disabled in prepared, uncertain, and recovery modes. A crash can occur before
publication, after publication before its reply, and during ordinary work. It
discards all working state, dirty touches, and buffered operations. Recovery
loads durable progress and repeats delivery of the committed batch; duplicate
delivery is also allowed after an acknowledged commit.

The positive cache limit is two dirty object-metadata touches, and the buffered
delta limit is two logical operations. Scanning an already discovered child
still consumes an operation. A scan reserves the source and any newly discovered
target together, or stops before advancing; it can then flush an existing batch.
Completion also consumes an operation and may share the last scan's batch.

`BoundedBuffers` checks dirty-touch cardinality and operation counts. It does
**not** bound total Rust RAM, encoded delta bytes, clean resident pages, index
pages, page lookup/recovery I/O, or transient allocations. Full logical records
in the model are specification values, not a proposed full-set runtime cache.
The model assumes a readable immutable source graph and one object per abstract
metadata page; it does not model source/version/layout loss or page eviction.

## Storage assumptions and limits

There is one serial maintenance writer, one in-flight batch, reliable atomic
publication, and ordered delivery in one fixed epoch. A batch image represents
the combined cursor, discovery, scan, pending-summary, and completion changes.
The latest journal batch and committed logical progress become durable together.
`Install` applies a successor step once and ignores duplicate delivery. Recovery
re-delivers the latest committed batch; reconstruction from older checkpoints or
an entire retained log is outside this model. Epoch reuse, stale cross-epoch
delivery, competing writers, physical payload chunk ordering, corruption,
coverage manifests, online barriers, and reclamation of source storage are not
checked here. Atomic storage publication is an assumption whose consequences
are checked; this is not a proof of the storage backend's atomicity.

`freed` represents irreversible logical reclamation. The safe action requires
durable completed marking. Physical relocation and segment retirement belong
to other protocols and are not dependencies of this model.

## Invariants and optional liveness

Both positive configs check:

- `TypeOK`: finite domains, cursor and step bounds.
- `DurablePrefix`, `WorkingPrefix`: every child in each consumed slot prefix
  is discovered; scanned objects are discovered, scanned status agrees with
  the cursor, pending summaries agree with discovery/scan state, and completion
  requires no pending object. Working-prefix checks exclude discarded recovery
  scratch state.
- `CompletionSound`: durable completion includes every actually reachable node.
- `MarksJustified`: marks come only from actual reachability. Together with
  completion soundness this also gives exact completed marks for this graph.
- `NoReachableReclaimed`, `ReclaimRequiresCompletion`: live objects survive and
  partial liveness cannot authorize deletion.
- `BoundedBuffers`: the abstract dirty-touch and operation limits above.
- `AtomicCommit`: publication installs the whole prepared image and durable
  progress agrees with the latest journal. `atomicOK` records an observed
  mismatch; it is a monitor, not an action guard.
- `IdempotentReplay`: repeating an already committed delivery changes no durable
  progress. `replayOK` likewise records a mismatch without excluding it.

`Safe.cfg` checks safety with arbitrary scheduling and at most one crash.
It makes no progress claim. `CHECK_DEADLOCK FALSE` permits terminal/stuttering
states; a negative test must match its specified failure, never a deadlock.

`Liveness.cfg` is the **optional progress check**. It uses the same 256 graphs,
allows at most two crashes, and weakly fairly schedules scan/completion,
preparation, publication, response resolution, recovery, and sweep. It checks
`EventuallyComplete` and `EventuallyReclaimed`. Finite crashes and sufficient
two-page reservation capacity are explicit assumptions. Weak fairness does not
give a time bound or cover infinite crashes, unbounded retries, or storage errors.
No symmetry reduction is used, including for temporal checks.

## Checked results and counterexamples

Actual exhaustive breadth-first runs on 2026-10-23 used TLC 2.19
(`5a47802`, 2024-08-08), `/usr/bin/java` OpenJDK 25.0.4.1 on Linux x86_64,
`-Xmx1g -XX:+UseParallelGC`, one worker, fingerprint polynomial 0, and seed 1.
Repository HEAD was `e8a314a2cb44f6582ba18d23c35209e8567816fa`; existing unrelated
worktree edits were left alone. The jar SHA-256 was
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.

| Config | Expected / observed result | Generated | Distinct | Depth | Wall seconds |
| --- | --- | ---: | ---: | ---: | ---: |
| `Safe.cfg` | pass, exit 0 | 63,504 | 33,672 | 22 | 1.17 |
| `Liveness.cfg` | pass, exit 0 | 102,608 | 51,008 | 23 | 2.97 |
| `NegativeCursor.cfg` | `RecoveredPrefix`, exit 12 | 17 | 13 | 5 | 0.56 |
| `NegativeReclaim.cfg` | `NoReachableReclaimed`, exit 12 | 8 | 7 | 3 | 0.56 |
| `NegativeReplay.cfg` | `IdempotentReplay`, exit 12 | 28 | 21 | 6 | 0.56 |
| `NegativeBudget.cfg` | temporal violation, exit 13 | 3 | 3 | 3 | 0.56 |

Positive searches exhausted their queues. Invariant negatives stop at the first
counterexample, so those counts are searched prefixes, not exhaustive safe-state
claims. The temporal negative exhausted its three-state graph. Raw outputs and
TLC state were kept in `/tmp/transaction-gc-progress-izcywydb/`, not this repo.
Counts at first failure can vary with worker scheduling.

Counterexamples and corresponding safe rules:

1. Cursor-only publication: `Scan(1) -> Prepare -> Publish -> Crash` leaves
   durable root cursor 1 and `seen={1}` although slot 1 names object 2. The
   post-crash `RecoveredPrefix` check fails. Publish discoveries and pending
   effects with their cursor advance; a response or later RAM flush cannot
   repair this crash window.
2. Partial-mark reclamation: `Crash -> Reclaim(2)` frees reachable object 2
   while durable marks contain only the initial root. `NoReachableReclaimed`
   fails. This shortest trace uses the initial partial mark set, not a completed
   mark or a committed nonzero progress batch. Require durable completion before
   interpreting an absent mark as dead.
3. Replay without deduplication after restart: `Scan(1) -> Prepare -> Publish
   -> Crash -> Recover` reapplies the committed step and changes step 1 to 2.
   `IdempotentReplay` fails. A committed step must remain identical when its
   response was lost and recovery repeats delivery.
4. Insufficient reservation: with one dirty touch allowed, source 1 and newly
   discovered target 2 cannot be reserved together. After crash/recovery the
   scheduler can stutter forever while satisfying all weak fairness conditions,
   because no scan or flush is enabled. `EventuallyComplete` fails. The safe
   progress configuration reserves at least two touches; a real implementation
   needs an equivalent minimum reservation or another bounded publication path.
   This identifies an API budget precondition, not a reported Rust bug.

An initial TLC attempt had a model initialization error (unassigned Boolean
monitor variables). It was fixed to explicit `TRUE` assignments before the
reported checks. No parse/evaluation error was accepted as a negative result.
The original chain-only temporal run passed but could not establish meaningful
reclamation progress; the reported liveness run replaces it with all 256 graphs.

## Reproduction and parent gate

`checks.json` registers all six finite checks for the parent runner, including
the exact invariant expected from each invariant negative. To reproduce a single
run from this directory, substitute any configuration name from the table:

```sh
run_dir=$(mktemp -d /tmp/transaction-gc-progress.XXXXXX)
/usr/bin/java -Xmx1g -XX:+UseParallelGC \
  -cp /home/shisoft/.local/lib/tla2tools.jar tlc2.TLC \
  -workers 1 -fp 0 -seed 1 -metadir "$run_dir/states" \
  -config Safe.cfg Progress.tla >"$run_dir/tlc.log" 2>&1
```

Run all six and validate expected failures using the parent runner:

```sh
run_dir=$(mktemp -d /tmp/transaction-gc-progress-suite.XXXXXX)
python3 ../check.py --suite progress --java /usr/bin/java \
  --jar /home/shisoft/.local/lib/tla2tools.jar --workers 1 \
  --timeout 180 --output-dir "$run_dir"
```

The models can also be checked directly without that runner; it is not a model
dependency. No simulation, symmetry, or state constraints were used. No Sol
worker interface or `sol` executable was exposed to this task; checks were run
locally. All edits are confined to this directory.

The earlier parent report `/tmp/transaction-gc-tlc-gate/report.json` predates
the all-graph temporal change and new budget negative. The frozen model SHA-256
is `a4de50336e0045f4374a16c9fb238814d0821b073e2008cca27db33a9bd29d66`.
`Progress.tla`, `Safe.cfg`, `Liveness.cfg`, and `checks.json` changed after that
report; `NegativeBudget.cfg` was added. The progress-only parent runner was then
rerun with one worker and all six expectations matched. Its report is
`/tmp/transaction-gc-progress-frozen-gate/report.json`; every model/config hash
in that report was verified against the frozen files. Counts match the table.
No model/config edits followed that refreshed gate. README-only edits do not
change models. The parent still owns the combined model gate and authorization
to begin runtime implementation.
