# First direct-offset relocation: design and finite model

This sidecar models **genuine persistent storage-offset references**: a reference
directly selects a record, including after recovery. There is no persistent or
live object table, forwarding lookup, or live scan resolver. `Edges(p)` reads the
record at `p`; recovery may scan the append log to recognize a publication. This
is a proposed protocol, not production offset support or a Wasmtime proof. No
runtime code, native WasmGC changes, or scan policy changes are included here.

The subsequent [native Wasmtime integration](../../../docs/shisoft/2026-11-10-offset-addressing-integration.md)
implements the selected ABI and actual frame/host root adapters separately.
Its default offset GC uses exclusive nonmoving GCIP1 authority. The optional
`transaction-gc-offset-moving` strategy adds a final exclusive moving epoch;
see the [expanded model and implementation](moving-epoch/README.md). The original
sidecar below remains separate evidence rather than a proof of the Rust runtime.

## Safe first protocol

1. Stop every participating mutator at a safepoint, including host access and
   transaction writers; freeze the root inventory and selected object versions.
   Admission must already protect retained E and other transaction dependencies.
2. Enumerate **all** durable roots, retained E graph roots, live transaction slots,
   and live Wasm/host reference slots. Trace every reference field to a closed
   graph, with a temporary visited set to terminate cycles and merge aliases.
3. Reserve fresh offsets for the entire graph in a temporary RAM `old -> new` map
   before copying any edges. Append copies with every nonnull reference rewritten
   through that map. Do not mutate the old graph or resolve live loads by scanning.
4. Append a replacement descriptor containing the **complete durable root set**,
   including retained E. After all object and descriptor writes are durable,
   append an accepted publication footer selecting that descriptor as a whole.
5. While still stopped, rewrite every live transaction/Wasm/host slot. This first
   protocol then reclaims the old extent, discards all temporary tracing/mapping
   state, and resumes. It conservatively rewrites RAM before reclaim as well as
   before resume. Resume-before-rewrite is forbidden even if old bytes still exist.

A crash loses RAM roots and the temporary map. Before an accepted footer,
recovery selects the entire old durable graph; tentative objects/descriptors are
garbage. After the footer, recovery selects the entire new durable graph, even
if RAM installation or reclaim had not finished. It never accepts a root-by-root
mixture. Reclaim is authorized only after durable publication; obsolete extent
release is an abstract action here, not a modeled allocator metadata write.

All modeled persistent writes append one record to the same ordered log: objects,
then descriptor entries, then footer. No old record is overwritten. Offsets are
abstract record positions (old segment `1..6`, fresh append region starting at
`101`), not a proposed byte layout. Object records contain references and no
logical identity field. `ghostId` is verification-only correspondence; actions do
not read it. The temporary relocation map supports this one stopped move and is
discarded on completion/crash, never used as a normal reference resolver.

## Reusable GC/addressing contract recommendation

Keep GC admission/version retention separate from addressing. Share read-only
tracing and durable publication, with an **associated relocation strategy**;
reference rewriting is a separate extension (interface sketch only):

```text
GcAddressing:
  type Strategy: RelocationStrategy
  trace_object_references(record, visitor)                 // read-only
  trace_roots(stopped_world, visitor)                      // read-only
  admit_move(root_inventory, stopped_world) -> MovePermit<Strategy> | Nonmoving
  publish_complete(Strategy.Prepared, sequential_writer) -> DurablePublication

RelocationStrategy:
  type Prepared
  prepare(permit, trace, placements, sequential_writer) -> Prepared
  install_live(permit, prepared, DurablePublication) -> LiveInstalled

DirectReferenceRewriter:                                   // offset strategy only
  rewrite_copied_fields(record, old_to_new)
  rewrite_durable_root_descriptor(root_inventory, old_to_new)
  rewrite_live_roots(WritableRoots, old_to_new)

WritableRoots:                                            // separate extension
  visit_writable_slots(stopped_world, visitor)
```

| Associated strategy / admission result | What relocation changes |
| --- | --- |
| `TableMappingRelocation` | Stable IDs remain in copied objects and roots. Prepare/publish location mapping updates and install RAM table mappings only. |
| `DirectOffsetRelocation: DirectReferenceRewriter` | Rewrite copied fields and the complete durable/E descriptor; install live offsets through `WritableRoots`. No object table is created. |
| `Nonmoving` | Pin/retain the affected storage and preserve references; do not advertise moving support. |

