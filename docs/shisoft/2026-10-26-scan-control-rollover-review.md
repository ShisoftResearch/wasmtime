# Scan-native GC control rollover: prerequisite review

Date: 2026-10-26. Status: read-only proposal for coordination with Carver's
[scan-recovery authority contract](2026-10-26-scan-recovery-authority-contract.md).
That contract currently keeps the receipt/control stream intact initially;
the rollover below is a separate prerequisite/gate before relaxing that rule.
`GC_TRIM_PREFIX` and the proposed rollover seal are not implemented by the
inspected code. No runtime edits, Cargo, staging or commits accompany this
review. Independent component-model execution is recorded below; no runtime
tests were run. Only this document is authored here.

The architecture remains a fully resident object table rebuilt from committed
records. No object-map checkpoint, segment catalog, cache, lazy loader or new
working-buffer policy is proposed. Paths below are relative to
`crates/wasmtime/src/runtime/`.

## Findings from the existing mechanisms

| Existing seam | Consequence for control rollover |
| --- | --- |
| `transaction/persist/gc_pages.rs::scan_gc_manifests_for_stream_in_view` | Scans physical active log blocks/entries, without requiring sequence zero or following a retired linked prefix. Checks committed GC role, addressed data generation, bounded envelope and GCM1 magic. Good bootstrap pattern, but currently restricted to PGC/directory manifest streams and rejects other control record kinds. |
| `recovery/manifests.rs::LatestManifestCursor` | Chooses latest `(epoch, sequence)`, rejects conflicting identities and validates the selected manifest. Corrupt/missing newest committed authority is an error, not rollback permission. A rollover needs equivalent typed selection, not a best-effort “newest readable” search. |
| `transaction/persist/gc_retirement.rs::retire_gc_history_step` / `retire_history_in_region` | Protects exact PGC anchor and dependency callback; retires log blocks before data and checks surviving log pointers before freeing data chunks. It is not a generic control-receipt compactor: assumes GCM1/GCP1, excludes anchor/empty logs, and must preserve writable tails. |
| `durable_gc/paged.rs::{recover_ref,contains_page_ref}`, `durable_gc/context.rs::contains_page_ref` | Latest PGC progress can share older physical mark/root/frontier pages. Age, seal epoch and semantic equality do not prove their addresses obsolete. Keep exact transitive closure plus current progress/context. |
| `recovery/closed_cuts.rs::{ClosedLogPosition,ClosedCutCaptureCursor}` | A cut is the exclusive boundary after an actual final LP. Capture refuses an unresolved tail. Current `validate` reads the retained closing LP and checks its block generation. A receipt carrying that cut does not make the existing validator work after deleting the cut block. |
| `recovery/committed_scan.rs::{new,from_boundary,read_one}` | Requires sequence zero or an explicitly anchored start, exact first physical position, and consecutive later sequences. Do not relax gaps globally to make rollover pass. |
| `recovery/relocations.rs::RelocationScanCursor` | Also requires sequence zero or an explicit cut and contiguous decisions. An old GCRL1 chain remains dependent on origin/decision evidence; the new GCRL2 eligibility-transfer protocol must pass its own gate. |
| `TransactionState::recover_paged_gc` | Mark/frontier context, birth frontier and incomplete/completed status govern recovery/admission. Keeping a receipt count or latest epoch alone cannot resume an unfinished collector or restore allocation facts. |

The specific danger is circular discovery: a receipt authorizes deletion of a
prefix containing the only receipt or boundary needed to discover/validate it.
The second danger is retiring a proof chunk still named by a surviving log entry,
or a page shared by current progress. The existing PGC physical-scan and
log-before-data ordering address parts of these dangers, not the whole new
protocol automatically.

## Minimal proposed rollover unit

Use the control stream chosen in Carver's contract; do not assign/recycle the
old directory stream identity here. At rollover, write ordinary semantic
control records into fresh log/data extents, followed by one committed,
self-contained `GC_CONTROL_ROLLOVER` seal through the existing GC LP path.
The record framing/schema and typed discovery extension require review first.

Carry forward only still-required facts:

* For each target incarnation/region/stream, its effective monotone
  `GC_TRIM_PREFIX` receipt: exact closed boundary, cumulative coverage/discharge
  semantics, preserved commit/sequence floors and any still-required evidence.
  Do not copy only the newest *delta* and discard earlier coverage facts.
