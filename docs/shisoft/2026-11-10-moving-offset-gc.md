# Moving persistent GC with direct offsets

Follow-up: [relocation during unfinished E tracing](2026-11-10-moving-during-e-tracing.md)
adds an explicit checkpoint/rebind step and moving control schema 7. The source
commits and frozen results below describe the preceding schema-6 implementation.

`transaction-gc-offset-moving` now selects an exclusive moving collector for
native transactional offset references. It implies `transaction-address-offset`.
Without the moving feature, offset GC retains its nonmoving GCIP1 strategy.
The object-table configuration retains its existing collector.

```sh
cargo build --offline --locked -p wasmtime --features transaction-gc-offset-moving
```

The implementation is in commit `8bfbbbff37`; the qualification runner is in
`f3879cc25c`. The model and its frozen evidence are in `ddc2239757`.

## What happens during collection

1. The common collector completes retained-E tracing and cleanup. Store
   attachment remains frozen across the handoff to moving collection.
2. With no active transaction, guest frame, or MVCC snapshot, reserve fresh
   locations for the complete current survivor graph. Copy records sequentially,
   rewriting every persistent edge through a temporary physical relocation map.
   Cycles and aliases keep their identities; scalars remain unchanged.
3. Append the complete replacement physical-root descriptors and transformation
   evidence to the main control log. One final main seal selects the graph and
   roots together. No ordinary root publication precedes that seal.
4. Verify the selected authority, install prepared RAM metadata and live roots,
   then retire old storage. A crash before the seal recovers the old graph; a
   crash after it recovers the new graph. Later checkpoints carry the provenance
   needed after original records and evidence have been reclaimed.

GC preserves logical IDs, application record versions, durable root publication
versions, and application commit counts. Ordinary application updates can advance
those versions. The native tests caught and fixed a shared-runtime bug in that
path: field-only COW updates must republish roots from the runtime's committed
root map, rather than a stale or empty Store-local mirror.

References remain generation-qualified storage offsets. Live payload reads use
those offsets directly. RAM object/directory metadata still supports identity,
permissions, concurrency control, and installation; it is not the address
resolver. The temporary relocation map disappears after collection. No persistent
address directory or forwarding chain is introduced.

## Model and runtime verification

The [expanded TLA+ model](../../experiments/transaction-components/direct-offsets/moving-epoch/README.md)
matched **18 expected outcomes**: both safe configurations exhausted their
queues, at 208 and 442 distinct states; all 16 intentional faults produced their
specified counterexamples. The historical-pin configuration exercises a broader
protocol than the implemented no-active-snapshot admission. This is finite model
evidence, not a proof of the Rust implementation or storage hardware.

All **13 qualification runs passed**, with unchanged frozen source inputs.
The moving rows are selected supported suites; the table rows are complete
library suites.

| Configuration/check | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| default-full-library | 2,073 | 0 | 17 |
| table-mvcc-full-library | 2,213 | 0 | 18 |
| offset-qualified-library | 103 | 0 | 1 |
| offset-mvcc-qualified-library | 108 | 0 | 1 |
| offset-native-file | 2 | 0 | 0 |
| offset-mvcc-native-file | 2 | 0 | 0 |
| environ-native-stack-maps | 3 | 0 | 0 |
| environ-offset-stack-maps | 7 | 0 | 0 |
| cranelift-offset-stack-maps | 3 | 0 | 0 |
| moving-sv-qualified-library | 162 | 0 | 2 |
| moving-sv-native-file | 2 | 0 | 0 |
| moving-mvcc-qualified-library | 169 | 0 | 2 |
| moving-mvcc-native-file | 2 | 0 | 0 |

Exact commands, input manifests, compressed logs, and development failures are
in the [evidence index](component-evidence/2026-11-10-moving-offset-gc/README.md).

Native moving tests cover cyclic structs and arrays, aliases and host table
slots, volatile-only incoming references, application COW between collections,
consecutive collections without application commits, two cold reopens, actual
retired-block reuse at a higher generation, and rejection of corrupted scalar
and edge records. Twelve subprocess crash cases cover before-seal, after-seal,
after-RAM-install, and retirement boundaries across first, later, and volatile-root
collections. The ignored child entry is invoked explicitly by the crash matrix.

Compiled-frame root adapters are tested separately. The public persistent-GC API
continues to require quiescent guest execution; this change does not enable
moving collection from inside an active Wasm frame.

Astra reviewed the finite model and the publication, recovery, and RAM-install
paths. The review identified an incorrect reliance on `Arc` wrapper identity;
preparation now authenticates the complete physical backing range while retaining
resident wrappers for installation. Native tests also exposed a preparation
batch blocking its own exclusion transfer; the batch now holds an authenticated
preparation pin instead of weakening the general exclusion check. The bounded
re-review found no outstanding blocker for the exclusive profile.

## Limits

The moving phase requires one checked native region and one attached Store. It
runs after retained-E readers are discharged; transactions do not interleave
with offset GC. It works with either single-version transactions or MVCC, with
MVCC rebased under its GC barrier before movement.

The final full-graph move is synchronous, uses graph-sized buffers, and falls
outside `max_slices`. No bounded pause or bounded-memory guarantee is claimed.
An uncertain publication or cleanup failure blocks execution until storage is
reopened. Moving builds use control schema 6, with no backward-compatibility
reader for older control formats. Native WasmGC algorithms are unchanged.

The full historical offset-suite failure ledger remains in the
[earlier integration report](2026-11-10-offset-addressing-integration.md#historical-offset-failure-ledger).
The selected offset/moving qualification does not claim that complete suite or
every logging/concurrency-policy combination passes.
