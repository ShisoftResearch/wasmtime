# Offset forwarding-chain implementation log

Status: implementation in progress; end-to-end qualification is not green yet.
Worktree: `.worktrees/offset-forward-chain-2026-11-11`.
The frozen Optane comparison remains on `19e61eb2c9`; this work does not change
its binaries, storage, or results.

The initial model-first checkpoint is `ae4cd0b884`. Its
[design](offset-forward-chain-model/README.md) and
[results](offset-forward-chain-model/RESULTS.md) retain their original scope:
five bounded safety configurations, thirteen rejected mutants, fourteen
reachability witnesses. Further recovery/GC representation decisions need their
own checked refinements before implementation.

| Step | Change or finding | Validation / remaining work |
| --- | --- | --- |
| 1 | Separate immutable application record, adjacent immutable version metadata and rebuildable cell. GC certificates cover the object plus aux64; allocation includes an additional eight-byte cell. | Source-binding review accepted this as a refinement of the model. Mapping RW-lock sections provide atomic live-cell operations; no cell flush is required. |
| 2 | Share `CommitRecord` across physical object versions and the existing MVCC domains. Reserve timestamps before durable publication; keep snapshot admission at the previous watermark until publication completes. | Coordinator tests added; native validation pending. Object-table builds exclude the new reservation/forwarding machinery. |
| 3 | Add mapped cell access, immutable metadata codec and authenticated recovery planner. Orphan bodies remain aborted navigation members; saved forward values are ignored. | Five cell tests passed at `/tmp/wasmtime-offset-chain-dev/cell-v1`; eleven chain/codec/file-recovery tests passed at `/tmp/wasmtime-offset-chain-dev/native-helpers-v2`. These are scoped development runs, not final source qualification. |
| 4 | Remove ordinary whole-graph COW closure. Publish only changed/new objects and explicitly changed roots. Persistent RAM aliases retain their existing words; promotion can still rewrite volatile handles. | Native end-to-end tests are being wired. A global publication gate serializes physical tail selection and installation; promotion retains sole-Store relocation admission. |
| 5 | Read persistent payloads through the physical chain, selecting by snapshot. Exclude persistent payloads from the RAM MVCC object deque. | Temporary pre-promotion volatile history remains necessary for snapshots older than the first durable version; it must not shadow an eligible physical version. |
| 6 | Transactional `tref.eq` must compare identity rather than raw offsets. | Compiler/runtime integration in progress. Ordinary WasmGC and object-table equality retain their original representation. |
| 7 | Extend GC record framing/copy integrity for immutable bundles and fresh cells. | Scoped regressions added. High-level ancestry, selected topology, retained E and recovery after reclamation still require end-to-end checks. |
| 8 | Reconstruct links before admission and install the recovered outcome registry with the other prepared runtime metadata. | Failure-atomic installation in progress. Retired clock-floor evidence and moving normalization are under model review. |

The chain is compiled only for direct-offset addressing. The old cascading
commit strategy is being removed rather than retained as a selectable fallback.
Object-table addressing keeps its existing MVCC history. Persistent offset
versions must not also acquire copied RAM payload histories.

Development failures are retained, not counted as passing runs. The first
native-helper compile (`native-helpers-v1`) exited 101 because a new recovery
module had not yet been registered and its key type was private. After those
bindings were fixed, `native-helpers-v2` ran eleven tests successfully. The first
coordinator compile (`coordinator-v1`) exited 101 for missing new install-module
declarations and an existing unwind fixture needing a mutable state reference;
the declarations and fixture were corrected. Later runs must have their actual
exit status and test counts checked before this log is updated.

Final acceptance still requires native unchanged-parent/root publication
observations, identity/permission and old/new snapshot tests, abort followed by
commit, repeated crashes/recovery, all three persistent collectors with both
visibility choices, moving and unfinished-E cases, and object-table regression
profiles. Hardware power-loss qualification is separate from process/file
recovery testing.

## Integration checks after the model checkpoint

- `commit-plan-v1`: seven offset/MVCC admission and unchanged-root tests passed.
  A null-root update can use the shared publication guard without sole-Store
  relocation; only actual persistent promotion requests handle rewriting.
  Preparation revalidates that promotion did not appear after classification.
- `native-cow-v1`: compiled, but its single native test failed with an execution
  ownership error. Initial suspicion was fixture setup. Investigation instead
  found that mapped metadata sources have no write-owner context; forward-cell
  updates must pass the checked runtime owner rather than bypass native exclusion.
- `lib-offset-mvcc-v1`: 2,433 passed, 214 failed, 25 ignored. These are actual
  development results, not qualification. Common failures include application
  body lengths being compared with immutable bundle lengths, old fixture builders
  reserving bundle space but writing only the application frame, and assertions
  requiring the old cascading alias rewrite. Each class is being corrected.
