# Direct-offset barrier redesign

Design baseline: `3b0d1d7de9ccc711120a157bd87d099d018a5bc7`.
Status: **design GO for a staged implementation experiment under this contract**.
The bounded core gate passed; the runtime is **not implemented**, and native
qualification, backend support and performance parity remain unproven.
This proposal changes only the offset addressing implementation. The current
optimized object-table reader is the cost control and acquires no offset chain,
offset-only required collector methods, or compatibility machinery.

## Decision and feasibility

Choose an independent, segment-owned stable native mapping generation, a
fixed-prefix offset record, one actual region User admission per bounded
execution segment, and a small selection memo borrowing that segment. On first
encounter dereference a published reference through that mapping; observe its
in-record forwarding cell and mapped publication decision with Acquire, select
the required version, and decode the requested immutable field. A memo hit can
reuse the selected offset under its exact context and semantic validation.
No per-object access scope, source
lease, mapping pin, Arc increment, mutex, or block-proof cache is acquired on
the common path, including first encounter with an already published record
inside the mapped prefix. A copied raw reference confers no language permission.

Keep the existing exclusive, quiescent physical normalization protocol for
moving collection and reuse. Epoch drainage protects operations already in
flight; it does **not** protect a later dereference through an old heap/root/
host/workspace/E reference. A completed normalization and retirement certificate,
covering those domains, is a second requirement. Generation mismatch may reject
a corrupt reference, but cannot substitute for preserving a legitimate alias.

This is feasible as a runtime implementation experiment, subject to the gates
below. Production rollout is not qualified. Its addressing/barrier cost must be no
greater than the current optimized, amortized table reader under equivalent
representation and visibility. End-to-end parity must also be measured. The
existing offset/table ratios, 1.432–1.631 single-version and 2.125–2.369 MVCC,
do not measure this design and remain the recorded performance gap.

| Alternative | Common-path consequence | Decision |
|---|---|---|
| Stable reader mapping + segment admission + quiescent normalization | Address arithmetic, atomic cell observation, selection and field load; no per-object lifetime acquisition | Chosen |
| Current tail-cell format under the same segment | Also load immutable variable record length and derive aligned tail cell | Feasible smaller format change, but not the selected cheapest addressing layout |
| Borrow the writer's mapping base | `remap_len` can replace the entire prefix, including MAP_FIXED | Unsafe across calls without a different mapping owner |
| Acquire a publication/source/pin for each object | Reintroduces the cost being removed | Rejected common path |
| Epochs followed by immediate reuse | Future old references outlive reader epochs | Incorrect |
| Permanent old anchors/stubs | Preserves aliases but retains storage without a reclamation bound | Rejected |
| ObjectId-to-current-address directory | Adds a table lookup under a new name | Rejected |

## Native mapping and memory contract

Generalize the existing independent mapping generation, not the writer base.
The segment owns one mapping handle and one actual User permit. Mapping length,
storage incarnation, source identity and runtime association are authenticated
when the segment is entered. The Store owns/caches generations; taking a segment
handle may increment one Arc. Individual objects borrow the descriptor.
Entry must also perform the current collective-source admission check: no live
or quarantined retirement intent, correct storage execution-owner/backing cohort,
and source/geometry incarnation binding. A runtime token alone does not claim a
native backing. Retain Store-level native backing ownership and exclude
independent-open truncation/mutation through the existing storage coordinator.
These checks happen once per segment, not through a per-object source lease.

The atomic-capable reader alias must be **read/write mapped** even if its public
API exposes only atomic loads and immutable payload reads. The existing
`ReadOnlyMapping` is PROT_READ; `AtomicU64::from_ptr` requires read/write-valid
memory and cannot simply be used on that alias. A new privately owned RW
MAP_SHARED alias with a restricted interface is the initial implementation.
It authenticates the same inode/backing, not a pathname reopened on each read.
All aliases address coherent native storage. Unsupported native atomics or
mapping backends must fail capability admission explicitly.

The descriptor offers separate typed operations:

```text
SegmentMapping { base, captured_len, incarnation, actual_user_permit }
atomic_forward(offset) -> aligned, bounded AtomicU64 load only
immutable_field(offset, length, decode_owned) -> bounded immutable bytes only
refresh_prefix(required_end) -> slow path; no derived pointer survives
```

