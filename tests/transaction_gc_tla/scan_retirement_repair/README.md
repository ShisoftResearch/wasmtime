# Partial extent retirement and restart repair

This separate finite gate covers custom transactional/persistent GC metadata.
It changes no runtime, original Wasmtime/WasmGC collector, accepted gate, root
runner, Cargo input or storage format. There is no new persisted per-object
record, lookup index, cache, radix, spill or legacy reader.

## Concrete protocol and source connection

`PersistentGcRegion::retire_chunk_for_gc` currently validates the complete active
extent, then marks/writes spans one by one, flushes the range and fences in its
caller. It preserves kind, generation, owner, head and extent length. Individual
spans can reach persistence before others. In both file and DAX
`rebuild_state_from_image` implementations, retired spans are skipped before
allocator reconstruction; later orphan cleanup writes `BlockMeta::free()` for
uncovered active/sealed spans. That can split a torn retirement and reset its
surviving spans to generation 0. A reused higher-generation orphan can also lose
its generation even without a retirement witness. Repair ordering and orphan
generation preservation are both required.

The modeled replacement protocol is:

1. Hold admission/allocation closed and obtain a stable complete metadata view.
2. Preflight **all extents globally before any metadata or allocator mutation**.
   Every retired span claims its original kind/generation/owner/head/length.
   All spans in each claimed range must be active, sealed or retired with that
   exact identity. Validate bounds and containment, and reject conflicting or
   overlapping extent claims. Do not require the head to be the retired span.
3. A valid retired marker transfers prior retirement permission. Finish all
   matching spans as uniform `Retired` without changing their generation or
   other identity fields. Flush/fence that complete metadata image.
4. Rebuild the allocator, then perform orphan cleanup preserving generations.
   Only then admit operations or allocate. Reuse of a retired extent advances
   its generation; an already retired extent repairs idempotently.

If no retired marker reached persistence, this repair does not invent one.
The active extent remains allocated; retirement can be retried through its
original logical-authority/pin checks. A Free span, new generation, wrong owner,
kind/extent conflict or incoherent allocation is an error, never a reason to
guess a repair. A valid earlier extent is not mutated when a later extent fails
the global preflight.

## Executable bounds

`RetirementRepair.tla` has five physical slots in one fixed region: a three-span
data extent at 0..2, owner 7, and a permanently pinned two-span neighboring extent
at 3..4, owner 9. Metadata records contain state, kind, generation, owner, head
and extent length. Initial generations are **0**, then two retirement/reuse
cycles reach generations 1 and 2. There are at most two crashes.

RAM and durable metadata are separate. RAM retirement/repair writes and
independent per-span persistence interleave; crashes discard RAM state and
restart validation from the durable image. Persistence is not restricted to a
written prefix. Thus both head-active/tail-retired and head-retired/tail-active
images, including nonprefix persistence, are explored. Each recovery preflights
the whole image before scanning its five repair slots. The volatile repair plan,
admission flags and allocator-rebuild flags reset after a crash. Logical
retirement authority and observed generation high-water facts do not reset.
The repair-pass count 0..7 is checked as an invariant, not a state constraint.

Reallocation stages the new extent in RAM; independent persistence can leave
mixed old-retired/new-active generations after a crash. Such an allocation-torn
image must fail closed without mutation or admission. A coherent new allocation
can recover and proceed. Fair termination therefore means recovery reaches
successful generation-2 reuse **or an explicit error for a conflicting image**;
it does not promise that every torn allocation is recoverable. A witness reaches
two reuse cycles with two crashes; another reaches a crash while repair writes
are still pending and then completes both cycles.

Fixed malformed fixtures cover mixed Free, new generation/stale retirement
witness, owner, kind, extent length, overlapping claims, out-of-range extent,
corrupt state, and a valid first extent followed by a conflicting second one.
They must reject before **any** repair mutation. These are fixed structural
cases, not all corrupt byte strings or arbitrary extent graphs. The model
globally validates the five described extents; ordinary free space outside them
and the reserved metadata arena are not represented.

`OrphanGeneration.tla` is a separate one-span quotient at initial generation
0, 1 or 2, with at most two crashes. It assumes a genuine uncommitted orphan with
no required current publication/header. After repair/preflight and rebuild,
cleanup changes the state to Free while retaining its generation, fences, then
permits reuse. Free allocation reuses that preserved generation, matching the
existing allocator rule. Generation 1 must never alias an old generation-0
reference after cleanup. Resetting the orphan to generation 0 has separate
generation-preservation and ABA fault controls. The two modules are modular
component checks, not a machine-checked composition or a general orphan detector.

## Assumptions and limits

The metadata-record abstraction treats each span's persisted record as a coherent
old or new record. Retirement itself changes state while retaining identity;
allocation may leave different spans at different generations. There is no
proof here of 32-byte atomic writes, arbitrary intra-record tears, physical
flush instructions, filesystem/DAX behavior or Rust refinement. A corrupt-state
fixture represents one detected malformed record. Real decoding, reserved-byte
checks and corruption handling remain implementation obligations.

A structurally coherent `Retired` marker is **assumed to originate from a prior
authorized retirement**: replacement authority was durable, required pins were
discharged and the extent was no longer an append target. The main writer
trajectory separately checks that ordering. Its authority set is specification
history, not a new durable object map or a reader oracle. A reader cannot prove
that a forged, fully coherent retired image had legitimate provenance merely
from its shape. Unauthorized/pinned retirement controls check writer duties;
conflicting-metadata controls check what the repair reader can detect.