- Additional TLA refinements were independently checked against input and raw-log
  hashes: recovery-floor (10 expected outcomes), moving-normalization (12), and
  shared mapping lock (2). Safe searches exhausted their queues; intentional
  negative configurations failed their named invariants. These finite models do
  not establish native safety by themselves.

The selected recovery refinement kills every old application snapshot, keeps
retained object stamps, and reconstructs nonobject current values at their new
baseline. It permits the numeric clock to decrease across a cold restart. The
frozen E graph continues to use its exact physical inventory, independently of
the live snapshot clock. Moving normalization is allowed only under the existing
quiescent physical-movement admission, with a selected durable topology and E
rebind before old sources can be retired.

## Subsequent integration evidence

The refinement checkpoint is `2edd8639a8`: 30 expected TLA outcomes across the
four new suites, including the nonobject overlap refinement. Safe checks and
intentional negative/witness checks are reported separately in their receipts.

- `native-offset-v4`: five passed, three failed. The physical unchanged-parent
  and unchanged-root test passed, as did graph/host aliases through updates and
  abort, repeated file reopen, and unsealed-body recovery followed by a later
  commit. All three GC variants still failed after collection with stale physical
  references; this run is explicitly not a GC acceptance result.
- `lib-offset-mvcc-v2`: 2,470 passed, 183 failed, 25 ignored. The source continued
  changing during these development runs. Dominant remaining classes were retained
  source/certificate extents, old direct fixture publishers lacking a prepared
  chain plan, and lower-level fixture storage ownership. Failure groups are saved
  alongside the raw output in `/tmp/wasmtime-offset-chain-dev`.
- `lib-table-mvcc-v1`: 2,475 passed, one failed, 25 ignored. Investigation found a
  common scanner regression that interpreted a nonobject root as an object header
  before checking its domain. After restoring the domain-first check,
  `table-pending-publication-v2` reran that actual crash/recovery test successfully.
- `lib-table-single-v1`: all 2,332 executed tests passed; 24 were ignored by the
  existing suite. No new ignores were added for this work.
- `native-mvcc-snapshot-v1` failed because its test callback reentered another
  Store on the reader's transaction TLS thread. The fixture now uses a scoped
  writer thread, leaving the native reader snapshot active throughout both
  commits. That correction still requires a successful rerun.

Native offset object publication now requires an explicit nonzero prepared
stamp before reservation. There is no implicit timestamp-zero image producer.
Root-only serialization resolves existing physical targets without manufacturing
an object outcome or reserving its own timestamp. An internally owned physical
publication compiled with MVCC also uses the shared MVCC coordinator, so outcome
ownership does not introduce a second clock. VM multi-domain publications keep
one externally supplied shared outcome.

The quarantine review found an availability defect: a writer waiting behind an
uncertain owner could sleep indefinitely while that owner retained its permits
for recovery. Cohort admission, publication gates, certification, and coordinator
waiters are being connected to explicit recovery cancellation. A deterministic
regression keeps the uncertain owner's guard alive while requiring an already
waiting second Store to return an error and release its own permit. Dropping a
guard or retrying an ordinary commit does not count as recovery.

Further scoped runs:

- `native-mvcc-snapshot-v2` passed the actual two-Store snapshot test after the
  fixture correction: old reader 10 across commits 20/30, fresh reader 30.
- `quarantine-v2` passed 11 tests, including real waiting publication,
  certification and timestamp owners canceled while their uncertain owner is
  retained. `nonobject-overlap-v1` passed the existing disjoint-writer terminal
  overlap regression after the checked reservation refinement.
- `native-offset-v5` passed the same five non-GC tests. Its four GC-related tests
  now stopped at missing selected-checkpoint chain-member authority, rather than
  accepting a stale reference. This remains a failure, not successful collection.
- `mapping-lock-v1` encountered a partially written moving-module test block
  during concurrent source editing and never executed. Further compilation is
  waiting for a stable worker handoff; the common-lock tests are still unqualified.

`quarantine-v1` retained a compilation failure while new control carrier fields
were being bound to existing test constructors. Actual later test results, not
that development compile, determine acceptance.

The compiler identity-lowering unit test passed in `compiler-identity-v2`. Its
first compile exposed a stale test-builder finalization call; the current native
frontend configuration is now passed. Offset engine artifact version 5 rejects
old compiled builtin-call layouts; the object-table and native Wasm versions
remain at their existing values.

A further selected-member refinement now has 15 independently hash-checked TLA
outcomes in `offset-forward-chain-model/chain-member-checkpoint`: one exhausted
safe search, nine rejected mutants, five witnesses, including two separate
seal/retire/recover episodes. Its premises require exact physical outcome and
role membership, complete retained routing/E coverage, preserved suffix evidence,
and retirement only after a selected replacement. Native integration of those
premises is still in progress.


## Physical-chain and GC integration progress