Never construct a whole-prefix Rust slice, a record slice containing its mutable
cell, or a checksum/copy slice spanning a live cell. Every access to a published
cell is atomic while readers/publishers can overlap. Initialization, bulk cell
reset and recovery require exclusive admission after all reader segments drain;
ordinary scanners/copy/checksum code must skip cell windows. The current shared
`mapping_bytes()` locking convention must be replaced consistently across all
aliases before an unlocked atomic load is enabled. Stable mapping ownership
does not by itself exclude truncation, reuse, or non-atomic writes.

The captured prefix is finite. Existing bytes remain mapped when the writer
grows/remaps. Before reading a target, checked integer arithmetic must prove its
fixed header/cell and requested immutable range fit this descriptor. A link or
raw reference outside the prefix takes `refresh_prefix`, never speculative
pointer dereference. Refresh drops derived addresses, retains or reacquires
actual region admission according to the boundary protocol, and restarts
selection and semantic certification. Capacity exhaustion is an explicit error,
not a whole-store scan or a hidden per-object leased fallback. Multi-region
mapping uses a region/window translation descriptor; a cross-window target
takes an explicit slow path. A reserved contiguous read window is a later
optimization, not assumed available from current writer mappings.

## Offset-only fixed prefix and publication

Introduce a new version of the offset format, with every record start at least
eight-byte aligned. Keep the raw offset/generation word and its low-tag-first
classification. A fixed, versioned prefix after the native outer framing holds:
one aligned 64-bit rebuildable forward cell; immutable physical predecessor;
logical identity, allocation generation and semantic version;
timestamp/publication key; kind, shape,
element count and payload extent. Specify concrete byte constants centrally in
`persist/direct_chain_format.rs` during implementation; compiler code consumes
generated offsets, never guesses native struct layout. Allocation, copying and
recovery must all maintain cell alignment. The current 80-byte auxiliary tail
format is not simultaneously supported. Use fresh stores and an explicit format
discriminator; no backward-compatibility reader or redundant tail cell.

The fixed prefix adds addressing simplicity, not an extra address directory.
It also contains a direct offset/generation reference to a **per-publication
decision record** shared by all of that transaction's version records. That
record has an immutable publication key/timestamp and an aligned atomic state
Pending/Committed/Aborted. It is addressed directly in mapped storage: no
`DirectChain::outcome`, mutex, publication registry lookup or Arc clone occurs
on this path. Its state is monotonic once terminal. The decision record is
log/publication metadata, not a per-object current-address directory; its space
and extra atomic load must be measured. It is retained while any surviving
version references it. A normalized, certified committed copy may fold the
decision into an immutable sealed-committed tag and drop that dependency;
detached E preserves its own version's terminal meaning. Implement either this
explicit fold or tracing/retention of the decision record, never an invisible
metadata cache miss that takes a lock.

Both the forward cell and decision atomic are rebuildable hints backed by
durable terminal/normalization authority. Immutable checksum
coverage is split around it. Shape/payload/allocation/block provenance is
validated by the trusted allocator/publication path before a reference or link
can become reachable. Recovery authenticates the selected durable inventory
before enabling execution. Runtime reference ingress validates external/raw
values once; arbitrary u64 bits cannot mint a private persistent reference.
Cold permission/identity casts may inspect this prefix without a per-object
source lease, because the actual segment already excludes reuse globally.

Commit publication keeps canonical CC and terminal outcome authority, with an
explicit ordering requirement:

1. Allocate and initialize the decision record as Pending, the complete
   immutable version records and predecessors; validate shape, all extents and
   references. Initialize every new cell before making it reachable.
2. Release-publish links to initialized members. A transaction affecting two
   objects must make both members discoverable before exposing its committed
   visibility cut. Readers that find Pending take selection/retry slow work or
   select a prior committed version under existing snapshot rules. They never
   accept the pending body. Aborted members can route to later successors and
   otherwise select their predecessors.
3. Flush/fence immutable bytes and existing terminal durable authority with the
   configured logging/storage interface. Resolve a known durable terminal
   outcome before publishing Committed/Aborted in the mapped decision atomic
   with Release. An unknown outcome quarantines admission until recovery.
4. Advance the canonical committed visibility frontier only after all member
   links and the terminal state are available. Use the existing MVCC coordinator
   to handle reserved timestamps/holes; do not invent a max-timestamp rule.
   Close the canonical pending-publication latch and issue semantic witnesses
   according to the existing CC protocol.