* Current scalar allocation/GC/certificate/stream high-water information whose
  last durable copy would otherwise disappear. Preserve active progress restart
  facts. No per-object locator list or per-object floor index.
* Exact current PGC manifest/LP identity when relevant to control disposition,
  with its root/frontier/mark dependencies still separately protected. Existing
  self-contained GCRL2 records remain individually committed authority; do not
  put an object->certificate list into the seal.

The seal binds storage incarnation, control stream, checked monotone rollover
serial, exact closed bundle start/end (block/sequence/generation/entry), record
count and digest, accepted control schema, cumulative control-prefix coverage,
retained replay-start identity, and required scalar floors. It commits a batch
of control facts, not a catalog of live object/data segments. If one envelope
cannot fit, retain independently framed receipt records in the bundle; the
seal contains count/digest/range, not a growing address table.

Successor receipts/seal must be independently sufficient after predecessors
are retired. A predecessor address/digest may be provenance, but cannot remain
a mandatory dereference chain. Carry-forward must preserve the original receipt
meaning and all its still-needed dependencies, not “upgrade” old unsupported
claims by resealing their checksums. Actual class discharge and GCRL2 replacement
eligibility stay as specified by Carver.

There is an unavoidable size term: required trim facts can scale with the number
of streams/independent retained authorities. Target history should depend on
those current facts plus one in-flight rollover, not on completed GC count.
Do not promise constant control bytes independent of necessary facts. A fully
retired stream's per-stream receipt can disappear only if its identity cannot
reappear and all observable floors/state are represented elsewhere; preserve
global stream-allocation high-water before deleting its last header.

## Publication, discovery, retirement ordering

1. Under quiescent maintenance, freeze receipt/progress authority. Identify every
   fact and dependency in the prospective retired prefix, including mixed roles,
   empty root replacements, undo and pending operations. An unresolved transaction
   prevents a closed cut. Seal/rotate away from current writable extents; reserve
   space for old and new generations simultaneously.
2. Append the carry-forward bundle. Flush/fence dependency bytes, then commit
   the rollover seal and its LP using the established data-before-log ordering.
   Staged records or a sealed raw extent alone grant no rollover authority.
3. Rediscover/validate the exact seal and complete bundle before reclaiming.
   Only after that switch may old control prefix log blocks retire, with exact
   generation/kind/range checks and source-lease/intent admission. Retire payload
   chunks later, after no surviving log pointer or current proof needs them.
4. Keep the new seal/bundle, the unconsumed committed tail and all required PGC,
   GCRL2/root/layout/undo dependencies. Resume partial old-prefix retirement
   idempotently from sealed boundaries plus actual block generations; a cursor
   is not authority by itself.

Bootstrap must physically scan active control log metadata/committed envelopes,
independently of the deleted prefix, like PGC discovery. Inspect typed fixed
headers, select the highest committed seal identity before complete-body
validation, then validate its full bundle count/digest and retained dependencies.
Do not skip an unsupported/corrupt committed newest seal or a required missing
payload to select an older one. Unlogged/staged newer records are not candidates.
Preserve the existing rule that a surviving committed log pointer must still
resolve; log-before-data retirement is necessary even for superseded receipts.

After selecting the seal, replay its complete bundle plus committed tail.
Enforce receipt monotonicity, duplicate identity consistency and no unexplained
interior sequence gaps. Physical block scanning is bootstrap discovery only,
not permission to accept arbitrary missing application/control history. The
selected bundle is the precise allowed nonzero start; do not merely start at
the smallest surviving sequence. Update typed scanner/allocator high-water
reconstruction together before accepting the new format.

For ordinary target streams, the simplest initial policy retains the closing
boundary block needed by `ClosedLogPosition::validate`; an uncovered suffix in
that block is also retained. To reclaim the old control bundle's closing block
itself, the new seal must explicitly transfer that *historical closed-prefix*
fact and anchor replay in the new retained bundle. This needs a distinct
validated-receipt boundary path: do not call the current validator on deleted
bytes, or weaken its generation check. The seal's own committed LP is the new
authority for that transfer; its producer verified the old closed cut before
publishing. This self-prefix handoff belongs in Carver's protocol/model, not an
implicit scanner exception.

## Evidence that rollover cannot delete by implication

