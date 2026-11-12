# Offset-only version forward chain: bounded design evidence

> Later modeled recovery variant: [reconstructed timestamp floor](recovery-floor/README.md)
> permits a lower post-restart watermark when all old application snapshots die,
> nonobject state is coherently rebased, and retained E uses exact physical views.
> This conditionally supersedes the explicit monotonic timestamp-floor requirement
> below; it does not weaken publication identity or ancestry retention.


Design and model checking only, based on source
`19e61eb2c9e9755090fd7dffa9d116f437dd069f`, in worktree
`.worktrees/offset-forward-chain-2026-11-11`, branch
`research/offset-forward-chain-2026-11-11`. No runtime changes, deployment,
remote jobs, or changes to the PriorGC comparison on `192.168.89.253`.
The companion [source integration requirements](../2026-11-11-offset-forward-chain-integration.md)
are owned separately by the parent reviewer. This directory is ready for human
review, not runtime acceptance. No PR or issue comment was created.
Repository `AGENTS.md` and the
[Bytecode Alliance AI Tool Use Policy](https://github.com/bytecodealliance/governance/blob/main/AI_TOOL_POLICY.md)
apply to subsequent human review and contribution.

## Chosen protocol

Use **one physical version chain**, with immutable durable predecessor words
and rebuildable forward cells. The same nodes supply address forwarding and
object payload MVCC history in offset mode. There is no second
`ObjectId -> VersionChain<ObjectPayload>` history in offset+MVCC. Logical identity
metadata, conflict detection, snapshot registration, and the shared transaction
commit record remain; other MVCC domains retain their existing histories.
Object-table mode adds **no forwarding chain**, in either visibility mode;
its existing MVCC object history is unchanged.

```text
unchanged parent field / durable root: (offset(V0), generation(V0))
                                       |
                                       V
           V0 <----prev---- V1 <----prev---- V2 <----prev---- V3
              ----next---->    ----next---->    ----next---->
                              committed       aborted       committed
```

A version contains the payload, cached identity/type validation data,
predecessor physical word, unique transaction decision key, and a separate
mutable forward cell. A physical word keeps the current 64-bit offset plus
13-bit generation representation. The envelope is a **new offset-only format**;
do not enlarge the common object-table `TxObjectHeader` to implement it.
The immutable predecessor and transaction binding are covered by record
integrity checks. The forward cell is outside immutable payload/header checksum
coverage. Checksums must not become invalid when the forward cell changes.

The forward-cell location is computed directly from the addressed envelope.
No live `ObjectId -> latest offset` directory or storage scan is used for
address finding. Recovery may build temporary physical-word indexes and scan
storage; normal reads follow cells and predecessor words. There is no new
persistent stable per-object anchor. Old versions can nevertheless remain as
long-lived anchors because an admitted old raw alias still names them. That
retention is a real space cost, not an eliminated indirection.

### Publication and abort

1. Writers can stage private work concurrently. Before assigning predecessor
   words or persisting any version envelope, take a conservative **global
   prepare/publication gate**. Revalidate the transaction's observed committed
   state under the existing CC rules. The model exercises two writers that
   observed the same old state: a competing commit forces rejection, while an
   abort permits retry against the new physical tail. Since every modeled writer
   writes every modeled object, `observed = Latest(watermark)` tests a common
   conflict footprint. **Do not translate this into global stale-snapshot aborts
   for unrelated/disjoint commits in the native seven CC policies.** Validate
   the actual read/write footprint through the selected existing policy, then
   refresh physical tails under the publication guard. The global gate is a
   conservative serialization baseline, not a replacement CC algorithm.
2. Starting from an admitted raw word, walk to the actual physical tail,
   including aborted versions. Never reuse a predecessor captured before the
   gate was obtained. Prepare fresh immutable version bodies and predecessor
   words for the changed objects only. Private cyclic/new-object allocations
   still need reservation and edge closure within that newly published set.
3. Persist each complete body, including its predecessor and transaction key.
   Once that body is durable and validated, release-store its word into its
   predecessor's forward cell. Every affected cell must be installed before
   publication. There is **no required forward-cell flush**. The cell may reach
   persistence incidentally and may be stale or torn after a crash.
4. Append one durable, validated transaction decision seal binding the entire
   member set, all relevant domain/root publication evidence, and the reserved
   MVCC timestamp. Body durability precedes the seal. Publish the one runtime
   shared `CommitRecord` and advance snapshot admission only after all member
   installations and the durable seal. Release the gate last. An uncertain
   seal outcome requires quarantine/recovery, not a local abort guess.
5. An explicit abort after preparation completes and installs the prepared
   bodies before releasing the gate. These nodes have no committed decision,
   so readers skip their payloads but traverse through them. The next writer
   appends after this aborted tail. If completion fails, keep the gate closed
   and quarantine/recover. **Partial-prepare abort cannot casually unlock.**
   Recovery handles partially durable preparation instead.

Thus ordinary COW of a child does not require copying an unchanged parent or
rewriting its field. A parent's own mutation still creates a new parent version.
New roots, newly promoted references, and actual root changes still need their
normal atomic publication work. GC may periodically repair roots and edges;
this design avoids the **per-transaction cascading copy**, not all fixups forever.

The model treats baseline word `0` as the unchanged parent/root edge and reads
through it after commits. All core transactions write all modeled objects;
there is no modeled parent payload, arbitrary application edge graph, or byte
write ledger. Changed-only publication and immutable parent fields are a design
footprint premise, not a result about the existing full-graph runtime function.

### Timestamp binding is a required format/API change

The current per-object `TxDataRecordHeader.version: u32` is not an MVCC timestamp.
Neither the native stream/transaction/LP tuple nor a physical position substitutes
for a snapshot timestamp. Current `CommitRecord` is RAM `AtomicU64`, and current
`pending.publish` assigns a timestamp after durable publication. That interface
cannot implement the protocol unchanged.

The proposed durable decision carries `(visibility epoch, snapshot timestamp,
transaction key, member manifest/digest, publication authority)`. Reserve the
snapshot timestamp under the common commit coordinator **before** sealing it;
prevent admission of snapshots at or beyond an unpublished reservation. The
coordinator must order nonobject-only commits too. After the LP, publish the
same value to the shared runtime `CommitRecord` used by every written object
and every other participating MVCC domain. No independent per-object outcome
or object-counter-to-timestamp conversion is permitted.

For this first design, recovery preserves the durable epoch/timestamp values,
reconstructs decisions, sets the admission watermark to the selected committed
high-water mark, and allocates future timestamps above it. Checkpoints must
retain that high-water mark and the decisions still needed by historical
objects or retained E. Do not reset to timestamp zero while an old E cut or
retained history remains. Old application transactions die on process recovery;
a durable E cut can survive. A future epoch rebase requires a separate proof
and must translate all surviving cut/history metadata atomically.

In `ForwardChain.tla`, durable `stamp` and `bodies` are the abstraction of this
encoding, not bytes that already exist in the runtime. `Seal` persists `stamp`;
`Publish` separately advances `watermark`. A seal survives a crash before RAM
publication. The model assumes a validated all-or-nothing seal and durable
body closure; it does not prove the serializer, storage barriers, or cross-domain
integration that must realize them.

### Reading and recovery

An application read captures a registered snapshot, admits/pins the addressed
source, and validates generation, framing, bounds, identity, type/shape and
immutable integrity. Repeat admission/validation on **every hop**, keeping the
current source pinned until the successor is admitted. Protect the chain view
from retirement for the entire traversal. A cached ID is a consistency check,
not an address resolver.

Select the newest committed physical version with timestamp at most the
snapshot. Pending/aborted nodes are traversable but not visible. A new reader
starting at an old word walks forward; an old reader starting at a newer word
may need predecessor links. The simple abstract resolver considers the connected
bidirectional chain and chooses the maximum eligible timestamp. Monotone
publication plus a fixed snapshot permits an implementation to optimize the
walk, but that implementation needs its own stepwise-read validation.

Recovery admits no reads or writers until repair completes:

- Scan selected storage authority for complete, valid version envelopes and
  committed decisions. A torn/absent/invalid body is not a valid node. Preserve
  every valid orphan body that participates in predecessor ancestry, even if
  its transaction has no seal. Such transactions become aborted.
- Validate predecessor generation, identity, ancestry, decision membership and
  uniqueness. Reject ambiguous/forked authoritative input. The model's `Repair`
  uses `CHOOSE` only because `NoFork` is checked; production must not silently
  choose between competing successors.
- Ignore **all** persisted forward-cell values, including seemingly valid ones.
  Reconstruct forward cells/indexes from immutable predecessor evidence and
  selected replacement topology checkpoints. No cell flush is needed for later
  recovery; repeat repair after every crash before admission.
- Publish reconstructed outcomes/watermark and then reopen admission. A
  successor created after recovery can extend an orphan/aborted tail safely.

## Protocol pseudocode (proposed, not executable runtime code)

```text
publish_offset_update(transaction):
    hold global preparation/publication gate
    validate actual transaction footprint with existing selected CC policy
    for each changed/new object:
        tail := walk admitted physical chain under source pins
        prepare immutable body(prev=tail, decision_key=transaction.key)
    persist and validate all member bodies
    install each tail.forward_cell with a release-store of its new member word
    timestamp := coordinator.reserve_timestamp_and_block_later_snapshot_admission()
    persist one decision seal(epoch, timestamp, member/root/domain evidence)
    publish the same timestamp to the shared runtime CommitRecord
    advance coordinator snapshot watermark; release gate
    on uncertainty: quarantine and recover; do not unlock as an ordinary abort

abort_after_prepare(transaction):
    finish persisting/installing prepared nodes while gate is held
    publish aborted runtime outcome; leave traversable physical nodes
    release gate                 # or quarantine/recover if completion fails

read_offset_word(word, registered_snapshot):
    hold read admission excluding retirement for the whole walk
    cur := pin_and_validate(word, generation, cached_identity, type, integrity)
    while cur has a live successor:
        cur := pin_and_validate_successor_before_releasing_current_pin(cur)
    loop:                       # newest physical tail may be pending/aborted
        decision := acquire_load_shared_outcome(cur.decision_key)
        if decision is committed(epoch, ts) and ts <= registered_snapshot:
            return project/copy payload while its source pin remains held
        cur := pin_and_validate_effective_predecessor(cur, selected_GC_topology)
        if no predecessor: return not-visible

recover_offset_store():
    close read/write admission; discard every persisted forward-cell value
    scan and validate selected bodies, decisions, generations, topology checkpoints
    reject forks/missing required committed bodies; classify unsealed work as aborted
    rebuild forward cells and effective predecessor topology by physical word
    rebuild shared decisions and durable timestamp/epoch watermark
    reopen admission only after all repair and validation completes

read_retained_E(captured_view, word):
    use captured physical membership, versions, edge/link authority and cut
    validate/pin every captured source; do not follow live application successors
```

Read-your-writes remains the transaction workspace's responsibility before the
committed-chain lookup. Pseudocode omits allocation failure handling, new-object
reservation cycles, projections, coordinator API details and the native memory
ordering proof. Chain order in this model agrees with commit order for committed
nodes; aborted nodes do not acquire timestamps. A read may see further appends
while it walks, but its registered snapshot cannot acquire a retroactively
committed version. No termination bound under continuous writers is proved.

## GC, retained E, and generations

Retained E is a separate frozen **view of the same physical nodes**, not the
application live-chain resolver. Its saved membership, selected physical
versions, and cut-bound edge/link view cannot follow new live successors beyond
capture. Keep the existing retained-view authority semantics: do not route E
through the live ObjectTable or live MVCC resolver. Sharing physical storage
and version history does not merge their read authority. A frozen view/index
is metadata, not a duplicate object-payload history.

Initially keep physical chain shortening, retirement, and movement exclusive
under the existing quiescent transaction/Store admission restrictions. Retained-E
tracing can still interleave application commits with frozen-cut protection;
`Retention.tla` permits `Append` while `eHeld` and checks frozen membership.
This preserves interleaved tracing without claiming a proof of the full
application edge graph. Native concurrent movement with active or suspended
transactions or active old snapshots remains out of scope. In addition to the
MVCC horizon, protect
all admitted aliases, retained-E inputs, each live traversal hop, forwarding
intermediates, and immutable ancestry needed to repair after recovery. A node
whose payload is no longer visible can still be required as a forwarding stub
or a recovery predecessor. The minimal protocol retains the complete record;
splitting out a cheaper stub has not been modeled or specified at the byte level.

Shortening `V0 -> V1 -> V2` to `V0 -> V2` may retain raw alias `V0` unchanged.
Retiring `V1` is allowed only after no snapshot/E cut requires it, no admitted
alias names it, and no read can be using it. Moreover, V2's immutable predecessor
still names V1: deleting V1 requires an atomically selected **replacement
topology checkpoint** first (or retaining equivalent recovery input). That
checkpoint supplies the surviving physical predecessor/forward relationships,
transaction bindings, generation authority, and timestamp high-water mark.
Runtime predecessor traversal must use the selected checkpoint's topology as
well; silently changing an immutable predecessor field is not allowed. A
physical-word overlay is acceptable here and must be included in metadata and
recovery costs; it is not an ObjectId address directory.

A checkpoint can instead use the existing full survivor-copy/root-fixup machinery
at a quiescent boundary. Exact checkpoint encoding, relocation implementation,
and bounded-memory checkpoint pruning are not proved here. Until implemented,
keep ancestry rather than reclaiming it. Never retire V0 merely because its
payload is too old when unchanged parents or roots still name V0. To retire an
aliased anchor, certify and rewrite/drain every alias, or retain an appropriate
stub. `ReleaseAlias` abstracts that certification; it does not prove cheap or
complete discovery of persistent, stack, host, continuation, or external aliases.

After certified retirement, reuse increments the generation and old words must
fail admission. The small model has one reuse without wrap. With the current
13-bit generation encoding, exhaustion must quarantine/retire the slot or rely
on a separately established global stale-word exclusion; wrapping and accepting
an old alias is outside this design.

## Why choose rebuildable cells?

| Alternative | Decision and cost |
| --- | --- |
| Durable in-place forward links | Random persistence writes and ordering/tear recovery obligations on old records. Avoided for ordinary commit authority. |
| Append-only link journal plus resident physical-word successor index | Feasible alternative with sequential durable writes, but extra journal bytes and O(retained links) resident lookup metadata. The index must be keyed by physical word, not ObjectId. |
| Immutable predecessor + rebuildable direct forward cell | Chosen baseline: sequential durable version/decision appends, no extra per-update link journal or forward-cell flush. **Random memory stores still occur** on old records; dirty old pages can be written back incidentally. Recovery scans/rebuilds before admission. |
| Pure immutable predecessor, no cell/index | Old alias cannot discover its newer version without a scan/directory, so insufficient for the live lookup requirement. |
| Stable per-object anchor/directory | Adds a permanent per-object address indirection and is not required by this baseline. |
| Independent forwarding chain plus current offset object MVCC payload deque | Duplicates object history; rejected. |

Costs are O(changed object payloads + commit evidence) intended durable append
work per application commit, O(chain length) worst-case lookup, random cached-cell
stores, retained aborted/intermediate versions, recovery scanning/index memory,
and periodic potentially full-graph GC/root repair. There is no measured speedup,
no bound on accumulated chain length, no free alias discovery, and no claim that
all physical I/O is sequential. The conservative global gate also serializes
persistence/publication; parallel preparation is not parallel commit throughput.

## Model boundaries and composition

[ForwardChain.tla](ForwardChain.tla) checks publication, conflict rejection,
physical tail selection, abort continuation, independently durable bodies/cells,
shared decision/watermark ordering, repair, snapshot selection, and mode exclusion.
`ReadAgreement` is a pure state query over the reachable graph, **not** a scanner
interleaving all individual load/acquire operations. `AtomicPair` tests two-object
visibility because both objects are members of each modeled transaction; it does
not prove arbitrary write sets, new-object cycles, root changes, or nonobject
domain publication. The table-mode one-state run proves only structural disabling
of this model's forwarding machinery, not native table-mode qualification.

[Retention.tla](Retention.tla) starts from a valid two-version chain, allows one
later committed append, and interleaves a stepwise snapshot reader with that
append. Its `busy` guard excludes checkpoint/retirement for the entire read.
The hop/append witness explicitly records that append happened **while busy**,
then returns version 1 at snapshot 1 despite version 2 being present. Retained E
freezes version-chain membership; it does not model the complete application
object-edge graph. The model tests conservative shortening with an unchanged
old alias, checkpoint-before-retirement, recovery, and one generation reuse.

These models are compositional obligations, not a mechanically proved
refinement/composition. The core must supply valid linear chains and coherent
committed outcomes; retention must preserve those chains, cut authority, and
recovery inputs while readers exist. Retention's `busy` covers one read, **not an
old MVCC transaction idle between reads**. Production GC additionally needs full
snapshot registration/horizon enforcement and, for this baseline, no active or
suspended transactions. Neither model proves concurrent moving GC. Current
moving admission/rebase behavior is a restriction to preserve, not evidence for
a new active-reader moving capability.

Fault model: sequentially interleaved abstract actions, coherent atomic runtime
forward-cell loads/stores, individually complete/valid durable bodies, a valid
atomic transaction or GC seal, and one or two process/persistence crash episodes
as configured. No fairness, termination, starvation, Rust memory-safety, compiler,
VM memory-ordering, checksum collision, hardware persistence, or byte-level
power-cut proof is claimed. The cell-cache model explores stale independently
flushed values, not every torn 64-bit pattern. Ignoring **all** persisted cells
before admission is the encoding/repair premise that makes torn values harmless.
A corrupted immutable body required by a selected seal fails closed rather than
silently rolling back an acknowledged transaction.

Current records only guarantee 4-byte alignment. The new offset envelope must
place the forward cell at an 8-byte-aligned address that does not cross a cache
line and use appropriate atomic acquire/release operations. Atomicity, platform
support, mapping legality, durability ordering and raw-cell access outside
payload checksums require native implementation review/tests. Physical reference
bits can remain unchanged despite this record-format upgrade.

## Source binding proposal (not implementation)

| Existing source at 19e61 | Required change / obligation |
| --- | --- |
| `state/direct_refs.rs::close_direct_publication_graph` (around line 261) | Replace ordinary full persistent-graph COW closure with changed/new-node closure and stable old incoming words; preserve root/new-object publication authority. |
| `persist/direct_graph.rs` | Reserve/serialize offset-only version envelopes, immutable predecessor/decision binding and cell placement; use changed-set reservation rather than unconditional whole graph. |
| Direct resolver / `direct_address.rs` | Direct cell addressing and generation/identity/shape validation at every pinned hop; offset-format alignment; snapshot traversal without ObjectId-to-address lookup. |
| `mvcc/domains.rs::ObjectVersionTable` and `version_chain.rs` | Specialize object-history backend only for offset+MVCC to use physical versions; retain shared `CommitRecord`, coordinator and other domains; remove duplicate cloned object-payload deque in that combination. |
| `vm/libcalls.rs` pending publication near line 2547 onward | Reserve/bind timestamp before durable seal; install all member cells before publishing shared outcome and snapshot watermark. |
| Recovery and durable commit/control formats | Persist explicit visibility epoch/timestamp + member authority, rebuild cells before admission, retain abort ancestry, validate unique successors, preserve E cut and high-water mark across restart/checkpoint. |
| `retained_view.rs`, direct GC/moving collector | Frozen E-specific physical view; chain/intermediate/source pins; certified alias drain; conservative transaction exclusion; checkpoint authority before ancestry retirement. |
| Stack/root relocation publication | Ordinary unchanged aliases need no version-update fixup, but actual promotion, root changes, and periodic moving GC retain their existing atomic durable publication and sole-Store constraints. |

For exact audited hooks and the four feature combinations, use the parent's
[separate integration note](../2026-11-11-offset-forward-chain-integration.md).
Neither this table nor TLC establishes that those source changes have been made.

## Reproduce and review

Java and the supplied TLC jar were verified locally. Run from this directory:

```sh
python3 run.py --output evidence/recheck
```

The default jar is
`/home/shisoft/.cache/wasmtime-gc-tlc/retained-cut-stream-final-2026-11-04/tla2tools.jar`;
`--jar PATH` or `TLA2TOOLS_JAR` overrides it. The runner uses one TLC worker, seed
1, a 2 GiB heap, and a 180-second per-case timeout. It runs cfg files sequentially,
records exact Java argv/working directory, exit status, counts, expected invariant,
input/log/jar SHA-256 hashes, Java version, and source commit. No remote calls.

A safe run must exit 0 and exhaust its queue with TLC's successful completion
message. A negative mutant must exit 12 and violate its named invariant. A
witness deliberately asserts `WitnessAbsent` and succeeds as evidence only when
TLC supplies that named counterexample (exit 12). Counterexamples are expected
failures of intentionally false statements, not successful safety proofs. The
witness configs also retain the real safety invariants. No fairness/liveness
claim follows from these reachability checks.

[RESULTS.md](RESULTS.md) lists every canonical status and count; the authoritative
machine-readable evidence is [evidence/final/receipt.json](evidence/final/receipt.json)
and the individually linked logs. Inputs are frozen by that receipt. Earlier
iteration logs/receipts remain under `evidence/`; the development history explains
why their counts differ. TLC state databases and generated trace source are
excluded from the delivered tree. Review the protocol assumptions, counterexample
traces and source requirements before considering any runtime implementation.
