# Scan-based persistent GC runtime checkpoint

Status: core production activation verified; overall completion plan remains active.
Exact evidence: [test ledger](gc-evidence/2026-10-27-control-retirement-runtime.json).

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
   Release native exclusion and reopen user admission only when cleanup completes.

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

## Costs and outstanding work

Metadata inventories, provenance joins and final encoding are synchronous and
use growing RAM. Incremental byte budgets do not bound these pauses, complete
allocation/retirement scans, or total working memory. The current exhaustive
producer still recopies unchanged survivors; unchanged-copy reuse and physical
space reserves require further work and measurements. Backend writes, flush
coverage, filesystem allocation and actual device traffic are distinct metrics.

The exact retained-step retry path is active. Recovery after dropping all
write-started publication handles is still being connected. A checked witness
and scoped anonymous count transfer support descriptor forgetting, but its
automatic producer is not yet linked. Sustained churn/reopen/reuse measurements,
large-record scaling and a complete cost ledger remain required before the
whole completion plan can be marked finished.