The object-table adapter implements common tracing/publication and associates
`TableMappingRelocation`. It **does not implement a rewrite function/subroutine**,
`DirectReferenceRewriter`, or `WritableRoots`: no inherited rewrite requirement
and no dummy/noop stub. Common tracing exposes reference values, not mutable
slots. Its strategy's `prepare` and `install_live` concern mappings only.

Only `DirectOffsetRelocation` implements `DirectReferenceRewriter`; its move
permit carries the `WritableRoots` capability and complete frozen inventory.
Strategy-specific requirements belong in that permit, not shared writable-root
arguments that the table adapter would have to fake. GC supplies the stopped-world
token, trace and temporary placements/map; each strategy owns its preparation and
live installation. Common publication durably selects the complete prepared
authority (mapping updates or rewritten roots). GC requires both
`DurablePublication` and `LiveInstalled` before this protocol's reclaim/resume.
The model checks direct relocation and fallback, not the table strategy or an
implemented interface.

Direct movement requires a complete, identifiable **and writable** root/field
inventory, stable root lifetimes while stopped, and exclusion of concurrent
access and escaping raw offsets. Stable-ID table movement needs complete tracing
and writable mappings, not writable reference slots. Inventory must cover
transaction overlays/in-flight roots, every retained E graph, durable catalogs,
globals, stacks, host handles and other relevant reference-bearing locations.
Unenumerable external raw roots deny moving and force `Nonmoving`; pin the entire
possibly referenced closure/store when unknown roots prevent a narrower pin set.
Nonmoving collection does not authorize reclaiming objects whose unknown roots
cannot be traced. The modeled fallback performs **no writes, movement or
reclamation**.

The sibling [offset-store](../offset-store/src/lib.rs) crate now implements a real
disk-backed GC relocation harness. Its common `Addressing` trait associates a
`GcRelocation` strategy whose `prepare` returns `PreparedCopy` with optional
`RootChanges`. The table strategy copies records unchanged and returns `None`;
only the offset module uses `DirectReferenceRewriter` on its temporary `CopyPlan`
to produce rewritten records and root patches. Typed, tracked host cells provide
the writable-root capability; the named `WritableRoots` interface above remains
a recommendation, not an existing harness trait. The prototype initializes an
immutable graph, changes roots/retained E, and relocates through GC; it has no
application field-update transaction API.

Harness implementation and qualification belong to that separate crate; this
sidecar retains its finite model evidence. Tracked cells do not establish
production raw-Wasm stack integration. No raw Wasm stack-map enumeration/rewrite
or native WasmGC changes are implemented here; symbolic Wasm slots in the model
represent a capability that future integration must supply before moving.

### Recovery authority: read-only follow-up

Source review on 2026-11-10 confirms the two reported recovery issues are
addressed in [storage.rs](../offset-store/src/storage.rs). Recovery validates the
selected graph first, opens the journal, truncates an incomplete tail if needed,
and **always syncs the journal before deleting obsolete extents**. A complete
checkpoint readable after process death can still be dirty in page cache;
recovery must stabilize its authority even when no truncation is necessary.
Every interrupted recovery must repeat that ordering. The model's accepted
footer already assumes durable authority; reading a valid frame alone does not
establish that assumption for the file-backed implementation.

A bad-checksum frame falls back only when it ends exactly at EOF and a preceding
valid checkpoint exists. That preceding graph is validated before any mutation.
Internal corrupt frames, absence of a complete checkpoint, and a missing selected
old heap still refuse recovery without cleanup. The generic
`recovery_stabilizes_checkpoint_before_reclaim` regression checks that the old
heap survives failure at the first recovery event; the old ordering would delete
it first. `full_length_torn_tail` checks fallback and journal repair for both
addressing policies. These tests were inspected read-only, not executed in this
follow-up; parent qualification runs remain separate from the unchanged TLC
evidence below.

## Model bounds and assumptions

[DirectOffsets.tla](DirectOffsets.tla) has one frozen graph: five live objects,
one unreachable self-cycle, two fields per object, three durable slots (a root,
its alias, and E), and three RAM slots (`Tx`, `Wasm`, `Host`). Object 1 has two
edges to 2; 2 links back to 1 and itself. E/Wasm/host each reach a distinct object
and share that cycle. Destination assignment explores all 120 permutations of
the five live objects. There is one relocation and at most one crash, including
cuts between descriptor entries, after publication and after reclaim.

