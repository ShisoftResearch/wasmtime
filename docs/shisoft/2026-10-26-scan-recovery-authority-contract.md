# Scan-recovery authority contract

Date: 2026-10-26. Status: proposed replacement protocol, requiring parent review
and a new independent formal gate before runtime changes. This document owns
no implementation or model. Inspection used worktree HEAD `7b1ecdfaef7e` and
the then-current working files; function names identify seams while the parent
removes the old directory implementation.

The [revised completion plan](2026-10-26-persistent-gc-completion-plan.md) is
authoritative: rebuild a **fully resident ObjectTable** from a durable storage
scan. Drop radix and all ObjectId-to-location checkpoint publishing. Do not add
object-table caching, partial residency, demand loading, fixed working-buffer
caps, or overflow spilling. Use simple collections, broad correctness tests and
measurements first. The resident table intentionally costs O(live objects);
recovery/GC temporary memory and retained history must also be measured, not
claimed heap-independent. Stable identity, transaction semantics, resumability,
reclamation and write-footprint goals remain requirements.

The frozen directory, cache and coupled-checkpoint TLA evidence is historical.
In particular, the independently passed coupled 38-check suite is not the
implementation gate for this different scan protocol. Preserve those artifacts
without reinterpreting their assumptions.

**No backward compatibility:** the active replacement format must reject old
storage. There is no legacy reader, migration/import path, dual-format codec or
fallback to an old directory/GCRL1 authority. The source inventory below describes
what must be replaced, not code to retain for compatibility.

## Minimum viable choice

Extend the existing committed GC-record path with **GCRL2**, a self-contained
copy-publication certificate. Its committed LP makes a verified destination
eligible under the **canonical original application publication identity**.
This transfers object-publication eligibility before the original LP, prior
copy proof or source bytes are removed. It is a semantic commit fact for a
physical copy, not a second lookup structure.

| Choice | Capability and cost | Decision |
| --- | --- | --- |
| GCRL2 on existing `TxLogEntryRole::Gc` | One committed certificate per accepted copy; preserves origin, logical contents and destination; scanner rebuilds the table. Reuse existing dependency flush/fence and GC LP path. | First protocol to model and implement after review. |
| Segment-replacement catalog | Governs whole input/output segment membership and can consolidate many kinds of authority, but introduces a catalog, replacement transactions and catalog recovery/compaction. | Defer. It is unnecessary to establish self-contained object-copy eligibility. |

There is **no durable object-keyed lookup root**, ordered locator table, radix
page tree, or floor-index root in this proposal. Object IDs in object records,
root values and copy certificates are intrinsic semantic identity. Do not write
an additional list of current ObjectIds and locations for startup convenience.
Keep only necessary proof records and existing record contents; derive lookup
and liveness in RAM on open.

GCRL2 does not, by itself, prove that an arbitrary hole in a transaction stream
is safe. The minimal companion for actual log-prefix retirement is a committed
**closed-prefix retirement receipt**, described below. It contains physical
stream boundaries and class-discharge information, not an object map. Retain
the relevant log blocks until that receipt exists. Arbitrary interior holes and
a general segment catalog are outside the first version.

## What the current implementation actually establishes

Paths below are relative to `crates/wasmtime/src/runtime/`.

