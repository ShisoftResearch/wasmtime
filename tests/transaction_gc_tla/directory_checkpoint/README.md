# Current object-directory checkpoint gate

This independent finite model checks the October 24
[directory checkpoint contract](../../../docs/shisoft/2026-10-24-directory-checkpoint-contract.md).
An authoritative directory is a complete current live-object base with one
logical version and physical source per live ID, plus closed application-stream
cuts and a covered relocation boundary. It is not a redirect cache. Covered
historical object publications, including publications for omitted dead objects,
must be skipped before reading their old data. Nonobject application logs remain
retained and replayed.

The parent independently passed all 16 checks in
`/tmp/transaction-gc-directory-tlc-gate/report.json` and then authorized runtime
implementation. The worker's independent report is
`/tmp/transaction-gc-directory-final/report.json`. Neither gate proves Rust
correctness. Existing 31 checks were not edited. Model/configuration files are
frozen at the parent gate; subsequent README edits do not change their hashes.

The later independent `ReplacementCheckpoint.tla` adds four focused checks for
replacing an already authoritative base before physical cleanup. These passed
the separate parent gate described below. `checks.json` now has 20 entries;
the original model and its 16 configurations remain unchanged.

## Finite scope and assumptions

There are three object IDs, three application streams, seven physical source
slots, at most two logical versions, and one storage incarnation/region zero.
All four initial live subsets of `{1,2}` are explored; object 3 is historical
garbage but may become live through a later publication. Empty directories retain
the allocation floor 3. The transaction independently chooses any stream and
object, giving 36 initial states. Stream 3 starts empty and is omitted from the
complete cut tree; its first committed publication is consequently a tail entry.
Missing or corrupt cut pages are not represented as an absent stream.

The bound is **one published checkpoint, one dynamic application transaction,
and one dynamic relocation**, in addition to two already committed relocations.
The transaction has separate append, commit, and abort states. Its data may be
durable while its publication remains provisional. The dynamic relocation may
precede or follow snapshot capture or checkpoint publication, and may precede or
follow the application update. Relocation preserves logical version and matches
the expected source. Initial historical relocations can concern now-dead objects.
The initial two relocation records occupy separate log blocks; their sequences
1,2 and the dynamic sequence 3 map to physical block numbers 2,3,1. Ordering by
physical block is therefore observably wrong.

Snapshot capture freezes the current directory and the **previous closed
committed** application cuts, even if an appended transaction is provisional.
Later commits remain tail. This abstraction permits publication of that frozen
snapshot while the transaction remains provisional. The supported runtime
protocol is stronger: exclusive/quiescent admission and an `AwaitingCommit`
capture result disallow publication until the required closed-cut capture can
finish. The model does not authorize weakening that runtime rule or implementing
online GC. It deliberately explores mutations after capture to check the base
plus tail contract.

Cuts name incarnation, region, stream, physical block/generation, logical block
sequence, the entry **after** a final LP, and final transaction identity. Each
application stream has one modeled block, so application coverage checks exact
identity and `entry < after_entry`; cross-block ordering is exercised by the
relocation cut. Empty streams have no cut, not a fabricated committed position.
Actual checksums, final-bit validation, overflow conversion from an inclusive LP
receipt, and multi-block application transactions remain implementation duties.

Directory pages and cut/source dependencies are aggregate durability booleans.
Publication is an atomic durable transition after both are true, in a dedicated
logical `directory` stream. The abstraction assumes that checkpoint discovery
does not dereference covered GCRL payloads. Copy completeness and atomic
relocation decisions are assumed here and checked separately in the existing
relocation suite; checkpoint dependency ordering composes with the prior
checkpoint suite. This is an informal composition of assumptions, not a checked
refinement theorem connecting the modules. There is no model dependency or
import on those other suites.

One crash is allowed in each configuration. A crash can occur at any protocol
phase, including after publication before its response. It discards unpublished
snapshot work. `LoseAck` also forces recovery after a committed publication.
Duplicate recovery may repeat indefinitely and never changes durable state.
Provisional application transactions may subsequently resolve; this is a
conservative abstraction of unresolved commit status rather than a claim that
an aborted runtime transaction resumes after restart.

The model includes no paged directory lookup implementation, page-level RAM/I/O
bounds, encoded record sizes, giant-source span validation, runtime cache pins,
or byte budget proof. Specification functions contain complete maps as finite
mathematical values; they are not proposed runtime storage structures. There is
no repeated-checkpoint/history disk-growth proof, exact metadata-page membership
walk, unfinished PGC-view compatibility proof, arbitrary stream concurrency,
application nonobject-log retirement, or storage-error/corruption recovery model.
Allocation-floor checking covers the fixed durable ID frontier, not every
runtime version/transaction allocator. Physical source reuse changes generation;
log-block generation reuse is outside this bound.