No allocations or concurrent metadata changes occur during validation/repair.
The global validation action abstracts a complete preflight; it does not require
that production preflight be atomic or constant time, only that no persistent
mutation or admission occurs until the complete preflight succeeds. A repair
fence action abstracts completed range writeback plus fence acknowledgement.
Independent persistence can occur earlier; missing-fence controls remain
protocol precondition checks. The model does not infer GC liveness, object
death, closed log cuts or undo discharge from a retired bit. Existing logical
copy/root/layout/undo/receipt gates supply those obligations separately.

Weak fairness of the progressing finite `Step` action and the two-crash bound
give eventual completion. No simulation, symmetry reduction, depth limit or
state constraint was used. TLC explores finite state fingerprints, not a
collision-free mathematical proof. Two generations of reuse do not prove
unbounded generation arithmetic or exhaustion/wrap handling.

## Named controls and witnesses

`checks.json` is the exact executable manifest. Its 25 unsafe fault controls are
separate from the 8 reachability witnesses:

| Fault family | Named invariant |
| --- | --- |
| Unauthorized / pinned retirement | `WriterRetirementAuthorized`, `WriterPinsDischarged` |
| Local-only preflight or ignored Free/gen/owner/kind/extent/overlap/range/state/later conflict | `GlobalPreflightBeforeMutation` |
| Invent retirement without any retired marker | `RepairHasRetiredWitness` |
| Repair head only | `RepairUniformBeforeRebuild` |
| Missing repair fence | `RepairFenceBeforeRebuild` |
| Early admission / allocation | `AdmissionAfterRepair`, `AllocationAfterRepair` |
| Change generation during repair | `RepairIdentityPreserved` |
| Run orphan cleanup before repair | `OrphansAfterRepair`, `OrphanAfterRepair` |
| Reuse retired generation / pinned neighbor | `NoRetiredGenerationReactivated`, `PinnedNeighborUnchanged` |
| Reset orphan generation / alias old generation | `OrphanGenerationPreserved`, `NoOldReferenceAlias` |
| Reuse orphan before cleanup fence | `ReuseAfterCleanupFence` |

Witnesses negate desired reachable states: both head/tail orientations, repeated
repair crashes, two reuse cycles with two crashes, fail-closed torn allocation,
idempotent already-retired recovery, preserved orphan generation after repeated
restart, and a crash mid-repair followed by successful two-cycle completion.
They require the exact named invariant violation, not merely an error exit.

## Frozen result and reproduction

Authoritative local run:
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-retirement-repair-full-1/`.
**65/65 matched: 32 positive checks, 25 fault controls and 8 reachability
witnesses**, in 38.675 seconds summed TLC runtime. Session 61949 is terminal,
exit 0. All 69 executable source/frozen input hashes, 65 log hashes, jar and
report-to-freeze binding were verified. All positive queues drained.

| Positive scenario (safety and fair termination) | Generated | Distinct |
| --- | ---: | ---: |
| Normal | 4,366 | 2,533 |
| Head active / tail retired | 3,101 | 1,852 |
| Head retired / tail active | 3,480 | 2,039 |
| Already uniformly retired | 2,446 | 1,447 |
| Each of the nine malformed fixtures | 6 | 6 |
| Each orphan generation 0/1/2 | 67 | 46 |

| Artifact | SHA-256 |
| --- | --- |
| RetirementRepair.tla | `b690db169521900a4a06f52591b125b8d5d35f8c839f00e7388692ff707701aa` |
| OrphanGeneration.tla | `55b8cd35bdad70595c3f584dda5e565bb1664ea4eb25ddf3c1a61a629adec014` |
| checks.json | `4c47cd0ffb82066ad71ed5915d6ade10a1d7aba1a4dd6aca0eb95a1a602af356` |
| check.py | `48a6682b80a297ecd3fc2034a38c6d9bfa2529f9cbbdd764b77467aa897df3e4` |
| freeze.json | `51f161b6b14f1f1211cb3c51d5958d33680df0b0e85e26d9148fd6c820cf9931` |
| report.json | `9448d911acc85dd684a16d14f41281eec1bd847625f59cb7f3d12fe1eb5d1851` |

From the worktree, select a new output directory outside git:

```sh
python3 tests/transaction_gc_tla/scan_retirement_repair/check.py \
  --workers 2 --timeout 120 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/scan-retirement-repair-reproduce
```

The copied standalone runner snapshots bytes **once** for both modules, all
configs, manifest, itself and TLC jar, hashes those exact bytes, and executes the
captured runner with readonly captured inputs. Nonempty output reuse is rejected.
`freeze.json` and `report.json` preserve exact commands/tool versions/hashes/counts
and outcomes. Faults/witnesses require exit 12 and exactly the named invariant;
parse errors and timeouts cannot count. A final check verifies captured bytes
unchanged. `--check NAME` can select individual cases. JVM heap/timeout are tool
settings, not product memory/work limits. README is informational and excluded
from the executable snapshot.

Earlier smoke directories are preserved beneath the same cache root. Smokes
1..3 contain corrected parse/layout errors; smoke 4 caught an assertion that
incorrectly extended post-repair RAM/disk equality into later allocation work.
Smoke 5 passed three safety cases; smoke 6 passed safety/liveness/orphan/global
preflight/two-cycle witnesses before adding the explicit mid-repair witness and
no-invented-witness control. Only the full-1 hashes above describe this frozen
65-check gate.

Changed files are exclusively this new subtree: two modules, 65 named configs,
manifest, copied snapshot runner and README. No runtime edits, Cargo, staging or
commits. Hooke's real-file 17-block repro/planner tests are independent evidence;
this model does not claim to execute that Rust implementation.