| Existing seam | Observed authority / dependency |
| --- | --- |
| `transaction/persist.rs::TxCommitPublisher::{publish_object_publication_before_commit,publish_object_publications_before_commit_with_markers}` | Object bytes and their entries are provisional before the transaction's final LP. Batch publication flushes data before log entries; it does not make each object committed. |
| `TxCommitPublisher::publish_tmemory_undo_before_in_place_write` | Undo data and its log entry are flushed/fenced before the protected in-place write. An uncommitted transaction still needs rollback. |
| `TxCommitPublisher::publish_commit_lp_deferred_retirement` | Marks the exact last entry, flushes log, then fences. A returned error can follow durable commit; acknowledgement is not the LP. |
| `vm/memory/tmemory/durable_log.rs::{TxLogEntry,TxDataRecordHeader}` | The 32-byte log entry has role, version, transaction/commit metadata and data generation. The 24-byte data header has identity/version/layout/framing but **no application commit proof**. Roots use publication entries distinguished by logical domain; roles are not a separate object/root commit protocol. |
| `recovery/committed_scan.rs::CommittedStreamCursor` | Finds a final LP, then rereads the contiguous transaction. `Commit` establishes effects. Stream/region scoping matters; txid is not globally unique. Unresolved tails cannot certify a closed snapshot. |
| `recovery/closed_cuts.rs::ClosedLogPosition` | Exact incarnation/region/stream/block/generation/sequence/entry boundary plus closing txid. Validation currently needs the retained closing LP. Counts and append offsets are not substitutes. |
| `transaction/persist/gc_copy.rs::{GcObjectRecordRef,GcRelocationRecord}` | GCRL1 binds expected/replacement source identity, version, layout, length and checksum. It preserves contents but does not independently certify the original application's commit. |
| `recovery/relocations.rs::{RelocationIndex,RelocationScanCursor}` | GCRL1 redirects match an original publication address/generation, reject forks, and require a matching original LP or directory base. It cannot simply be used after both origin authorities disappear. |
| `recovery/object_index.rs::ObjectReplayBuilder` | Checks equal-version ordinary conflicts and ordered redirects before reading current sources. Highest version is used only after eligibility/provenance checks. Its directory base is currently part of that authority. |
| `recovery/directory_replay.rs` | Selects newest committed directory manifest before decode; skips covered object bodies before dereference. Roots/nonobjects and undo remain separate dependencies. Deleting the directory without replacing this role is unsafe. |
| `transaction/persist/gc_directory_retirement.rs` | Reclamation currently depends on a verified committed directory anchor. It retains cut-block dependencies and conservatively protects copy tails. That permission must be replaced before checkpoint publishing stops. |
| `transaction/region_runtime.rs::reserve_persistent_{root_versions,object_record_versions}` | Burns versions in process-local maps. There is no existing durable-before-return reservation-block guarantee. |
| `vm/memory/tmemory/block_region.rs::{gc_retire_generation,reusable_chunk_generation}` | Retirement excludes writable tails, checks generation/kind and fences metadata; reuse advances the generation. The current helper conservatively retains extents above 16 blocks. |

Both `CommittedStreamCursor::read_one` and `RelocationScanCursor` currently
require a sequence-zero start or explicit cut and contiguous sequences. They
reject unexplained gaps. A new scan must not silently disable those checks just
because a GCRL2 record exists elsewhere.

## Proposed GCRL2 fields and API

The names here are a format/API sketch, not existing Rust definitions. Choose
the binary framing only after the gate; use explicit schema/version dispatch.

```text
GCRL2 {
    schema, storage_incarnation, region,
    certificate_serial, gc_epoch,
    canonical_original: {
        application_stream, scoped_txid,
        final_lp: block, generation, block_sequence, entry,
        publication_position_or_ordinal,
        initial_data_reference
    },
    object_id, object_kind, logical_record_version,
    layout_identity, encoded_length, content_identity,
    expected_previous_source,
    predecessor_certificate_identity?,
    destination_source
}
```

Every source includes incarnation, region, extent/chunk, block generation,
offset and length. Layout identity must preserve the existing namespace/schema
meaning, not a process-local engine type index. Content identity covers the
complete logical record, including identity/header/layout agreement, not just
an arbitrary prefix. The integrity algorithm and corruption assumptions must
be explicit; a checksum alone is not commit evidence.

`canonical_original` always names the **first ordinary committed publication**,
not the previous GC copy. Its old address becomes a logical identity after
transfer; it is not a pointer recovery must dereference forever. Distinct
ordinary publications with the same ObjectId/version remain conflicts even if
their payloads compare equal. Exact duplicate replay of one publication is
idempotent. A copy may change physical placement only, keeping canonical origin,
ObjectId, kind, logical version, layout and content identity unchanged.

The predecessor identity and expected source let publication validate the
current chain and let recovery check retained predecessors for forks. They are
**not permanent physical dependencies** of an accepted successor. Otherwise
GCRL2 would merely reproduce GCRL1's unbounded origin-chain retention.

```text
prepare_copy(expected_full_table_winner) -> prepared_copy
copy_and_verify(prepared_copy) -> complete_durable_destination
publish_gcrl2(prepared_copy, destination) -> committed_or_uncertain
rediscover_certificate(exact_attempt_identity) -> absent | exact_commit | error
```

Preparation requires an eligible ordinary publication or an already committed
certificate. Under quiescent maintenance, publication revalidates that the full
table still has the exact expected origin/version/source; verifies complete
copy identity; flushes/fences destination and certificate data; then appends the
committed GC entry and flushes/fences its LP. Existing `append_gc_record` is the
starting durability mechanism. A complete copy extent, CRC, staged certificate
or uncommitted GC entry is not authority.

