# Scan-based persistent GC runtime checkpoint

Status: revised scan-based persistent GC completion verified.
Current evidence: [completion checkpoint](gc-evidence/2026-10-27-gc-completion-runtime.json).
Earlier checkpoints: [control retirement](gc-evidence/2026-10-27-control-retirement-runtime.json)
and [resume/reuse](gc-evidence/2026-10-27-resume-reuse-runtime.json).

Our collector uses the existing main physical log. It keeps the object table in
RAM and reconstructs it by scanning storage on restart. It writes no persistent
object-address directory and adds no default workspace cap or spill subsystem.
The original Wasmtime/WasmGC collectors are unchanged.

## Collection and durable authority

1. Admit one exclusive collector and close user transactions between incremental
   calls. Capture durable roots, host handles and volatile bridges, then mark the
   reachable graph. Durable PGC batches permit restart from recorded work.
2. Clean resident garbage and evacuate surviving publications. A preparation
   capability keeps every native alias excluded while the primary backend copies,
   validates and publishes genuine GCRL2 certificates. Exhaustive enumeration also
   covers host-only and birth-frontier survivors outside mixed chunks.
3. Transfer preparation into a final capture barrier. Join actual global undo
   metadata before reading required rollback bytes; restore and fence actual
   linear storage. Capture roots/tables/sizes, layouts, physical endpoints,
   allocator floors and every survivor's canonical copy evidence.
4. Reserve all carrier, seal and successor extents before control publication.
   Initialize empty headers durably before Active metadata. Publish exact data
   and LP bytes before exposing their count. The seal is last. An I/O failure
   retains the exact step for checked replay and durability stabilization.
5. Read the newest actual selected seal and complete carrier closure. A bad
   newest authority is fatal; recovery never falls back to an older checkpoint.
   Prepare every native policy and runtime/local change before committing any
   authority swap. No allocation or I/O follows the first swap.
6. Keep admission closed while retiring covered log extents, then obsolete data.
   Preserve required tails, current seal/carriers, uncovered LPs and PGC pages,
   live copy bodies, resident/host sources and active source pins. Only eligible
   application/relocation cuts or explicit supersession grant retirement rights.
7. Validate exact incarnation, region, generation, kind, owner and entire span.
   Hold a source-retirement token across writes, flush and fence. A retry can
   finish matching partial retirement; dirty Retired metadata is fenced again.
   Transfer the same exclusion into an optional forget-only successor. Omit an
   old application stream name only after no physical allocation cell, assigned
   lease, source pin or canonical provenance still requires it. Carry its commit
   count into the anonymous cumulative count. Install the verified successor,
   then finish resident cleanup before releasing exclusion and reopening user
   admission. Live source guards defer this optional step without failing an
   otherwise completed collection.
8. Sweep obsolete resident record cells under the same quiescent admission,
   after full MVCC rebase. Keep current slot handles and leased mapped sources;
   release the remaining volatile bodies and mapped metadata in place. Reuse
   cells with generation checks; do not renumber ObjectIds or rewrite stack
   frames. Both the installed and deferred optional-forget paths reach this
   completion step. A sliced sweep keeps collection pending until it finishes.

An unchanged current copy can reuse its genuine certificate after ranged source
validation and a resident identity recheck. This creates no new certificate or
copy serial. Updated versions still require new copy and publication evidence.
Refreshing the same immutable mapped record also reuses its resident cell after
ordinary framing and ABI validation. Physical backing identity and range must
match; equal addresses in different files are insufficient.

Dead sparse slots are removed instead of retained as tombstones. Completed-mark
cleanup also removes the exact dead object's resident version/granule entries,
under exclusive pending-GC admission and below the captured birth frontier.
Generic object removal still preserves version reservation floors. The global
object-ID allocation frontier never decreases, so collected IDs are not reused.
All regions record actual empty reserved GC namespaces so their later first
use is admitted; an empty Genesis observation grants no history-retirement cut.

Live mapped sources use region-local coordinates; merged recovered sources use
cohort coordinates. Resolve both through actual backing identity and physical
range before routing a descriptor. Separate mappings of the same file can match;
equal block numbers or cloned durable UUIDs in different files cannot match.

The newest complete seal also supersedes old PGC intent and discharges exact
abandoned application endpoints. It does not manufacture a final application LP
or an abort record. New work uses preserved object/name/version/attempt floors.

## Restart