## Safety and optional progress

Recovery selects the committed directory first, folds newer committed application
publications, applies expected-source/version relocation decisions to both base
and newer entries, then reads selected physical sources. Before the first
checkpoint, a supplied completed liveness oracle filters historical garbage;
that oracle is an assumption from completed marking, not another graph trace
proved here. `d.current` is an independent reference state updated by committed
application and relocation actions. Replay is compared with it, not used to
constrain enabled transitions.

Safe retirement retains the relocation cut block and the entire newer tail.
Raw-copy retirement additionally requires checkpoint authority and no uncovered
copy decision, then excludes current directory sources, current runtime sources,
and protected tail endpoints. This is conservative: the model does not reclaim
intermediate endpoints in an uncovered relocation chain. Source reuse is separate
from retirement and must advance the durable generation.

Both positive configurations check:

- `TypeOK`: finite identity, stream, phase, generation, and retirement domains.
- `CheckpointDependencies`: committed authority has durable pages/dependencies
  and belongs to the dedicated directory stream.
- `NoEarlyTrim`: destructive history/source retirement requires authority.
- `TailRetained`, `BoundaryRetained`: newer decisions and endpoints survive, and
  the cut's log block remains retained.
- `NonobjectRetained`: nonobject logs survive and are replayed after recovery.
- `DurableRecoveryExact`, `DurableRecoveryReadable`: durable replay produces the
  current live IDs, versions, exact sources, and readable matching data.
- `RecoveryExact`, `RecoveryReadable`, `SkipCoveredBeforeRead`: the same recovery
  obligations at actual crash/lost-response/duplicate-replay transitions, including
  avoiding obsolete covered object payload reads.
- `GenerationSafe`: reuse cannot validate an old generation at the same address.
- `AllocationFloor`: even an empty authoritative base retains the high-water ID.

`Safe.cfg` makes no scheduling or progress assumption. `Liveness.cfg` is an
**optional progress check** over the same full state graph. Under finite crashes,
weak fairness for capture/persistence/publication/response/recovery and application
actions, and strong fairness for retirement, it checks `EventuallyPublished` and
`EventuallyCoveredTrim`. Retirement needs strong fairness because unrestricted
duplicate recovery can repeatedly interrupt its eligibility. The second property
requires actually removing initially present relocation record 1; it is not
vacuous even for an empty directory. Neither property gives a time/resource bound
or covers infinite crashes. No symmetry, state constraints, or simulation were
used. Deadlock checking is disabled to permit legitimate terminal states.

## Actual exhaustive results

Worker runs on October 24 used TLC 2.19 (`5a47802`), OpenJDK 25.0.4.1,
`-Xmx1g -XX:+UseParallelGC`, one worker, and the parent runner's default random
fingerprint polynomial/seed (recorded in each log). Jar SHA-256:
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.
Frozen model SHA-256:
`a1c90a5776614e2e1d27a4e856d045a238afd32125243e13c20f93402ff6b923`.

| Config | Observed result | Generated | Distinct | Depth | Seconds |
| --- | --- | ---: | ---: | ---: | ---: |
| Safe | pass | 1,157,676 | 394,110 | 21 | 9.326 |
| Liveness | pass | 1,157,676 | 394,110 | 21 | 48.076 |
| PhysicalOrder | `TailRetained` | 9,167 | 4,832 | 8 | 0.765 |
| EarlyTrim | `NoEarlyTrim` | 40 | 40 | 2 | 0.565 |
| LateCut | `RecoveryExact` | 12,707 | 7,128 | 9 | 0.715 |
| ProvisionalCut | `RecoveryExact` | 17,903 | 9,816 | 9 | 0.765 |
| DropTail | `TailRetained` | 9,370 | 4,972 | 8 | 0.715 |
| ReuseGeneration | `GenerationSafe` | 8,204 | 4,201 | 8 | 0.665 |
| EarlyPublish | `CheckpointDependencies` | 170 | 169 | 3 | 0.564 |
| ReadCovered | `RecoveryReadable` | 12,799 | 7,147 | 9 | 0.715 |
| SkipNonobject | `NonobjectRetained` | 5,640 | 2,853 | 7 | 0.665 |
| SkipBaseRedirect | `RecoveryExact` | 9,169 | 4,834 | 8 | 0.665 |
| TrimBoundary | `BoundaryRetained` | 5,640 | 2,853 | 7 | 0.665 |
| OmitLive | `RecoveryExact` | 6,049 | 3,100 | 7 | 0.665 |
| ForgetFloor | `AllocationFloor` | 1,600 | 1,053 | 5 | 0.615 |
| InclusiveCut | `RecoveryExact` | 12,707 | 7,092 | 9 | 0.765 |

