# Offset forwarding chains: source integration requirements

This is a design investigation against `19e61eb2c9e9755090fd7dffa9d116f437dd069f`.
No runtime code has changed. The separate
[model directory](offset-forward-chain-model/README.md) records the candidate
protocol and its bounded checks. Passing a model does not qualify the Rust
implementation or a hardware power-loss protocol.

## Required component separation

| Addressing | Visibility | Object-version representation required by this investigation |
| --- | --- | --- |
| Object table | Single version | Existing object table; no forwarding chain. |
| Object table | MVCC | Existing object table and existing MVCC object history; no offset forwarding chain. |
| Persistent offsets | Single version | Offset forwarding chain for finding the current committed object from an older reference. |
| Persistent offsets | MVCC | The same physical object-version chain supplies addressing and snapshot selection; do not keep a second cloned-payload MVCC object history. |

The sharing requirement concerns transactional object payloads. MVCC snapshot
registration, commit outcomes, conflict rules, and histories for linear memory,
globals, tables, and their sizes still have their own responsibilities. Volatile
objects need an explicit history path until they acquire durable storage; a
persistent-offset codec must not invent persistent addresses for them.

Promotion is also distinct from an ordinary persistent-object update: replacing
a transaction-local handle with its first durable offset can still require the
existing typed-root fixups. Avoiding cascading copies on later updates does not
remove that initial representation change.

The existing `transaction-address-offset` feature selects the offset ABI. The
new chain module must be excluded when that feature is absent. Object-table
builds must neither allocate link metadata nor invoke forwarding traversal.
There is no requirement to read the old persistent offset format.

## What the source does today

- [Graph closure](../../crates/wasmtime/src/runtime/transaction/state/direct_refs.rs)
  adds all other current persistent structs and arrays to a publication batch,
  then closes the persistent roots against coherent shared authority.
- [Graph serialization](../../crates/wasmtime/src/runtime/transaction/persist/direct_graph.rs)
  reserves destinations and rewrites edges using a temporary identity map.
  This is the source of ordinary-update pointer cascades.
- [Physical reads](../../crates/wasmtime/src/runtime/transaction/persist/direct_address.rs)
  pin the addressed storage generation, validate the record, and cross-check a
  reference's cached identity. This path does not use an identity directory to
  find a payload. Traversal must preserve those checks at every hop.
- [Direct reads and write preparation](../../crates/wasmtime/src/runtime/transaction/state/direct_refs.rs)
  currently obtain logical visibility through the selected visibility policy.
  Offset resolution and snapshot selection are not yet one operation.
- [MVCC object history](../../crates/wasmtime/src/runtime/transaction/mvcc/domains.rs)
  is a `BTreeMap<ObjectId, VersionChain<ObjectPayload>>` holding cloned payloads.
  [VersionChain](../../crates/wasmtime/src/runtime/transaction/mvcc/version_chain.rs)
  is a newest-first RAM `VecDeque`; it is not a persistent offset chain.
- [Commit publication](../../crates/wasmtime/src/runtime/vm/libcalls.rs)
  publishes durable authority separately from the runtime MVCC commit record.
  `publish_mvcc_record_and_cleanup` calls `pending.publish()` to obtain the
  snapshot timestamp. A per-object record version is not that timestamp.
- [Root installation](../../crates/wasmtime/src/runtime/store/transaction_stack_roots.rs)
  prepares stack, host/instance and workspace replacements before durable
  publication, then applies them while execution remains stopped.
- [Moving admission](../../crates/wasmtime/src/runtime/transaction/state/direct_moving_gc.rs)
  currently requires no active or suspended transactions and performs a full
  MVCC rebase. Supporting a move with active old readers would be a further
  change, not an existing capability to assume.
- [The retained GC view](../../crates/wasmtime/src/runtime/transaction/retained_view.rs)
  reads an immutable E inventory without consulting current application
  visibility. It must not start tracing the latest graph merely because a
  successor was appended after its cut.

## Obligations for the proposed replacement

### Ordinary updates and reads

Publishing a new version of a child must leave its unchanged parents, roots
and existing typed aliases valid. A read starting from an old physical alias
must find the latest committed version allowed by its snapshot, without a live
storage scan or an ObjectId-to-latest-address directory. A read starting from a
newer alias with an older snapshot must either reach the visible predecessor
or report that the object did not yet exist. A forward-only list is insufficient
for the latter case without an additional navigation rule.