The existing provenance plumbing is insufficient: `CommittedScanEvent` exposes
`Begin.txid`, `Entry.position`, and `Commit.after`, but
`ObjectReplayBuilder::publication(entry)` currently retains only `TxLogEntry`.
Thread a complete origin envelope from the scanner, through candidate reduction,
into the recovered winner and resident publication entry. The GC publisher must
read that retained identity. Do not synthesize origin from object/version/current
source: source changes during copies, and those fields do not distinguish
ordinary publications. This adds RAM provenance to the fully resident table,
not a durable locator index. A record lacking the mandatory new-format provenance
must be rejected, not imported through an older authority.

On an uncertain result, keep source, destination and proof dependencies; stop
reclamation and rediscover the exact attempt. If committed, install its physical
source without changing logical identity/version. If absent, preserve the old
winner and its process-local version reservations. An unexpected or corrupt
result is an error. Do not delete a possibly committed destination or turn a
retry into a different ordinary publication.

For the first version, keep the existing same-incarnation/same-region copy
restriction. Cross-region publication needs its own coordinator/LP proof; the
current region-routing wrapper is not evidence of a new atomic distributed LP.

### Transitive example

Ordinary origin `O` publishes object 1/version 2 at `S0`. Committed certificate
`C1` binds `O`, expected `S0`, destination `S1`, layout `L` and content `H`.
`C2` validates committed `C1`, binds the same `O/L/H/version`, expected `S1`,
and destination `S2`. After C2 commits, recovery accepts C2 independently even
when O's LP, C1's proof bytes and S0/S1 have been physically removed and reused.
It validates S2, not the old addresses embedded in O/C1. A stale fork, changed
content or an ordinary origin O-prime cannot be accepted as that copy.

## Scan and root-trace recovery

Start from physical allocation metadata/incarnations and committed control
records. Discover and validate committed GCRL2 records **before any original
object payload dereference**. Missing/malformed committed certificate data is an
error, not permission to fall back to an older object value. Build simple RAM
collections of accepted proofs and ordinary transaction metadata; no new cache,
spilling or fixed buffer policy is required.

For ordinary logs, establish whole-transaction commit status and scoped
publication identity first. An object entry's retired data address may still
be useful as metadata identifying a certified origin. Do not call the old
payload-generation validator before joining it with the certificate evidence.
Nonobject records do not receive this object-only exemption.

Reduce **eligible** candidates by logical key/version. Check ordinary-origin
conflicts and copy-chain consistency, including retained older groups, before
discarding superseded candidates. A valid self-contained certificate can supply
a committed candidate whose original LP no longer exists. An orphan raw object
or GC copy contributes no candidate, regardless of its apparent high version.
Unpublished bytes must not seed recorded version/allocation floors either.

Recover persistent roots, layouts and linear-memory/undo outcomes from their
retained authorities. Settle required rollback and validate root versions and
complete root values. Then trace from the recovered roots through the selected
current object versions. Only a selected reachable object's bytes/layout are
materialized for graph traversal. A missing reachable winner is an error.

The final resident ObjectTable contains the resulting live identities and
their current sources/types/versions. It is complete before ordinary admission.
There is no runtime slot-miss recovery or hidden partial table. Root tracing
must visit all reference-bearing fields/arrays and applicable root classes;
unknown layouts, I/O errors and incomplete traversal are not evidence of death.

This ordering is essential for death: an older accepted version or certificate
for a dead ID can remain stored after a later copy is reclaimed. It must **not**
make that ID live merely by being the highest remaining version. Recovery may
ignore the missing body of a proven unreachable candidate; it must not read it
before tracing. A root clear is a root-state change, not itself proof that an
object is dead: other roots/edges may still retain the object. This first design
uses complete tracing rather than introducing durable per-object death maps.

After a completed collection removes an identity, normal publication/root APIs
must not resurrect it from old raw candidates. They validate against the full
current table or an admitted newly allocated/promoting object. Include host
aliases, volatile bridges, active/suspended workspaces and required MVCC versions
in the live-process trace/admission protocol. A raw source lease only delays
physical reuse; any observer allowed to follow logical references must be
excluded by maintenance or included as an appropriate root/snapshot.

## Retirement permission and remaining dependencies