| Evidence | Keep until |
| --- | --- |
| Latest unfinished PGC manifest, work/mark pages, frozen roots/frontier context | A newer valid committed PGC state replaces them, with exact transitive shared-page membership retained. A completed unrelated control seal is not replacement progress. |
| Completed PGC proof used by an unresolved operation/receipt | Its consumer finishes or the successor control fact explicitly transfers the needed semantics without requiring that physical proof. Otherwise retain it. |
| GCRL2 proof and selected reachable destination | Accepted committed successor independently transfers eligibility, or completed root tracing proves the identity dead under Carver's rules. Do not reclaim live proof because an older ordinary record remains. |
| Control bundle/seal and boundary log blocks | A valid successor carries all required facts and establishes an independent retained replay start. Merely copying the latest serial is insufficient. |
| Log-referenced proof payload / held source span | All surviving addressed references are discharged and exact lease/generation exclusion permits physical retirement. |
| Root/layout/linear/undo or unresolved mixed-transaction evidence | Its own retained disposition is sufficient. Object-copy receipts and control rollover do not replace these classes. |

Prefer keeping current PGC progress in its existing PGC stream. Rollover does
not need to rewrite the whole mark tree; existing exact shared-page protection
can keep it. If moving progress is later desired, republish a complete committed
PGC snapshot with dependencies first, rather than preserving only its raw body
or renumbering it. `MAX_CONTEXT_BYTES` is currently 4096; do not smuggle a receipt
history/address map into the PGC context to avoid designing typed control records.

## Crash, acknowledgement and generation rules

Before the new seal LP, old authority remains intact and the new bundle is
orphan/staged state. After the LP, the new seal is authoritative even if its
acknowledgement was lost. Keep previous head and exact attempted seal identity;
rediscover `old | exact new | error`, never infer absence from an I/O failure or
mint a different serial after an uncertain result. No physical deletion starts
until this outcome is resolved.

Crash during old-log/data retirement resumes from the committed new seal;
already retired generations are idempotent observations. A reused old block
with generation+1 is neither the old receipt nor permission to retire its new
occupant. Bind all candidates, cuts, replay starts and retire intents to exact
incarnation/region/block/span/generation and checked sequence/serial arithmetic.
Generation/serial exhaustion is an error, not wraparound. Never reconstruct next
control identity solely from old headers that this rollover is about to remove.

Keep at least one complete discoverable authority and its dependencies at every
durability edge, plus old/new overlap during transition. Retain two generations
while outcome/cleanup is unresolved; do not keep publishing more rollovers to
escape an unresolved prior one. A crash may require a physical discovery scan;
no restart-work bound is asserted without measurement. Space exhaustion leaves
the old state intact and stops retirement, not a partial “best effort” transfer.

## Required coordination/gate before implementation

Carver's contract must specify: cumulative receipt replacement semantics;
exact control stream/schema/typed bootstrap; current progress dependency
transfer; nonzero replay-start validation; self-prefix closed-boundary handoff;
and floors retained after stream/header removal. This review proposes those
requirements without editing Carver's document or claiming a new gate passed.

Model at least three rollovers, a staged bundle, partial retirement/reuse, a
current PGC page shared with an old generation, an unresolved GC epoch, and
mixed root/undo dependencies. Named negative controls must expose: discover via
retired prefix; newest-readable fallback; omit a carried receipt; digest/count
accept partial bundle; delete current context/mark evidence; retain only receipt
delta; delete an unresolved proof; lose serial floor; stale-generation retire;
lose commit acknowledgement; and treat a receipt as permission for an interior
transaction gap. Conditional progress requires available reserve and released
pins; corruption/failed storage is not an excuse to lose authority.

Reuse existing test patterns, with new real-file control cases:

* `persist/gc_pages/tests.rs::paged_gc_backend_retirement_keeps_shared_pages_then_reclaims_history`
  and `paged_gc_backend_completed_pgc_survives_physical_history_trim` for live
  PGC/context dependencies across actual log/data retirement and reopen.
* `recovery/paged_tests.rs::pgc_latest_after_retired_log_prefix_keeps_shared_page_address`,
  `pgc_torn_latest_committed_manifest_fails_closed` and duplicate-manifest tests
  for bootstrap, shared addresses and newest-authority corruption.
* Closed-cut coverage/unresolved-tail tests and
  `bounded_scan_rejects_grouping_across_retired_gap` for exact boundaries and
  rejection of unauthorised sequence holes.
* Add seal lost-ack, missing bundle member, reused boundary block, dropped retire
  intent, empty control block/current tail, both old/new partial cleanup and
  incomplete-PGC resume cases. Reopen after actual physical reuse, not only an
  in-memory retention predicate. Run default/MVCC and measure retained control,
  proof/context, receipt and cleanup-debt bytes separately over many cycles.