Readers bounds-check the target prefix **and the decision record's address**
before loading metadata/state, then Acquire-load that state. No outcome registry
is consulted. The model checks all-member route coverage separately from
accepted-value safety; rejection/retry alone cannot establish commit progress.
The finite core has one publication, not multiple simultaneous timestamp holes.
Single-version acceptance still needs the exact canonical
semantic version and CC verdict. MVCC chooses the committed version visible at
its fixed registered snapshot, traversing predecessors when needed. Never
replace either rule with the latest raw epoch or cell value.

## Read path and language authority

```text
get(raw, request, segment, permission_context):
    dispatch null/i31/volatile/extern before mapped access
    require current tx/thread/snapshot/workspace and actual admission
    id = immutable identity at checked(base + raw.offset)
         # metadata does not grant payload permission
    require read permission for id in this context
    if staged_objects contains id: use the existing staged path
    if exact-context selection memo hit:
        selected = memo.selected_offset    # offset, never a retained native ptr
    else:
        node = checked persistent raw in this segment's backing
        while successor = Acquire(node.fixed_forward_cell):
            node = checked successor       # bounds BEFORE target header access
        decision = Acquire(checked(node.decision_offset).state)
        selected = committed_visible(node, decision, snapshot_or_single_context)
                     # bounds-checked predecessors/decision records
    held_result = decode_requested_immutable_range(selected, request)
    if single:
        if witness is bound to EXACT selected.semantic_version
           and saved semantic witness valid: accept held_result
        else capture(tx, granule(id), EXACT selected.semantic_version)
             None -> restart strict physical selection
             Err -> cleanup/error
             Some -> save witness; accept held_result
    else:
        retain existing fixed-snapshot / active / CC validation
        accept held_result
```

Bounds, checked arithmetic, kind/index checks and malformed-value decoding
remain. Decoder errors are held through semantic validation just like values.
Single-version fast acceptance linearizes at its post-decode witness Acquire;
canonical recertification linearizes under the authority lock. No extra atomic
reload after a successful capture is required. Each later read validates again.
Fixed MVCC uses its registered visibility cut and existing policy-specific
validation, not a single-version witness manufactured for MVCC.

Permission casts are the first integration point for binding immutable identity
and permission to tx/workspace/snapshot context. A single-version cast uses the
existing canonical read acquisition to bind its initial witness to the actual
runtime, tx, granule, selected semantic version and workspace. The first field
encounter can reuse that context witness without locking when it remains valid.
A cast itself is language work and may lock; an invalid/stale witness during
the field read takes the explicit exact-version recertification slow path.
On a newly selected body, compare its semantic version with the cast witness's
bound version before fast acceptance. A valid epoch for another selected version
does not certify this result. On a memo hit this equality is an owned entry fact.
Binding a global raw epoch without that canonical acquisition is forbidden.
Measure cast cost, recertification frequency and total field-read cost together.
Raw bits carry neither. Keep
per-read ownership/staged lookup and dynamic semantic checks in the minimal
implementation. Hoisting them into a JIT capability is a separate refinement
requiring its own invalidation proof; this proposal does not invent stronger CC.
Reference projection checks encoded identity against the selected target's
immutable identity, grants no child payload permission, and returns an owned
raw reference/ABI value. It retains no per-child source/view capability cache.

Keep a tiny bounded, private segment-local selection memo (initially the existing
eight-entry budget): `(raw, selected_offset, semantic_version, tx, snapshot,
workspace, incarnation, segment_nonce, bound_witness)`. Entries are plain facts
borrowing the whole segment, with no Arc, permit, lease, block proof or mapping
pin per entry and no global ObjectId address map. They can be populated at a
permission cast or first traversal. No memo hit adds a native address acquisition.
Single-version hits decode then validate the bound witness or canonically
recertify this exact version; failure discards the result and restarts strict
physical selection. MVCC hits retain their exact fixed snapshot and actual
transaction/segment protection. Every handoff clears all memo entries before
reader registration/permit release; transaction snapshots separately retain
needed historical bodies across that handoff. No idle memo may outlive the
epoch protecting its selected body. Staging/workspace changes clear it before
later reads, and mapping refresh restarts without a native pointer.