Positive runs exhausted their queues and exited 0. Every negative exited 12 for
the exact registered invariant, not parsing, evaluation, or deadlock errors.
Negative counts are prefixes searched before the first counterexample, not full
state-space claims. Counts before first failure can differ with scheduling.
An earlier two-stream run also passed; it is superseded by the table, which adds
empty-stream coverage and deliberately nonmonotonic physical block allocation.
No safe-protocol failure occurred in either exhaustive run.

The counterexamples explain the corresponding necessary guard:

1. `EarlyTrim`: initial state → trim a historical source before any checkpoint.
   The authority invariant detects the destructive step immediately, before a
   crash; publication cannot retroactively justify it.
2. `LateCut` and `ProvisionalCut`: append → capture → commit → persist → publish
   → crash → recover. A cut advanced after capture, or taken from a provisional
   append, skips the newly committed object while the base still lacks it.
3. `InclusiveCut`: the same boundary trace skips the first tail LP because a
   one-past boundary is mistakenly advanced a second time. Keep receipt versus
   AFTER-cut types distinct and perform checked conversion exactly once.
4. `DropTail` and `PhysicalOrder`: capture → move → persist → publish → acknowledge
   → trim the new move. Either ignoring the covered boundary or sorting physical
   block numbers deletes a newer decision.
5. `ReuseGeneration`: publish → acknowledge → retire old copy address 4 → reuse
   without advancing generation. The old reference now aliases another occupant.
   This negative fails at reuse itself, not at a later restart.
6. `EarlyPublish`: capture → publish while dependency durability is false.
   Unpublished/staged pages cannot supply authority.
7. `ReadCovered`: publish → acknowledge → retire an old source → crash → recover.
   Reading covered object payloads before skipping them dereferences freed data.
8. `SkipNonobject`: publish → crash → recover while skipping covered nonobject
   records too. Object coverage must not suppress roots/layouts/other logs.
9. `SkipBaseRedirect`: capture → move → persist → publish → crash → recover.
   Ignoring a newer relocation for a base entry reconstructs the wrong source.
10. `TrimBoundary`: publish → acknowledge → trim using `<=` instead of `<` on
    sequence. The anchor block itself disappears.
11. `OmitLive`: publish an empty base despite an initially live object → crash
    → recover. Complete coverage cannot silently omit a live source.
12. `ForgetFloor`: publish an empty directory with floor zero. Empty coverage
    must still preserve allocation identity history.

## Reproduction

The suite is independent of all other models. `checks.json` registers its 16
finite configurations and expected invariant names. With the parent runner:

```sh
run_dir=$(mktemp -d /tmp/transaction-gc-directory.XXXXXX)
python3 tests/transaction_gc_tla/check.py --suite directory_checkpoint \
  --java /usr/bin/java --jar /home/shisoft/.local/lib/tla2tools.jar \
  --workers 1 --timeout 180 --output-dir "$run_dir"
```

Or directly from this directory, substituting any configuration from the table:

```sh
run_dir=$(mktemp -d /tmp/transaction-gc-directory-direct.XXXXXX)
/usr/bin/java -Xmx1g -XX:+UseParallelGC \
  -cp /home/shisoft/.local/lib/tla2tools.jar tlc2.TLC \
  -workers 1 -fp 0 -seed 1 -metadir "$run_dir/states" \
  -config Safe.cfg DirectoryCheckpoint.tla >"$run_dir/tlc.log" 2>&1
```

All temporary TLC state/logs are outside the repository. No Cargo commands or
runtime edits were made before this gate. Runtime implementation tests remain
necessary for encoding, missing/corrupt pages, full-source validation, multiple
checkpoint cycles, physical history removal/reopen, and actual memory/I/O bounds.

## Replacement authority before physical cleanup

The original single-publication model starts without an old directory authority.
It cannot establish that a subsequent GC preserves the old base while preparing
its replacement. Integration review identified the concrete ordering problem:
an old authoritative directory still names an object that new completed marking
finds dead. Removing that object's physical source before publishing a new base
breaks recovery through the old base, even though current logical cleanup and
marking are correct.