Claim the actual backing identities before repair or execution. Select authority
for the full mapped cohort, merge canonical metadata and committed granule floors,
then materialize required undo and root-reachable object bodies. Missing dead
bodies need not be read; missing required live/undo bytes fail. Stage the resident
table, roots, layouts and runtime state before atomic installation. Host-only
objects are preserved online but do not become restart roots merely by appearing
in a copy carrier. PGC state superseded by the seal is not read again.

Cold writer policy restoration reads actual mapped metadata and restores all
cohort revisions together. Old PGC-only addressed-manifest retirement remains
valid before the first control seal. Framed regions use TRG4; control uses v4
carrier/seal framing; runtime frontier blobs use RGC4 with distinct named counts
and an anonymous cumulative count. Unsupported previous formats reject.

If all Store/native handles close during a registered publication, its retained
exact plan and original mapped cohort remain discoverable by actual file
identities. A fresh Store adopts the original idle Runtime before claiming the
backings, retries the same uncertain step, verifies and atomically installs it,
then scans the retained maps. A different linear file rejects before writes.
Bindings to an old Engine's type indices are discarded and rebound on
instantiation. This process-local adoption is distinct from a process crash:
after process loss, durable scan recovery reconstructs accepted authority and
repeats work after its last committed progress batch.

## Costs and verified scope

Metadata inventories, provenance joins and final encoding are synchronous and
use growing RAM. Incremental work budgets do not bound every pause or total
working memory. The object table intentionally remains fully resident.
Read-only publication reservation rejects insufficient capacity while retaining
the prior checkpoint, collection cursor and exclusion. A real file-full guest
mutation regression verifies the last committed state after cold reopen.

The remaining revised plan is complete for the current scan-based prototype.
Default: **1,952 passed, zero failed, 13 ignored**.
MVCC: **2,094 passed, zero failed, 13 ignored**.
Both non-test library checks pass. Opt-in measurements run separately from the
ignored library-test counts: **556 measured rounds across 54 scenarios** on
ext4, with exact commands, source inputs, binary hashes and raw-ledger hashes in
[completion evidence](gc-evidence/2026-10-27-gc-completion-runtime.json).

Final production-source qualification includes 160 same-Store rounds in default/MVCC,
240 default physical reuse/reopen rounds at 32/128/512 live objects on one/two
regions, the original seven-workload matrices in both modes, twelve independent
allocation-profile cells, and compact/sparse numeric-ID recovery. Earlier
MVCC scale results remain a separately identified pre-retention-fix baseline.

The final sparse fixture correction uses the live Store's owned mapping for
its additional scan, preserving the real cold reopen in every round. Both
sparse targets pass after correction. This changed only an ignored test helper;
all production input hashes match the full suites and cost runs. The evidence
records both binary/source variants and retains the initial fixture failure.

Actual same-Store tests exposed obsolete record cells, dead sparse entries and
dead-object version entries accumulating at a fixed live population. The fixes
reuse identical admitted mapped records, finish a quiescent resident sweep on
both optional-forget paths, and remove only completed-mark dead metadata while
preserving allocation and unrelated reservation floors. Across forty rounds,
current records and version entries stay at 32/128; cell pools stay at 96/384,
with 64/256 reusable free cells. Stable ObjectIds and aliases need no stack-frame
rewriting.

The [memory report](2026-10-27-gc-memory-costs.md) separates requested allocation
origins, phase activity, window peaks, retained data and Store-drop checkpoints.
The [write audit](2026-10-27-gc-write-cost-audit.md) records actual append,
visibility, allocator and retirement writes. A narrow fresh-copy optimization
removes six redundant flush/fence pairs in its three-collection comparison,
with unchanged mapping writes. These measurements do not equate requested heap
bytes or repeated flush coverage with physical RAM or device traffic.

The allocation observer is linked only into Linux tests and is opt-in. Its
fixed pointer-record capacity is a measurement limit that invalidates a run on
overflow; it does not constrain production GC or allocation. All twelve final
profile cells complete with valid accounting. Instrumented timings are kept
separate from profiling-disabled measurements.

Scan recovery and physical reuse need no persistent lookup directory or cache.
No default GC/recovery workspace cap or spill subsystem has been introduced.
The original Wasmtime/WasmGC collector directories are unchanged. Future
page-range flushing or LP batching are optional performance work; they are not
missing correctness components in this completed prototype.