Existing authenticated forward shortening remains valid only for routing to
the same latest chain reachable from an anchor. Do not shorten a predecessor
link past a version required by any registered snapshot or E cut. A memo miss
still traverses a long forward chain and may walk back through version history;
use a bounded navigation budget followed by resumable direct traversal under
the segment protocol, not a per-node leased reader. Conditional atomic shortcut
installation is maintenance/slow work with the existing publication/identity
checks; it never publishes an arbitrary previously selected historical version
as the current head. Keep chain-step/shortcut/retry counters. No O(chain-length)
miss can guarantee the O(1) table-cache-hit cost for arbitrary histories.

The precise common-case performance target is an in-prefix, unchanged-context
memo hit or an unforwarded/current-node first encounter with a valid cast-bound
witness. On the memo hit, mapping lifetime and version selection are amortized;
post-witness validation, context/permission/staged checks, range checks and
decoding remain. The unforwarded encounter adds the fixed cell and direct
decision atomic loads plus immutable prefix access. Compare each separately
against the same optimized table hit/miss cohort. Long chains, prefix growth,
pending decisions and witness invalidations are explicit slow-path cohorts,
whose frequency and amortized total cost count toward end-to-end acceptance.

The first implementation preserves the shared builtin and 24-byte scratch ABI.
Both policies currently use it, so removing only that offset wrapper cannot
isolate addressing cost. A subsequent thin JIT fast path can load a generated
VMStoreContext descriptor, do type-specialized projection and branch to the
same slow helper. It must implement identical permission, staging, selection,
post-validation and error rules. No derived native pointer is a stack-map root
or remains live across a poll or any call that can invalidate context.

## Epoch boundaries and reclamation

Entry uses canonical gate-check plus reader registration as one admitted
operation, not a racy check-then-increment. An actual User permit protects the
whole segment. Retain current live-admission checks initially. Removing a
per-read gate check would additionally require a reviewed change in gate
semantics: closed gate denies new segments, existing segments can finish only
until their bounded cooperative handoff, and unknown publication/poison outcomes
still suppress results. That change is not assumed by this gate.

At entry/exit, poll, host call, reentry, trap, abort, terminal publication,
workspace switch and storage quarantine: invalidate derived pointers and
selection/permission bindings before releasing the permit; spill/reload only
registered raw reference words; reenter with a fresh descriptor/context. Unwind
uses RAII. Nested host/guest entry cannot inherit a suspended native pointer.
Poll budgets bound guest operator work, not time spent in a host or decoder.
Decoding must be bounded and non-reentrant; bulk requests need resumable slow
work or an explicit longer protected interval.

To retire or reuse a physical source:

1. Close new admission and drain actual reader segments/commits.
2. For moving normalization retain the current stronger rule: no active or
   suspended transactions, no active MVCC snapshot, sole-Store relocation
   admission and canonical MVCC rebase. Otherwise postpone movement.
3. Copy current nodes and exact retained-E inventory with own-node values.
   Normalize application edges by logical identity. Rebind unfinished E and its
   acknowledged frontier using the existing trace checkpoint, not a new E cut.
4. Flush destinations and normalization/trace certificates; select the durable
   seal. Before reopening, install all RAM roots and metadata: durable globals/
   tables, heap edges, host/externalized roots, raw stack roots at the handoff,
   workspace roots/caches and retained-E locators. No publication of a new root
   or transaction can interleave this stopped rewrite.
5. Only the installed topology plus rebound E and durable selected authority
   authorizes retirement. Persist the existing retirement cursor/floors and
   forget/reuse evidence before reusing storage; generation never wraps into an
   old admissible word. At exhaustion fail closed or retire the allocation class.

For nonmoving collection, live old anchors/routing history remain necessary
while any future reference or visibility requirement can name them. Segment
drain alone must not turn a logically live anchor into reusable garbage. Reuse
existing reachability/source-retirement certificates; perform physical
normalization at the existing explicit exclusive checkpoint when bounded space
requires it. No permanent stub chain is introduced by this redesign. Long-lived
roots/snapshots/unfinished E can legitimately postpone reclamation; expose the
blocked bytes/reason and apply existing admission/backpressure rather than
silently promising bounded retention despite an unbounded host lifetime.

Crash recovery selects old or new complete durable authority, validates immutable
records and winning roots/edges, rebuilds *all* volatile forward cells, restores
retained-E and retirement state, then opens admission. Never trust persisted
cell contents, process-local base pointers, epoch slots or an incomplete RAM
rewrite. Reuse after the selected new seal remains recoverable to new roots;
before it, old sources cannot be destroyed. This is the future-reader obligation,
not merely protection of a read that overlapped collection.

