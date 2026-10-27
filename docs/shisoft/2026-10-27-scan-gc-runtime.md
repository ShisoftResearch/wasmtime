# Scan-based persistent GC runtime checkpoint

Status: production activation, retained publication adoption, copy reuse and
automatic descriptor forgetting verified; overall completion plan remains active.
Activation evidence: [first checkpoint](gc-evidence/2026-10-27-control-retirement-runtime.json).
Current evidence: [resume/reuse checkpoint](gc-evidence/2026-10-27-resume-reuse-runtime.json).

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
   then release exclusion and reopen user admission. Live source guards defer
   this optional step without failing an otherwise completed collection.

An unchanged current copy can reuse its genuine certificate after ranged source
validation and a resident identity recheck. This creates no new certificate or
copy serial. Updated versions still require new copy and publication evidence.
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

## Costs and outstanding work

Metadata inventories, provenance joins and final encoding are synchronous and
use growing RAM. Incremental byte budgets do not bound these pauses, complete
allocation/retirement scans, or total working memory. Read-only publication
reservation rejects insufficient capacity while retaining the prior checkpoint,
the collection cursor and exclusion. A full device can still require external
capacity relief; safe refusal does not promise progress without free space.
Backend writes, flush coverage, filesystem allocation and actual device traffic
are distinct metrics.

The current finite qualification has 40 update/collect/reopen rounds for each
population 4/8 on one and two file regions, in default and MVCC. Every round
checks all 4,096 array slots, values, self identity and root aliases, with actual
records above 64 KiB and physical generation reuse. The files have fixed
128-block capacities per region. These are finite workload results, not a
general storage or RAM bound. The initial qualification files used tmpfs;
mapping I/O counters there do not establish SSD latency or power-loss durability.
An additional 160 MVCC rounds pass with files on ext4 on the NVMe device. All
structural envelopes match the tmpfs results. This adds persistent-filesystem
coverage; successful flushes still do not prove actual power-cut durability or
measure device traffic. The total is 480 measured rounds and twelve setup
collections.

The remaining cost ledger must distinguish resident allocations, retained
GC/recovery-origin allocations and temporary workspace, and compare increasing
populations/workloads on persistent filesystems. Process RSS and cell counts
alone do not provide that separation. The allocation observer draft is unlinked
and is not part of the qualified runtime or evidence.