Read-your-own-writes still uses the transaction's workspace. Following a
physical chain must not bypass permissions, writer conflict handling, object
identity checks, or the transaction's visibility policy. A physical generation
identifies an allocation lifetime, not a logical object version or commit time.

The small publication model gives each transaction the same object write set.
Its global observed-commit test represents a conflict on that common footprint;
it is not permission to abort a native transaction merely because an unrelated
object committed. Native preparation must retain the selected concurrency policy
and validate the actual footprint while refreshing physical tails under the
publication guard. Serializing link installation and changing conflict semantics
are different choices.

### Publication, aborts and recovery

All versions written by one transaction must share its outcome. Installing
one object's successor cannot make that object committed while another object
in the same transaction still appears uncommitted to the same snapshot.
Competing writers must not overwrite each other's successor link. Aborted
or crash-incomplete candidates must not hide a later successful update.

If a later version's predecessor is an aborted record, that predecessor still
has a navigation role. Existing abort cleanup and recovery filtering must not
discard it as ordinary uncommitted payload garbage. Keeping it invisible to
application reads is different from making it unavailable to chain traversal.
The candidate model conservatively retains such records until safe shortening.

Specify the exact authority for link installation and repair: durable record
bytes, link intent, transaction decision and visibility time are distinct facts.
Recovery may reconstruct state by scanning storage, as already required by the
project; live reads must use offsets and links. Reconstructible RAM bookkeeping
must not silently become a second address-resolution table.

Any mutable successor cell needs a defined atomicity and persistence protocol.
Its placement and integrity protection must be compatible with immutable record
validation. A model that treats a cell write as indivisible must name that
implementation premise; it has not proved byte-level torn-write handling.
Adding a link to an old record introduces a random metadata write, even when
the new object and publication records are appended sequentially.

The current codec permits four-byte-aligned record offsets. That is not an
eight-byte atomic-cell alignment guarantee. A new offset-only record envelope
must establish the alignment of any atomically accessed link cell, or implement
and check a different publication encoding. Extending that envelope need not
change the 64-bit reference word or add fields to the object-table record format.

### GC and the shared MVCC chain

Retaining an old payload for a snapshot, retaining a forwarding route for an
alias, and retaining E's exact graph are separate reasons to keep storage.
An old payload becoming invisible does not prove that its physical record can
be reused. Link shortening and physical relocation need their own publication,
root/edge repair, source-pinning and crash-recovery rules.

Offset+MVCC should select a physical version and project its payload rather
than append the same object payload to the existing RAM object history as well.
The coordinator and non-object histories remain shared MVCC infrastructure.
Pruning must account for active readers, in-flight hops, GC's retained cut and
old physical references; a timestamp horizon alone cannot certify reuse.

A guard covering one pointer walk is not a replacement for an MVCC transaction's
snapshot registration between reads. The first implementation should retain
the current conservative moving-GC admission until snapshot lifetime and reader
protection are explicitly bound to a more permissive protocol.

The application-facing selection operation should have one result: a pinned,
validated physical version and its logical identity. Latest-committed and MVCC
snapshot reads should use the same traversal machinery with different selection
rules. E reads instead select the exact retained version from their inventory;
they do not call a latest-version resolver. The protocol model must distinguish
these cases even if the final Rust method names differ.

## Native qualification required after a model is accepted

1. Build the four addressing/visibility combinations and check module exclusion.
2. Update one child with many unchanged parents; assert unchanged parent/root
   publication locations and stable aliases, including cycles and arrays.
3. Read from old and new aliases at old/current snapshots, including an object
   born after the snapshot and transaction-local writes.
4. Race conflicting writers and exercise abort followed by a successful update.
5. Publish multi-object updates and fault each durable publication boundary;
   recover repeatedly and compare values, aliases and transaction outcomes.
6. Trace E while commits append successors; verify that E's old edges survive
   and tracing terminates without chasing post-cut growth.
7. Prune, shorten and move chains while keeping old aliases; test storage reuse
   and generation rejection. Retain current exclusive moving admission until a
   separately checked protocol permits active readers.
8. Verify that offset+MVCC has one object-payload history, and that object-table
   builds retain their existing MVCC behavior without forwarding metadata.
9. Measure appended bytes, random link writes/flushes, traversal length, retained
   bytes, pauses and recovery work against the frozen eager-copy baseline.

These are implementation acceptance criteria, not a claim that native tests for
the proposed chain already exist or pass. The ongoing frozen Optane comparison
uses the existing eager-copy implementation and is not changed by this design.