`ReplacementCheckpoint.tla` is independent and deliberately small. Generation 1
already names objects 1 and 2 at physical sources 1 and 2. A committed nonobject
root change makes object 2 unreachable. Completed marking and local directory
cleanup may omit object 2, but neither changes the authoritative recovery base.
Generation 2 contains only object 1 and covers the root-change cut. It becomes
authoritative atomically after its pages/dependencies are durable; an uncertain
response must resolve by replay. Only then may physical source 2 be retired.

After generation 2, a separate copy and committed move take object 1 from source
1 to source 3. Mixed cleaning may then retire source 1. Recovery must apply the
protected post-checkpoint relocation before reading the source still named in
the directory. The negative drops that tail after the old source is freed.
The model retains the new copy throughout; reclaiming copy chunks while any
uncheckpointed move exists is not authorized by this model.

The exact bound is two authoritative generations (one already present, one
replacement), two objects, three physical sources, one root change, one move,
and at most one crash. Publication acknowledgement loss is also possible.
Completed marking is a durable abstract fact; mark computation, the old
generation's original construction, page trees, encoding, layout/root payload
replay, generation reuse, resource budgets, and further replacement cycles are
outside this model. Aggregate dependency durability and atomic publication are
assumptions shared with the original suite. Duplicate committed-manifest replay
is a stuttering action here; this is an idempotence assumption, not another
deduplication proof. No constraints or symmetry reduction are used.

The safe configurations check `TypeOK`, `AuthorityDependencies`,
`OldBasePreserved`, `MoveTailProtected`, `DurableBaseReadable`,
`RecoveredBaseReadable`, and `RecoveredMappingExact`. The optional liveness
configuration adds weak fairness for the finite maintenance/recovery actions
and checks eventual replacement, actual dead-source retirement, and actual
old-live-source retirement with the move tail retained. Finite crashes and a
cooperating scheduler are explicit assumptions; there is no timing bound.

Worker checks used the same bounded JVM and jar above, one worker, fingerprint
polynomial 0, seed 1, and temporary output only in
`/tmp/transaction-gc-replacement-worker/`. All four matched independently in
`/tmp/transaction-gc-replacement-parent/report.json`; the parent then authorized
the dependent runtime phase ordering. The original 16 model/config files were
not changed or rerun for this focused gate. Frozen replacement-model SHA-256:
`bedd05e05b1561bda9de2c7258385950718784d54727c62b057d78f6a95678ca`.

| Config | Observed result | Generated | Distinct | Depth | Worker seconds |
| --- | --- | ---: | ---: | ---: | ---: |
| ReplacementSafe | pass, exit 0 | 143 | 62 | 14 | 0.564 |
| ReplacementLiveness | pass, exit 0 | 143 | 62 | 14 | 0.565 |
| ReplacementEarlyRetire | `CrashBaseReadable`, exit 12 | 38 | 20 | 7 | 0.514 |
| ReplacementDropTail | `CrashBaseReadable`, exit 12 | 164 | 79 | 14 | 0.564 |

The first counterexample is `ChangeRoot → CompleteMark → PruneLocal → RetireDead
→ Crash → Recover`: generation 1 still requires missing source 2. The safe rule
publishes replacement authority before physical cleanup, regardless of completed
marking or absence from the current in-memory directory. The second is
`ChangeRoot → CompleteMark → PruneLocal → CaptureReplacement → PersistReplacement
→ PublishReplacement → Ack → CopyLive → PublishMove → RetireMovedSource
→ DropMoveTail → Crash → Recover`: the directory still names source 1, now freed,
and the missing tail prevents redirection to durable source 3. Both negatives
fail after an actual crash/recovery transition, not parsing or deadlock errors.
Positive queues were exhausted; negative counts are prefixes through first failure.

To reproduce only these checks, use the direct command above with module
`ReplacementCheckpoint.tla` and each of the four `Replacement*.cfg` files.
For example, from this directory:

```sh
run_dir=$(mktemp -d /tmp/transaction-gc-replacement.XXXXXX)
/usr/bin/java -Xmx1g -XX:+UseParallelGC \
  -cp /home/shisoft/.local/lib/tla2tools.jar tlc2.TLC \
  -workers 1 -fp 0 -seed 1 -metadir "$run_dir/states" \
  -config ReplacementSafe.cfg ReplacementCheckpoint.tla >"$run_dir/tlc.log" 2>&1
```
