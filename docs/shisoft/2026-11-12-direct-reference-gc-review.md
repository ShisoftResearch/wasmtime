# Direct references: correcting the read-path interpretation

Research and Astra review, 2026-11-12. Inspected local source: `ef7606ae4f`.
This is a research finding and candidate contract, not a model-checked or
implemented replacement. The existing benchmark measurements remain valid.

## Finding

Our profile measures the cost of our current storage-reader API. Per-record
source leases, repeated framing authentication and mapped-copy locks are not
inherent requirements of a managed direct reference. The preceding explanation
conflated a necessary property (safe reference lifetime) with one implementation
of that property (registering a separate lease on every resolution).

A collector can establish reference validity through allocation, roots and
mutator/collector coordination, then permit cheap accesses within that contract.
Passing the existing models establishes safety of the checked protocol within
those models; it does not establish that per-use admission is necessary or cheap.

## What other collectors establish

| Implementation | Relevant mechanism and evidence |
|---|---|
| HotSpot compressed references | Object references can encode heap offsets decoded through scaling/base arithmetic. Offset representation itself does not require an allocation-registry lookup. This is a representation analogy, not a persistent-recovery protocol. [Oracle VM documentation](https://docs.oracle.com/en/java/javase/24/vm/java-hotspot-virtual-machine-performance-enhancements.html). |
| G1 | Evacuation copies live objects and adjusts references during collection pauses. Root processing and remembered sets arrange reference updates at collection boundaries. [Oracle JDK 25 G1 documentation](https://docs.oracle.com/en/java/javase/25/gctuning/garbage-first-g1-garbage-collector1.html). |
| ZGC | Its load-barrier code checks pointer metadata and immediately returns a decoded address on the fast path. Relocation/remapping and optional reference healing belong to the slow path. [OpenJDK barrier source](https://github.com/openjdk/jdk/blob/master/src/hotspot/share/gc/z/zBarrier.inline.hpp). |
| Shenandoah | Its maintainer describes moving barriers from repeated object-use sites to reference-load sites, eliminating primitive-field read barriers. Current strong-reference barrier code skips relocation work when forwarding/collection-set conditions do not require it. [Maintainer explanation](https://developers.redhat.com/blog/2019/06/27/shenandoah-gc-in-jdk-13-part-1-load-reference-barriers), [OpenJDK source](https://github.com/openjdk/jdk/blob/master/src/hotspot/share/gc/shenandoah/shenandoahBarrierSet.inline.hpp). |
| MMTk | A mutator context holds thread-local allocation/barrier state, with VM-side fast paths recommended. Its collection interface explicitly arranges mutator suspension and root scanning. [Mutator interface](https://docs.mmtk.io/api/mmtk/plan/mutator_context/struct.Mutator.html), [collection interface](https://docs.mmtk.io/api/mmtk/vm/trait.Collection.html). |

The local Wasmtime copying path provides a useful comparison too:
`crates/cranelift/src/func_environ/gc/copying.rs` relies on stack maps and
collection boundaries; ordinary `translate_struct_get` in `gc.rs` computes a
checked field address and emits the load. This illustrates GC lifetime
coordination outside each field access. It does not establish our transactional
visibility semantics or predict our future performance.

## Where our implementation differs

`state/direct_chain_read.rs` enters User admission, constructs a read scope,
resolves/pins the receiver and selects a visible version for each read operation.
Identity and permission helpers can independently resolve the same receiver.
`user_read.rs` amortizes immutable checks only within that short operation.

`SourceLeaseRegistry::acquire` takes a registry mutex, checks retirement intents
and allocates a registry slot; the caller also holds the admission interlock.
However, ordinary source retirement (`region_runtime.rs::lock_source_maintenance`)
already requires exclusive GC admission and zero active User guards. For a read
entirely contained in that admitted interval, an additional per-record lease
duplicates the lifetime exclusion. This observation does not authenticate a
forged/stale offset or authorize reading a quarantined source. Such admission
obligations must be established at the appropriate boundary.

Independent leases remain important for host/retained pins that outlive a
mutator interval. Removing those guards globally would be incorrect.

`FileBackedMapping::with_mapped_slice` additionally takes backing-byte and local
mapping locks. These cover actual concerns: mapping growth/remap, byte-copy
synchronization and mutation. A GC lifetime guard alone does not establish
mapping stability or a sound Rust byte-access contract.

## Candidate: admitted receivers within bounded execution segments

The architectural target is a managed mutator fast path, rather than a fresh
storage admission on every scalar use. Preserve physical offset addressing.

1. At segment entry, establish collective User admission and bind the storage,
   topology epoch and transaction context. Authenticate unknown/recovered/host
   references on their admission path.
2. At reference or permission acquisition, establish an internal receiver
   capability: original physical anchor, selected physical body, type/bounds,
   transaction/snapshot identity, topology epoch and workspace generation.
   Carry offsets initially and retain mapped-copy locks. The capability is not
   an ObjectId-to-address directory.
3. Scalar uses of a valid capability perform the required transaction and
   bounds checks and payload access. They avoid a new source lease and repeated
   immutable-header/membership authentication. Reference-valued loads acquire
   an admitted receiver when required; stale/unknown cases take the slow path.
4. At a bounded safepoint, finish callbacks, invalidate derived capabilities and
   expose the complete root inventory before releasing collective protection.
   Eligible maintenance then rewrites roots/installs topology under its proper
   authority. Resume reacquires the new epoch/view and reconstructs capabilities.

A capability may initially bridge adjacent cast/get helpers through mutator-local
state; compiler-carried values offer a cleaner eventual implementation. Fusing
one adjacent pair alone is an incremental optimization, not the full GC contract.

Do not hold exclusive admission for an arbitrarily long transaction: that can
starve reclamation. Poll coverage must include loops, allocation slow paths and
blocking/host transitions. Merely adding a poll somewhere does not establish a
latency bound.

## Obligations that must remain separate

**GC lifetime and transaction visibility.** Moving an object preserves its
logical version. Publishing another transactional version changes visible data.
A GC epoch or good-reference tag cannot certify MVCC visibility or replace the
selected concurrency-control policy's conflict checks. Preserve the original
anchor separately from an MVCC-selected historical body; do not heal a durable
reference to whichever historical version happened to satisfy one snapshot.
Workspace writes, aborts and transaction boundaries invalidate affected receiver
capabilities. Snapshot-stable selection is a theorem to prove before caching it.

**Mutator yielding and snapshot quiescence.** Existing
`mvcc/coordinator.rs::begin_gc_barrier` rejects active snapshots and pending
commits; moving-maintenance entry points use this barrier. Releasing a User guard
alone does not make all mid-transaction maintenance legal. Snapshot-preserving
relocation/reclamation needs an explicit protocol for retained history/E and
publication. This is an existing admission constraint, not evidence that all
tracing is blocked by snapshots.

**Roots.** Mid-transaction safepoints must expose exact physical words in guest
stack/register spills, host roots, globals/tables, workspaces, staged reference
fields, pending publication plans and temporary runtime state. Existing 64-bit
transaction stack maps are useful infrastructure, not proof that every proposed
new safepoint has complete root coverage. An unsupported suspended frame blocks
relocation eligibility. Resume cannot keep an unregistered derived address.

**Mapping and data races.** Initially retain the mapped-copy locks. Holding the
backing-byte read lock for an entire transaction could block its own writes;
dropping it exposes remap and byte-access hazards. Faster native dereferences
need a stable mapping/view contract and safe concurrent accesses. Existing
four-byte-aligned forwarding cells cannot simply be read as aligned AtomicU64s.

**Recovery.** Reconstruct and authenticate selected storage topology before
mutator admission. Process-local receiver capabilities do not survive recovery.
Durable publication, retained-history authority and safe reclamation ordering
remain necessary even when ordinary scalar reads become cheap.

## Required next checks

Before implementation, model collective enter/yield/resume versus retirement;
root completeness and moving installation; capability invalidation versus reuse;
trap/abort/suspension/reentry; concurrent publication; snapshot/history retention;
single-version conflicts; read-your-writes invalidation; and mapping stability.
Include negative controls for early quiescence, omitted roots, stale capabilities,
stale single-version selection and incomplete relocation. Check progress/poll
obligations as well as safety. Compare candidate protection strategies; do not
infer performance optimality from one safe model.

Astra reviewed both the architectural correction and the bounded-segment
candidate. No runtime edits, new models, tests or benchmarks were performed for
this review. The previously measured gains describe the existing safe reader,
not a lower bound on direct-reference cost.
