# Exclusive whole-current-graph moving epochs

The [unfinished-E extension](overlap-e/README.md) adds an explicit relocation
step during tracing and moving control schema 7. This document records the
preceding schema-6 implementation and its separate finite model. The
[interleaved tracing extension](../interleaved/README.md) allows application
transactions between tracing calls and keeps the final moving phase exclusive.

The implemented `transaction-gc-offset-moving` feature selects a final exclusive
moving phase for native transactional direct-offset storage. It implies
`transaction-address-offset`; the offset configuration without this feature uses
nonmoving GCIP1 survivor authority. Both strategies use the common retained-E
collector for capture, tracing, checkpoints, and cleanup. Native WasmGC is a
separate subsystem.

This directory contains the expanded [finite model](MovingEpoch.tla), its
[case manifest](checks.json), and [frozen-input runner](check.py). Runtime code
implements the protocol described below; the model is separate evidence about
its ordering requirements, not a proof of the Rust implementation. Native test
qualification is reported in the [runtime report](../../../../docs/shisoft/2026-11-10-moving-offset-gc.md).

## Admission and retained E

The production strategy moves the **whole current persistent survivor graph**,
including every persistent parent and durable root. It does not select individual
objects to move while leaving their incoming physical references unchanged.
The common collector first completes retained-E tracing and cleanup. Only then
does the moving phase acquire its own exclusive GC admission; an unfinished
capture, tracing cycle, or maintenance replay prevents entry.

Admission requires checked native storage in one region, exactly one attached
Store, quiescent guest execution, and no active or suspended transactions or
active MVCC snapshots. Store attachment is frozen across the marking-to-moving
handoff. With MVCC, the GC barrier and full rebase validation precede movement;
relocation does not create an application commit or change object versions.
This schema-6 implementation used exclusive offset tracing. An incomplete
root inventory or unsupported execution state is an error.

The model also exercises a protocol that preserves pinned historical graphs.
That broader case does **not** enable movement with active snapshots in this
production strategy. Production waits for the retained-E readers to be gone and
moves the closed current graph under continuous exclusion.

## Publication protocol

1. Read the selected control authority and enumerate current survivors with
   exact physical provenance. Authenticate their storage incarnation, region,
   offset, allocation generation, identity, record version, layout, and full
   record checksum.
2. Reserve every destination before serializing any edge. Build a temporary
   old-physical-reference to new-physical-reference map, then copy complete native
   records and rewrite every persistent field through that map. Cycles and
   aliases therefore resolve without an identity-based address lookup. Missing
   children, mismatched cached identities, overlaps, or invalid destinations
   reject the transformation.
3. Transform the complete durable physical-root inventory. Write the graph,
   validate native readback and the transformation proof, prepare RAM metadata
   installation and root fixups, and reserve the complete control publication.
   Make data and all control carriers durable before the seal.
4. While roots remain stopped and admission remains held, publish the **main
   control seal**. This is the sole durable selection point for the moved graph
   and its complete physical-root cohort. There are no independent ordinary
   root publication points before the seal. Recovery selects the old authority
   before it, or the complete new authority after it, rather than a mixture of
   old and new root slots.
5. Verify the selected head semantically, install the prepared object/directory
   metadata, and apply the prepared RAM root replacements. The physical-word
   root adapter covers host/instance roots, workspaces, and supported native
   stack slots; persistent words absent from the prepared map are rejected.
6. Drop displaced backing owners outside installation locks, retire obsolete
   source/control history under the same exclusion, and only then reopen
   transaction admission. Subsequent checkpoints carry the selected provenance
   so reclamation of original evidence does not erase authority.

The temporary physical map is preparation/install state, never a live resolver.
Logical identity, record version, type/layout, scalar bytes, cached child IDs,
and root publication versions are preserved. Changed physical words can change
full-record CRCs. A nonrecursive semantic digest binds unchanged record content
and each referenced child's identity **and version**, allowing cycles and
distinct historical versions of the same identity without collapsing them.

## Direct references and durable format

Persistent references are actual 64-bit native file offsets qualified by the
allocation generation:

```text
raw = (generation << 51) | file_offset | 2
file_offset: four-byte aligned, at most (1 << 51) - 4
generation: 13 bits, at most 8191; exhaustion must not wrap
```

Decode the low two bits before interpreting high handle tags: persistent
generations may set either high bit. The raw word is relative to an explicitly
admitted source address space; it does not itself encode the incarnation or
region. Production binds that context to the native storage incarnation and
checks the single-region restriction, live block generation, ranges, record
headers, and source leases before reading payloads. Native records retain their
four-byte alignment and existing 20-byte value slots.

Durable object reference slots use strict tag 9: the low word is the physical
reference and the high word is `ObjectId + 1`, cached solely as identity metadata.
Null uses two zero words; canonical inline i31 leaves have no cached identity.
Durable root slots are 16 bytes, containing the raw word and cached identity.
Resolution checks a referenced child's actual header identity. Store-local
volatile/extern handles are not accepted as durable graph edges.

ObjectTable, heap, and directory metadata remain for identity, concurrency
control, permissions, GC bookkeeping, and RAM installation. Persistent address
resolution reads the selected physical record through the admitted source; it
does not resolve an ObjectId through that metadata or scan for a matching object.