Retain a needed latest certificate and its destination until a valid committed
successor independently replaces it, or completed liveness proves the identity
dead. A newer move must not require preserving every unrelated raw-copy chunk.
Keep the proof payload while any surviving GC log entry refers to it. Never
remove the current proof just because an older ordinary candidate still exists.

Before freeing/reusing source bytes, reconcile table source references and
exclude exact range/generation pins. Old aliases remain stable ObjectIds, not
old physical source bindings. A mapping `Arc` or a completed header checksum
alone does not authorize retirement. Retire only the expected generation;
advance persistent generation before reuse; fail on exhausted generations.

For **log-prefix** removal, use a small versioned GC control record, provisionally
`GC_TRIM_PREFIX`, through the existing committed GC role. It certifies exact
closed stream boundaries and that every transaction/role in the retired prefix
has a sufficient retained disposition. Publish its dependency evidence and
receipt before physical retirement. Retain a boundary block if still required
to validate a cut or to hold uncovered entries. A receipt must never certify a
raw append frontier or an unresolved transaction.

An object-only prefix can be discharged by retained certified winners plus
completed liveness for dead objects. That statement is checked over **all**
records/transactions in the prefix; one GCRL2 does not certify an entire block.
Receipt discovery must work without scanning through the prefix it authorizes
removing. Keep the receipt/control stream conservatively intact initially.
Recovery tolerates only retired prefixes explicitly covered by valid receipts;
it still rejects unexplained gaps, stale generations and split transactions.
Receipt/control-history compaction is a later measured issue, not a reason to
add an object/segment catalog now or claim total disk bounds already achieved.

**Required to finish the goal:** receipt and current GC-progress evidence must
itself have a self-contained replacement/rollover protocol. A committed successor
must preserve the retired stream intervals, sequence/transaction high-water
information, exact retained boundaries, required copy-proof dependencies and
current phase/cursor. Only then can older receipt/progress records and their
log blocks retire. Recovery must not walk an ever-growing chain of old control
records. This is open work within the goal, not work deferred beyond it. The
first conservative retained-control-stream implementation is only intermediate.
Model the replacement LP, lost acknowledgement, old-record removal and restart;
a compact collection of physical stream receipts/progress is not an object map.

| Record class | First-version retention rule |
| --- | --- |
| Mixed transaction containing object and root/nonobject entries | Keep the complete grouping/LP evidence and required nonobject payloads. GCRL2 replaces only object eligibility. No object-only cut frees the rest. |
| Roots, including empty replacements | Keep the current versioned root value and needed transaction evidence. Dropping an empty root can resurrect an older root set. |
| Layout/type metadata | Keep definitions needed by surviving live/required versions and validation; reject conflicting schema identities. GC copy headers do not replace layout bodies. |
| Linear memory/size and undo | Keep authoritative current in-place state, size/version facts and undo for unresolved transactions. Abort recovery must restore/fence bytes before discarding its undo; a committed transaction's undo can retire only under its existing validated rule. |
| Ordinary origin LP or old copy proof | May retire only after replacement eligibility is durable, all other classes are discharged, and stream-prefix/transaction proof remains sufficient. |
| Active views/MVCC predecessors | Keep exact source dependencies until their lifecycle releases them. Ordinary current-winner selection cannot prune a visible predecessor. |

Do not weaken ordinary scanning to hide mixed-record retention gaps. Without
an independent nonobject carrier, those histories remain explicitly retained.
Reclaiming object bytes is useful progress but does not complete storage
reclamation for all seven milestones.

## Floors, frontiers, format rejection and progress

Preserve recorded allocation high-water information even when high IDs are no
longer live. The current directory bound is exclusive: reserving ID 33 requires
an appropriate exclusive bound of at least 34. Do not derive it from maximum
live ID after root tracing. A compact scalar control record can retain this
fact; it is not an ObjectId-to-location map. Preserve stream sequence/transaction
and GC serial high-water information before their last metadata is retired.

Existing object/root burns are process-local. Keep them through abort/collection
in the running process; restart seeds only recorded committed maxima and
frontiers. Never infer a committed version from a high raw orphan header or
invent old unrecorded burns. A stronger durable-before-return reservation
guarantee is a separate future feature: it needs retained semantic reservation
facts, including never-committed IDs/root keys. Neither root tracing nor a scan
can recover a fact whose last durable representation was deleted. Do not add
the rejected floor-index checkpoint to claim otherwise.