## Components and adaptation points

The [parent integration map](2026-11-13-offset-barrier-integration-notes.md)
records inspected current functions and their existing constraints.

| Area | Concrete adaptation |
|---|---|
| `persist/direct_chain_format.rs`, direct append/copy/recovery | Fixed prefix, alignment, split checksum; no tail-cell compatibility |
| `vm/memory/tmemory/block_region/immutable_read.rs`, `block_region.rs` | Independent RW segment alias, raw bounded atomic accessor, no cell-spanning slices; audit native byte exclusion |
| `state/direct_mutator.rs`, `state/direct_chain_read.rs`, `state/mutator.rs` | Segment descriptor and direct traversal; remove receiver/view setup from this addressing path |
| `region_runtime/atomic_read_witness.rs`, `direct_chain.rs`, commit installation | Retain canonical outcome/version/CC protocol and post-only held Result |
| `state/direct_refs.rs`, permission builtins | Context-bound casts, own-write priority, complete root rewrite and child identity |
| `state/direct_moving_gc.rs`, `direct_move_install.rs`, `persist/direct_move_graph/normalization.rs`, `direct_trace_rebind.rs` | Reuse sole-Store quiescent normalization/E rebind; no concurrent moving shortcut |
| `persist/direct_chain_recovery.rs`, control retirement | Rebuild hint cells before opening; preserve crash-safe reuse authority |
| `vm/libcalls.rs`, `crates/cranelift/src/func_environ.rs` | Runtime helper first; later generated thin fast path with same ABI/semantic slow path |
| `environ/src/vmtypes.rs`, `vm/vmcontext.rs` | Generated descriptor layout, initialization and compiler alias metadata |

All three collectors (reference, retained, parallel), moving/nonmoving modes,
MVCC on/off and all existing CC policies consume the same addressing-specific
lifetime/publication contract. Marking and logging policy are not replaced.
Offset capability hooks are optional or enum-dispatched behind the shared GC
lifecycle; object-table implementations have no required physical-chain method.
File-backed and PMEM implementations retain their own flush/fence/terminal-LP
interfaces. CPU Release/Acquire is not a persistence fence. New native alias
support must be implemented explicitly for each backend; there is no silent
full-scan or per-object acquired fallback claiming this design's mechanism.

## Bounded model gate and decision

The fresh [core suite](../../tests/transaction_gc_tla/offset_direct_barrier/README.md)
passed **48/48 expected outcomes: six exhaustive safe cases, 24 intentional
negative controls and 18 reachability witnesses**. Safe runs generated 12,794,350
states, found 3,752,211 distinct states in aggregate, and all exhausted with zero
queued. Aggregate states are sums across separate configurations, not unique
states of a composed runtime. Final receipt:
[run-006/checks.json](../../tests/transaction_gc_tla/offset_direct_barrier/evidence/run-006/checks.json),
SHA-256 `ee3dadd81d442559311162e2c05f67d8c8cb6c5a63ff00e239781b9ebce0e403`.

| Component | Safe | Negative | Witness | Safe distinct states |
|---|---:|---:|---:|---:|
| Lifetime / normalization / slot reuse / recovery | 2 | 13 | 9 | 440,378 |
| Publication / mapped decision / selection / memo / snapshots | 4 | 11 | 9 | 3,311,833 |

All 51 current model/config/runner hashes match the final receipt and its frozen
input snapshot. All 48 raw log hashes and exact log contracts were independently
reparsed; all 2,349 recorded tracked production/Cargo/build file hashes remained
unchanged, and the production diff against the baseline is empty. The jar hash
is `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`;
the receipt records OpenJDK 25.0.5.0.3 and exact TLC commands. During this
design/model execution no Cargo, native build, benchmark, production edit,
commit or upstream activity was performed. A later artifact commit is separate
from that model execution.

The lifetime core has two objects, two readers, six explicit reference domains,
one physical normalization/reuse epoch, up to two completed reads per reader
per crash incarnation, and at most one crash. Positive witnesses actually read
each root domain after source reuse and also read after recovery. The boundary
is one abstract handoff; it is not six independent host/poll/trap proofs. Strong
sole-Store/no-active-or-suspended-tx normalization admission is an imported
existing runtime contract. The core proves neither the collector census nor the
full incremental E trace/rebind implementation.