Moving builds select their own **control schema 6**: `GCSL0006`, `GCCR0006`, and
the moving v6 digest domain. Its ten carrier classes are `Copy`, `Global`,
`Table`, `Size`, `Cut`, `Floors`, `CaptureContract`, `Move`, `PhysicalRoot`, and
`MovingEpoch`. This is a clean format boundary with no backward compatibility
reader or logical-ID fallback. It is distinct from nonmoving offset schema 5
and stable-name relocation formats; old tag-5 durable references and old
eight-byte root encodings are not accepted as this format.

## Failure and work boundaries

Decoded descriptors alone do not authorize installation or retirement. Producer
validation constructs an opaque proof from native readback and selected source
authority; cold recovery constructs carried authority only from the selected
main seal, validating the current closure, physical roots, and semantic digests.
Cold admission need not read obsolete source bodies, which may already have been
retired or reused at a different generation.

An uncertain write, failed selected-head verification, failed installation, or
blocked retirement fails closed. The runtime retains pending publication or
retirement state and requires storage reopen/recovery before ordinary execution
can resume. It does not roll back a potentially selected seal or resume with
partially rewritten roots. Prevalidated RAM assignments are prepared before
publication; semantic readback after the seal remains fallible and may allocate.

`max_slices` bounds the common marking/maintenance slice work described by the
GC configuration. The final full-graph moving epoch is synchronous and outside
that limit, including reservation, graph transformation, control preparation,
publication, and retirement. It retains graph-sized buffers and a relocation
map. This feature makes no bounded-pause or fixed-memory guarantee; Store root
enumeration, recovery, and MVCC rebasing also have their documented exclusions
from the slice limit.

## Frozen finite-model results

The frozen run matched all **18 cases**. Both safe runs exhausted their queues:

| Configuration | Generated states | Distinct states | Outcome |
| --- | ---: | ---: | --- |
| [SafeQuiescent](SafeQuiescent.cfg) | 404 | 208 | All configured invariants hold |
| [SafePinnedHistory](SafePinnedHistory.cfg) | 917 | 442 | All configured invariants hold |

The other **16 cases** produced their specified counterexamples. They cover
identity-based version collapse, omitted parents/RAM/volatile roots, scalar
rewrites, partial seals, premature retirement/resumption, ignored or root-only
pins, lost authority, pre-seal root publication, premature sealing or missing
carriers, generation-blind address reuse, and dropped cumulative provenance.
The exact expected invariant for each fault is recorded in [checks.json](checks.json).

The [checked-in evidence](evidence/report.json) contains the report and compressed
logs. The original frozen evidence is in
`~/.cache/wasmtime-moving-epoch-tla-frozen/`: `freeze.json` hashes the captured
model/configurations/runner and TLC jar; `report.json` records outcomes and log
hashes. The checked-in model inputs match that freeze. The runner creates a
fresh evidence directory outside the checkout, for example:

```sh
python3 experiments/transaction-components/direct-offsets/moving-epoch/check.py \
  --output-dir /absolute/path/outside-checkout/fresh-moving-run \
  --jar /absolute/path/to/tla2tools.jar
```

This finite model includes two versions of one identity, current and historical
cycles, chunk-level pins, separate data/carrier durability actions, crash cuts,
RAM installation, address reuse at a new generation, and later authority carry.
It does not prove unbounded graphs, compiler stack maps, allocator exhaustion,
media behavior, arbitrary concurrency, or the native implementation. In
particular, the pinned-history safe case is model coverage rather than a claim
of production snapshot/interleaving support.

## Implementation map

- [Store collector selection](../../../../crates/wasmtime/src/runtime/store/gc.rs)
  and [moving coordinator](../../../../crates/wasmtime/src/runtime/store/transaction_direct_gc.rs):
  common-E handoff, attachment freeze, publication, root fixups, and retirement.
- [Moving admission/preparation](../../../../crates/wasmtime/src/runtime/transaction/state/direct_moving_gc.rs)
  and [region runtime](../../../../crates/wasmtime/src/runtime/transaction/region_runtime.rs):
  exclusive GC/MVCC admission, current sources, leases, and pending-state guards.
- [Physical graph transformer](../../../../crates/wasmtime/src/runtime/transaction/persist/direct_move_graph.rs):
  reserve-before-edge transformation, closure checks, and semantic validation.
- [Moving proof and wire records](../../../../crates/wasmtime/src/runtime/transaction/persist/direct_move.rs),
  [control publication](../../../../crates/wasmtime/src/runtime/transaction/state/control_capture/moving.rs),
  and [control codec](../../../../crates/wasmtime/src/runtime/transaction/persist/gc_control.rs):
  typed authority, schema 6 carriers, and the sole main seal.
- [RAM metadata installation](../../../../crates/wasmtime/src/runtime/transaction/direct_move_install.rs)
  and [root transformation adapter](../../../../crates/wasmtime/src/runtime/store/transaction_stack_roots.rs):
  exact physical-source validation and prepared replacements before resumption.
- [Selected-seal recovery](../../../../crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/control/semantic/direct_move.rs):
  current closure/digest validation and carried moving authority.
- [Raw reference codec](../../../../crates/wasmtime/src/runtime/transaction/direct_address.rs),
  [direct source reader](../../../../crates/wasmtime/src/runtime/transaction/persist/direct_address.rs),
  and [GC configuration](../../../../crates/wasmtime/src/runtime/transaction/state.rs):
  actual offsets, source pinning, and the synchronous `max_slices` boundary.

The [earlier direct-offset sidecar](../README.md) and
[nonmoving checkpoint model](../NonmovingCheckpoint.tla) provide related,
separate protocol coverage. Neither substitutes for this model or for native
runtime tests.