`native-offset-v7` passed ten actual native tests and `native-mvcc-v3`
passed eleven, with all three nonmoving collectors selected in the build. The
MVCC run includes the two-Store reader held at 10 across commits to 20 and 30.
Both runs include real collection, reopen, unchanged parent/root publication
observations, abort followed by commit, and recovery of unsealed members. The
abort test has since been strengthened with intervening checkpoints and requires
a fresh rerun. These runs precede subsequent native edits and are not final
source qualification.

Additional scoped native checks passed: mapping-lock-v3 (3), identity-v1 (6),
forward-cell-v2 (6), coordinator-v3 (21), recovered-install-v1 (5), and
moving-graph-v1 (7). The recovery install atomically clears old application RAM
histories and installs the reconstructed physical clock before reopening
admission. GC checkpoint installation preserves uncovered live suffix members.

The first consecutive moving-GC test passed. `native-moving-all-v1` then passed
nine tests and failed one obsolete assertion requiring raw aliases to change on
ordinary writes; two existing subprocess entry tests were ignored by the outer
harness and invoked by crash-matrix parents. The passing set includes actual
moving crash matrices and repeated movement during unfinished exclusive E.
The remaining ordinary-alias expectation is being migrated without removing
movement or value/identity checks.

The third broad offset/MVCC unit run (`lib-offset-mvcc-v3`) executed 2,598 passing
and 65 failing tests, with 25 existing ignores. Failure logs are retained. The
main remaining fixture class omits newly required selected chain membership;
other failures reveal duplicate physical pins exhausting lease capacity and
retirement scheduling that must preserve ordinary membership evidence until a
replacement checkpoint is selected. These are unresolved integration work, not
accepted test results. No tests are ignored to accommodate the new format.

The cut-boundary model checkpoint `9b83978a01` records eight expected outcomes
(safe exhausted search, three rejected mutants, four witnesses). It exposed a
real recovery gap: checking a root's identity alone could admit an omitted old
raw alias while a current head with that identity survived. Native recovery now
checks exact winning ordinary/physical root words before its identity/head DFS.
`root-physical-membership-v1` passed an actual file-backed regression retaining
the current head while removing the old root alias from proposed membership.

The old graph-closure routine, now redundant, and its no-op implementation tests
were removed. Prepared commit validation and serializer uniqueness validation
remain; end-to-end tests establish unchanged-root behavior. No old cascading
strategy or old durable offset format is retained as a compatibility mode.


## Native checkpoint before selected-member E-copy completion

The strengthened runs now pass: `native-offset-v8` (10) and `native-mvcc-v4`
(11). They include all three nonmoving collector selections, repeated GC around
a known durable abort followed by a later commit, and an unsealed member
remaining aborted through checkpoint/recovery. No new ignored tests were added.

`lib-offset-mvcc-v4` passed 2,664 tests and failed two (25 existing ignores).
`lib-offset-single-v1` passed 2,498 and failed the same two (24 existing ignores).
Both failures were subsequently corrected and actually rerun:
`gc-schedule-pin-v1` and `copy-duplicate-v1` each passed. The former resumes the
already installed moving-retirement cursor under maintenance-only admission;
application admission remains closed. The latter fixture now allocates its
rebuildable cell in addition to its immutable certificate bytes. Broad reruns
are still required after the final implementation changes.

`terminal-quarantine-v1` passed two tests for retaining the exact uncertain
terminal owner after TLS clears, including rejection of unproven ownership.
`capacity-recovery-v1` passed the actual bounded-file exhaustion and cold-reopen
committed-prefix regression.

Physical pin ownership now retains one representative per exact whole-chunk
SourceKey within one backing/runtime authority. Every record is independently
resolved and checked before its duplicate guard is dropped. This preserves the
protected extent union; no registry semantics or source authority changes.
`pin-dedup-v2` passed 8,200 validated repeated acquisitions plus identity and
foreign-authority rejection. `large-root-v1` passed the actual 8,200-root GC and
cold reopen (52.94 seconds in the debug test, not a throughput benchmark).
Distinct extents and transient hop guards still consume the existing registry's
4,096 lease slots; deduplication does not make that registry unbounded.

`whole-dead-v2` passed six reclamation tests. Offset high-level collection now
reclaims through post-seal control retirement, preserving ordinary membership
inputs during capture. The low-level whole-dead scanner validates/skips complete
object/aux/cell bundles instead of misclassifying auxiliary metadata as unknown
independent live records. `direct-gc-v4` passed interleaved E tracing, changed-only
updates, actual retirement, same-sized extent reuse, and reopen. Its old
small-update reuse assumption depended on the removed whole-graph copying.

One integration gap remains open at this checkpoint: moving a frozen E version
whose original LP has retired and whose only remaining authority is an exact
selected committed ChainMember. It fails closed instead of inventing an ordinary
origin. A dedicated selected-member-copy model/refinement is being checked before
that producer/consumer path is changed. This checkpoint is not final acceptance.