The publication core has two objects/two readers, two versions, one two-member
writer, one unrelated authority event, and two global read attempts per crash
incarnation (at most four accepted reads across its one crash). It models direct
mapped terminal-state observation, target mapping bounds before metadata loads,
idle memo lifetime, snapshot registration independent of segments, and an old E
body surviving a new transaction publication. The strengthened route invariant
requires all members discoverable as soon as terminal Committed is exposed,
including before visibility-frontier advance. The snapshot witness accepts a
historical body after the new commit. Canonical CC permission/abort/poison
semantics remain imported; no new policy is manufactured by this model.

The result monitor observes each individual read interval and never enables
implementation actions. Missing post-validation and wrong expected-version
controls fail on accepted values with no valid visibility point in that read,
not on an artificial requirement to have executed a pre-check. Other controls
catch early/unmapped publication, pending-body use, incomplete routes, skipped
future-reference domains, generation ABA, missing drainage, escaped pointers,
retirement before a seal, stale recovery roots, stale memos and lost snapshot/E
retention. The suite README maps the controls and their exact contracts.

Developmental failed logs/receipts/input snapshots are preserved as `run-001`
through `run-003` (quantifier/syntax mistakes and a coverage assertion that
incorrectly included closed recovery). `run-004` is the corrected safe subset;
`run-005` is the preceding successful 47-outcome full gate. Only `run-006` is
the final 48-outcome gate. Every historical snapshot/log hash was also checked.

The design is GO for implementation planning under the explicit contract,
with these limits: separate finite components are not a composition/refinement
proof; there is no liveness/fairness, arbitrary chain/graph, weak-memory, Rust
aliasing, OS mapping, all-policy/all-backend or performance proof. Two versions
do not prove general chain shortening. Physical decision-record placement and
retirement must obey the same arena lifetime contract; they are abstracted with
their publication unit in the core, not independently allocated/reclaimed.
Native/source exclusion, complete root enumeration, integrity validation,
generation exhaustion and canonical coordinator behavior still need review and
native tests. Existing 10,645 native passes and 178 prior model outcomes qualify
the earlier implementation, not this unimplemented redesign.

Reproduce from a separate worktree at the exact baseline with this suite overlaid,
then run `python -B tests/transaction_gc_tla/offset_direct_barrier/check.py`.
The runner deliberately rejects a different HEAD, including the future commit
that records this design. The suite README gives the clean-production check,
overlay instructions, jar override, timeouts and fresh-evidence behavior.

## Implementation and measurement gates

1. **Completed:** review this contract and freeze the bounded core gate before
   production implementation.
2. Implement the offset-only format and RW mapping/atomic separation behind
   capability admission; test allocator, scanner, copy and crash boundaries.
3. Implement the runtime segment helper, keeping shared wrappers and dynamic
   permission/staging/CC checks. Demonstrate zero per-object scopes, leases,
   pin acquisitions, Arc operations, native mapping locks and proof scans on
   first encounters and warm reads within an admitted prefix.
4. Qualify all collector/addressing/visibility combinations, CC policies and
   supported logging/storage interfaces. Add real native future-reference,
   recovery, old-snapshot, E-rebind, mapping-growth and reentry tests.
5. Compare to the current optimized table under equal value representation:
   address resolution + barrier only, then complete equivalent field reads.
   Separately compare actual encoded offset versus decoded table MVCC history.
   Keep matched driver, ABI, polls, guest, compiler, CC and workload conditions.
6. Report first encounter, long/short chains, warm scalar and reference-heavy
   workloads, decoder errors, writes, GC progress, recovery, retained bytes,
   mapping refresh rates, canonical recertification rate and every slow-path
   frequency. Include cold large-payload cost and tail/pause observations.
7. Enable any JIT inline specialization only after that protocol is qualified;
   rerun equal-representation and end-to-end comparisons with its extra changes
   identified. Failure to meet table cost is a failed performance gate, not
   something model checking can repair or certify.

Open risks include the full alias audit, all-backend RW mapping support,
fixed-prefix space/write amplification, chain lengths under retained history,
global-witness invalidation frequency, untracked raw host-reference ingress,
cross-region translation and the exact compiler capability representation.
These are implementation/review obligations; finite TLA evidence will not prove
Rust aliasing, OS mapping semantics, weak memory, arbitrary graphs or parity.