Initial storage is valid; layouts/reference fields are known, object contents
and transaction versions cannot change while stopped, and accepted append records
are durable and indivisible. An incomplete/unaccepted footer is represented by a
crash before `Publish`; a complete accepted footer selects all preceding entries.
Implementing this requires a validated complete descriptor/footer, persistence
ordering and torn-record rejection. The model does not prove checksum/sector
atomicity, flush behavior or a concrete crash-safe file format. `TornPublish`
deliberately violates whole-descriptor selection by exposing individual entries.

This is a finite safety exploration with terminal states and stuttering, no
liveness/fairness theorem. It omits repeated moves/crashes, writers/MVCC/logging
choices, multiple E versions, weak references/finalizers, allocation failure,
extent reuse/ABA, physical source authorization and native Wasm stack maps.
Unregistered or stale escaped offsets cannot be made safe by ghost identity;
future integration must prevent those escapes or pin their storage. No general
heap bound, performance result or proof about current Wasmtime follows.

## Reproduction and evidence

Run from the worktree root; the output directory must be fresh and external:

```sh
python3 experiments/transaction-components/direct-offsets/check.py \
  --jar /home/shisoft/.cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar \
  --output-dir /tmp/direct-offsets-tlc-20261110-verified --timeout 60
```

The jar location comes from the existing `../models/check.py`. The runner freezes
the model/configs/manifest/runner and jar outside the checkout, records input/log
SHA-256 hashes, exact Java commands, exit codes and generated/distinct/queued
counts, and rechecks frozen inputs. Safety cases require an exhausted queue and
exit 0; controls/witnesses require exit 12, the exact invariant and ordered trace
events. Parser failures, timeouts or unrelated violations cannot pass the gate.

The checked run used TLC 2.19 (2024-08-08), OpenJDK 25.0.4.1, one worker, seed 1,
fingerprint 0 and a 512 MB heap. External raw logs, frozen sources and TLC states
are at `/tmp/direct-offsets-tlc-20261110-verified`. Portable report/freeze and
compressed full traces are in [evidence/](evidence/).

All **21 outcomes matched**: three exhaustive safety cases, thirteen intentional
faults and five reachability witnesses. Counts and failing invariants follow;
fault/witness searches stop at the counterexample and are not exhaustive.

| Configuration | Generated / distinct | Result |
| --- | ---: | --- |
| Safe | 5,619 / 5,084 | All 16 safety invariants; queue empty |
| NoStackMaps | 6 / 5 | Safe nonmoving fallback; queue empty |
| UnrewriteableRoots | 6 / 5 | Safe nonmoving fallback; queue empty |
| SkipEdge | 4,060 / 3,765 | `RewrittenEdgesClosed` |
| SkipDurable, SkipE (each) | 4,060 / 3,765 | `PublicationComplete` |
| SkipTx, SkipWasm, SkipHost (each) | 4,420 / 4,125 | `RamRewritten` |
| MissE, MissWasm, MissHost (each) | 761 / 690 | `PublicationComplete` |
| EarlyReclaim | 1,061 / 1,006 | `ReclaimAfterPublication` |
| EarlyResume | 4,421 / 4,126 | `RamRewritten` |
| TornPublish | 3,100 / 2,925 | `OldSelectionBeforePublication` |
| IgnoreCapability | 4 / 4 | `MovingRequiresCapability` |
| CompletedMove | 5,140 / 4,725 | Full rewrite, reclaim, map discard, resume reached |
| UnpublishedRecovery | 3,702 / 3,407 | Partial descriptor rejected; old graph recovered |
| PublishedRecovery | 4,782 / 4,486 | Published new graph recovered |
| RetiredRecovery | 5,381 / 4,965 | New graph recovered after old extent reclaimed |
| PinnedFallback | 4 / 4 | Missing-stack-map fallback reached |

`Skip*` omits a field/root from rewriting; `Miss*` omits a root category from
discovery. The safe witnesses also check all safety invariants before reaching
their deliberately negated target. Counterexample traces identify the omitted
slot/edge and the publication, reclaim or resume boundary that exposes it.