The safe first scan-native implementation may still retain all control history.
That is a documented temporary limit, not final reclamation. Enable rollover
only after this authority-transfer refinement and its implementation tests pass.

## Independent review of the initial component model

Reviewed `tests/transaction_gc_tla/scan_control_rollover/{ControlRollover.tla,
*.cfg,checks.json,check.py}` and the parent's subsequently added README.
Independently executed from `.worktrees/persistent-gc`:

```sh
python3 tests/transaction_gc_tla/scan_control_rollover/check.py \
  --output /home/shisoft/.cache/wasmtime-gc-tlc/scan-control-rollover-independent-8c1bd83e370d
```

Result: **11/11 expected outcomes matched**, as an **initial component gate
only**. Evidence is the fresh output directory's `report.json` and individual
logs, not a rerun of the parent's saved output. Safe returned 0, exploring 207
generated / 171 distinct states with no remaining queue. All eight fault
controls returned TLC invariant-violation code 12 for their exact expected
invariant; the two existential reachability witnesses likewise returned 12
for `NoRolloverWitness` and `NoLostAckWitness`. Witness failures are evidence
of reachability, not safety passes.

Verified every executed frozen input against its recorded SHA256, every log
against its report digest, and the TLC jar against the report. All input and
jar hashes match `/home/shisoft/.cache/wasmtime-gc-tlc/scan-control-rollover-first/report.json`.
Model hash: `3fa390b2b7679367ec3649ffe09a2e2617ff79d4711942002862a0d26def8dce`.

No safety defect found **within the declared atomic abstraction**. `Publish`
can durably accept or reject before `Resolve`; pending outcomes exclude normal
retirement. The `FreeUncertain` control exposes freeing newly committed
dependencies while volatile head is still old. Page 1 survives the generation
1-to-2 shared dependency, page 2 survives 2-to-3; only obsolete page 1 can be
reused safely at the final generation. `OldChain` detects requiring an absent
predecessor, and recovery selects the maximum retained committed manifest while
the separate committed oracle checks it did not forget the newest authority.
The final-rollover witness exercises recovery with only manifest 3 remaining
and obsolete page 1 reused.

Scope limits confirmed in code, in addition to the README exclusions:

* There are three fixed manifests (initial plus two replacements), three pages
  and a single reuse generation increment. Manifest addresses/generations and
  receipt bundle bytes are not modeled. Dependencies are fixed sets, not a
  recursively discovered page/context graph or an arbitrary-history induction.
* `Cut(e)` and `Progress(e)` are functions of manifest identity, both equal to
  `e` except their injected fault cases. They are not independently evolving
  durable facts. The controls detect omitted scalar values but do not validate
  cumulative per-stream receipts, non-lockstep cut/progress advancement or
  producer class-discharge semantics.
* `Crash` leads to discovery/validation and terminal recovery; there is no
  recover-then-publish-again cycle. At most one rejection is allowed. The lost
  acknowledgement witness is specifically crash after accepted commit before
  resolution, not a modeled acknowledgement channel or repeated lost replies.
* Discovery uses the committed-manifest set directly. Physical bootstrap,
  closed boundaries, nonzero starts/gaps, payload torn writes, count/digest,
  self-prefix handoff, log-before-data ordering, source pins/quarantine, serial
  exhaustion, root/layout/undo classes and GCRL2 composition remain unproved.
* Only invariants and reachability witnesses are checked; stuttering is allowed
  and deadlock checks are disabled. No liveness, bounded restart work, reserve
  guarantee or control-stream disk-growth measurement follows from this gate.

One concrete **runner provenance issue**: `check.py` first hashes `p.read_bytes()`
and later rereads `p` to write the frozen copy. A concurrent edit between those
reads can make the report's source hash differ from the bytes TLC executes,
despite the freezing comment. Read each input once into bytes and both hash and
write those bytes, or hash the completed frozen copies. This run's independent
copy-versus-report verification found no discrepancy, so the reported component
result is not invalidated. No model/runner edits were made by this reviewer.

The parent's README now accurately labels the gate's narrow scope. Carry the
remaining physical/cut/proof-class requirements above into Carver's contract and
the composed implementation gate; do not treat these 11 checks as authorization
to retire production recovery evidence or enable full control rollover.