The old `directory_version/directory_frontier` also serves runtime stale-view
checks and slot numbering, distinct from logical record/root versions. Replace
those checks with reconstructed process-qualified revisions plus exact
origin/source identity where appropriate; do not simply erase comparisons while
callers rely on them. This does not preserve an old storage reader or carry
forward a legacy per-object locator representation.

New storage must have a mandatory scan-format discriminator written at creation
and validated before recovery or append. The presence or absence of a GCRL2
record is not a format discriminator: a valid fresh new-format image may never
have been collected. Reject old, unknown or mixed-format storage explicitly.
Validate consistent format/incarnation across attached regions. Missing or
unsupported authority is an error, never an empty table or fallback.

At the new-format switch remove GCRL1, positional/radix checkpoint and other old
GC-authority readers and dispatch branches from the active path. Provide no
upgrade/import converter or dual-format codec. Existing directory-backed files
may have deleted the original history; scanning them as if they were new would
be incorrect and is forbidden. Until the reviewed replacement switch, keep
the current runtime safe; this is a code-transition constraint, not a promise
that the new runtime can open old files. Preserve old proof/test artifacts only
as historical evidence. Old software must also fail to recognize the new format.

Keep existing useful incremental/resume interfaces, but add no buffer-cap or
spill architecture now. Scan cost and collection work may scale with storage.
Use straightforward maps/vectors first and measure resident table bytes, peak
temporary scan/trace/proof state, bytes reread, repeated work after crash, output
copy/proof/receipt bytes, retained mixed histories and actual retirement/reuse.
Committed copy decisions let restart resume cleanup without rediscovering the
old origin chain; unfinished copy/mark work must either resume from validated
progress or be reported as repeated work. Do not call a necessary full startup
scan constant work or claim a bound not implemented.

Preserve storage-space safety before starting a copy/publication/retirement;
this is not a new working-buffer cap. Favor batched payload/proof persistence
through the existing main log. Allocator/block metadata, final-LP rewrites,
in-place linear memory and flush/fence traffic still count in the write ledger.
Removing a lookup checkpoint does not make the whole backend append-only.

## Next finite gate and qualification before code

Create new scan-specific models, preserving all old evidence unchanged. No
cache, radix, locator checkpoint, cap or spill state belongs in this gate.
Represent the final ObjectTable as a complete RAM reconstruction, not durable
authority.

First practical fixture: two object IDs, one root key/layout, two scoped streams,
three/four application transactions (committed mixed, uncommitted higher-version,
root update/tail), an original plus two successive copies, a few physical slots
with generations 1/2, one unresolved GC LP/ack loss and one crash. Add a separate
never-committed ID/frontier fixture rather than importing durable reservation
semantics. Keep histories fixed and explicit; target seconds/minutes, not a
product of unrelated cache/resource machinery. Future models may split commit,
scan/death and prefix-retirement concerns while stating their assumptions.

Required positive scenarios include: latest GCRL2 survives after physical
removal/reuse of original LP, prior proof and old sources; both lost-ack outcomes;
valid transitive moves; complete root tracing with older dead candidates still
stored; mixed-transaction nonobjects/undo retained; committed-only floor/frontier
reconstruction; and full-table admission only after successful scan/trace.

Named fault controls must fail at exact invariants for premature GC publication,
lost canonical origin, wrong predecessor, changed contents/layout, dereferencing
retired origin bytes, accepting orphan/uncommitted copy bytes, ignoring a
same-version ordinary conflict, overtrimming a mixed LP/nonobject dependency,
using highest remaining version as liveness, unsafe generation reuse, incomplete
traversal/early admission, and uncertified prefix gaps. The gate must model why
the old LP is removable, not just toggle its presence without a retention rule.

After independent model review, test broad small histories and deterministic
generated histories against an eager committed-transaction/root-graph oracle.
Use both default and MVCC configurations and real-file retirement/reuse/reopen.
Exercise every durability edge, partial copies, corrupt/unsupported records,
equal-version conflicts, lost acknowledgements, sparse IDs, empty roots, aborted
promotions, old views, large arrays/records and mixed undo. Run sustained churn
and measure recovery/GC time, RAM, writes and live/obsolete/free bytes. Current
64-KiB-copy, sixteen-block and same-region limits stay visible until separately
removed and tested. Only measurements should motivate later memory/spill limits
or a more elaborate catalog. No new runtime/model code accompanies this document.
