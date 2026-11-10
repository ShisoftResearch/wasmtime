# Exploring configurable logging and object addressing

November 9, 2026. Branch `explore/logging-addressing-2026-11-09`, based on
`transaction` at `7e2af92ac6`. This is an isolated feasibility investigation:
executable experiments, finite models and interface proposals. It adds no
production configuration switch, runtime implementation or durable format.

## Result

Both dimensions are worth exploring, with different integration costs:

1. **Logging:** self-contained object images versus immutable field-delta
   records is a meaningful comparison. Both can use the current data-before-
   decision publication ordering and main log. Deltas need transitive base
   retention, typed reconstruction and GC integration before becoming usable.
2. **Addressing:** stable logical names with different fully resident RAM
   resolvers is a small, credible first experiment. Current slots are already
   sparse. Dense indexing is a useful comparison for compact IDs, but it cannot
   replace sparse resolution unconditionally for the existing high-ID cases.
3. **Naming:** monotonic names without reuse and generation-qualified reusable
   slot names are two concrete candidate policies. Changing a resolver alone is
   not changing the durable name. Raw physical names are incompatible with current movable storage unless accompanied by
   pinning, forwarding/indirection or comprehensive reference rewriting. That
   is a larger alternative protocol, not a cheap resolver substitution.

No persistent directory/cache, RAM eviction, new default memory bound, separate
GC log, backward reader or original WasmGC algorithm change is introduced.

## Relation to the proposal

The thesis [introduction](</home/shisoft/Dropbox/Research/thesis/proposal/intro.tex:9>)
calls for compile-time interchange without application changes. The
[proposed work](</home/shisoft/Dropbox/Research/thesis/proposal/proposed.tex:15>)
names persistence, GC, concurrency control, logging and object addressing;
[lines 49–58](</home/shisoft/Dropbox/Research/thesis/proposal/proposed.tex:49>)
include log-less through write-ahead designs. The
[architecture](</home/shisoft/Dropbox/Research/thesis/proposal/arch.tex:62>)
permits keys or persistent addresses as handles, and separates storage objects
from physical persistence operations.

For the component description, treat visibility as a subcomponent of
transactions. A useful organization is:

| Component | Existing implementation | Candidate experimental choice |
| --- | --- | --- |
| Transactions | Compile-selected CC and single-version/MVCC visibility, staging and terminal handling | Existing CC/visibility choices remain paired and qualified |
| Logging/persistence | Common accepted-publication protocol with role-specific payloads | Whole-image versus delta publication encoding first; genuinely different commit protocols are a later experiment |
| Naming/addressing | Logical ObjectId, engine live handles and sparse resident slots | Sparse versus dense resolver with names unchanged; alternate name encoding is separate |
| Transactional GC | One retained-graph durable collector | Same collector for initial experiments; execution mode is not a new algorithm |
| Storage/media | Volatile/file-backed public setup; internal DAX paths | Keep the backend fixed when measuring logging or resolver costs |

Publication, recovery, reference validity and retirement ordering remain shared
coordinator obligations. Components need qualified combinations, not arbitrary
mixing of individually plausible functions.

## Logging: what fits and what needs work

Current [StreamPublisher](../../crates/wasmtime/src/runtime/transaction/persist.rs#L3222)
separates tentative bodies/index entries from the final accepted LP. It already
has single and batched object-publication paths; changing a batch size is not
a second persistence protocol. Transactional linear memory also has an undo
path. Those role-specific mechanisms are not a public choice of a global undo,
redo or log-less implementation. The checked durable module path presently
qualifies native transactional object roots, not general persistent memory.

The executable probe compares two actual toy byte encodings under the same
publication protocol. It explores crash boundaries and subsets of unfenced
atomic-cell stores, including a lost acknowledgment, abort followed by another
commit, missing committed data and lost delta bases. It checks all-or-nothing
two-object recovery, not just successful codec round trips.

With four scalar fields per toy object and one changed field, two bodies occupy
84 bytes with whole images and 56 with deltas. This excludes real runtime
headers, checksums, proofs, roots and GC metadata. Both have the same modeled
flush/fence count. It is a payload example, not a throughput or write-amplification
measurement on the actual system. Updating more fields can reverse the saving.

The important difference is dependency lifetime. Whole version 2 can be read
without version 1. Delta version 2 may require version 1 even when that version
is neither current nor part of E. Preserving E alone is insufficient. The TLA+
`DropDeltaBase` control demonstrates precisely that failure.

The current record reader/graph interface expects selected records to be
independently interpretable. A production delta implementation therefore needs:

- An explicit immutable base reference with object/version/layout validation.
- Recovery that reconstructs accepted chains and rejects missing dependencies.
- Typed field/array reads and reference tracing that account for reconstruction
  work; an edge callback cannot hide an unbounded chain decode in its budget.
- Source protection for bases and their publication/layout evidence, in addition
  to E/current sources.
- A safe materialization/replacement rule before GC retires a base chain. A
  materialized representation must retain logical version and accepted lineage;
  it cannot be treated as an ordinary byte-identical relocation automatically.

Undo-in-place would need retained preimages for E and reader versions, making
it a more invasive first experiment. A shadow/root-switch design still needs
a durable atomic selection and recovery rule; removing the name “log” does not
remove that obligation. Neither is implemented by this exploration.

See [logging notes](../../experiments/transaction-components/logging/notes.md)
and [the executable probe](../../experiments/transaction-components/logging/probe.rs).

## Addressing: preserve identity, vary resolution

There are already three different concepts in the implementation:

- Durable logical `ObjectId` in records and roots.
- Registered, Store-associated live transaction-reference handles.
- Physical source descriptors and internal record handles.

The [slot representation](../../crates/wasmtime/src/runtime/transaction/object_table.rs#L65)
is a sparse BTreeMap plus an allocation high-water mark. Recovery reconstructs
it from validated winners. This is already the full resident object metadata,
not a cache over a persistent directory.

The resolver probe implements dense Vec and sparse BTreeMap resolvers, reusing the actual
self-contained `ObjectId` definition. Contract tests cover replacement, source
mismatch, removal, physical reuse, recovery inputs and cyclic promotion alias
classes. Only ObjectId and the container algorithms come from real code; source
validation, promotion and recovery in the probe are simplified models.

For IDs 0, 3 and 4096, dense storage has 4097 slots while sparse storage has three
entries. The toy slot is 64 bytes, so the vector length alone accounts for
262208 bytes, excluding spare capacity and child allocations. Tree node overhead
is not measured. This does not establish which implementation is faster.

Actual [high-ID tests](../../crates/wasmtime/src/runtime/transaction/object_table.rs#L3759)
cover an ID near 2^40 and a metadata-only high-water mark of usize::MAX. A naive
dense runtime switch would attempt huge allocations or full gap scans. Ordered
GC iteration also currently reaches into the tree directly. The first interface
extraction must cover cursor semantics, tombstones, removal and frontier handling,
not only `lookup(id)`.

Raw-location negative controls lose the object after movement or identify a
different object after reuse. Region-relative offsets solve process remapping,
but not movement or address reuse. A stable home cell can add indirection, but
also creates persistent mapping/retirement obligations that conflict with the
decision to avoid a redundant persistent directory. Generation-qualified names
are another real naming experiment, but affect durable encodings, granules,
allocators, promotion and handles. Do not force either into a resolver-only port.

A second [naming probe](../../experiments/transaction-components/addressing/naming.rs)
compares fresh monotonic names with generation-qualified reusable slots. The
latter saves logical slot space by carrying allocation lifetime in the name;
it must reject exhausted generations rather than wrap. This is a real naming
variation, still only a standalone model. A production design must retain
durable allocation-generation authority even after all old object records are
reclaimed. This is additional persistence work, not a free reuse of physical
chunk generations or a claim of better performance. New formats may reject old
stores; no migration layer is proposed.

See [addressing notes](../../experiments/transaction-components/addressing/notes.md)
and [the resolver probe](../../experiments/transaction-components/addressing/probe.rs).

## Candidate transferable boundaries

These are language-neutral proposed operations, not newly implemented public
Rust APIs. Favor compile-selected concrete implementations on access paths.

```text
PublicationEncoding
  prepare(previous, typed_update) -> bytes + dependency_refs
  decode(selected_record, dependency_reader) -> checked_typed_contents
  dependencies(selected_record) -> resumable dependency enumeration

PersistenceProtocol
  prepare(attempt, publications) -> prepared_publication
  accept(prepared_publication) -> NotCommitted | Accepted | OutcomeUnknown
  recover(storage_evidence) -> accepted_versions + required_dependencies

ObjectResolver
  lookup_current(object_id) -> current_entry | missing
  install(object_id, expected_entry, replacement) -> installed | stale
  remove(object_id, expected_entry) -> removed | stale
  next(cursor, budget) -> candidate + next_cursor | end | yield
  rebuild(validated_winners, allocation_frontier) -> resident_resolver
```

The storage port remains append/read/flush/fence/retire. Encoding describes what
is logged; the protocol describes when it becomes accepted. Both must disclose
dependencies to recovery and GC. This separation avoids calling two encoders
two complete commit protocols.

ObjectResolver maps current logical identity to resident metadata. Visibility
and the retained E reader still choose versions; `lookup_current` cannot serve
as a replacement for either. A name allocator/encoding would be another port if
a second naming scheme is actually chosen. Live-handle registration and source
generation validation remain explicit adapter obligations.

## Model checking and qualification

[Three finite TLA+ models](../../experiments/transaction-components/models/README.md)
check publication dependencies, relocation/mapping ordering and name reuse.
Five complete safety searches cover whole-image logging, delta logging, logical
addressing and both naming schemes. Nine faulty variants target omitted safety
steps; three negated witnesses cover recovery followed by publication/relocation
and qualified slot reuse. The ledger records the seventeen expected outcomes. These are safety searches and
reachability checks, not progress proofs or runtime refinement proofs.

Initial model runs exposed an unconstrained Boolean assignment caused by
expression precedence and a mixed-type empty-name sentinel rejected by TLC.
The assignment and sentinel were corrected, and the complete gate was rerun
against frozen corrected inputs. Superseded and final runs remain in
the external evidence directory; malformed models were not counted as expected
counterexamples.

The [evidence ledger](../../experiments/transaction-components/evidence/validation.json)
records final probe commands/results, frozen inputs and model log hashes. Rust
probes deliberately model atomic cells/records, not cache-line tears, filesystem
errors or arbitrary CC/backend combinations. No production suite is claimed for
these alternative algorithms because none has been installed into the runtime.

| Final frozen check | Result |
| --- | --- |
| Sparse/dense resolver contract probe | 5 passed |
| Monotonic/generation-qualified naming probe | 6 passed |
| Whole/delta logging and crash-image probe | 9 passed |
| Formatting and warnings-denied test compilation | All three passed |
| TLA+ models | All 17 expected outcomes matched |

Reproduce all checks with
[`experiments/transaction-components/verify.py`](../../experiments/transaction-components/verify.py).
The [experiment entry point](../../experiments/transaction-components/README.md)
and [evidence guide](../../experiments/transaction-components/evidence/README.md)
describe frozen inputs and the finite scope.

## Recommended next implementation

1. Extract the existing sparse-slot operations behind a compile-selected resolver
   boundary, preserving its high-ID/frontier/ordered-cursor behavior. Establish
   a second representation only for an explicit workload/domain it can support;
   do not weaken sparse correctness to make the comparison pass.
2. Keep current whole-image publication as the baseline encoding. Add the delta
   dependency/decoding port and model its materialization/retirement integration
   before enabling a runtime delta choice. Reject unsupported combinations.
3. Run the same application through both qualified choices and compare log bytes,
   lookup cost, resident memory, recovery cost and GC retention. Include sparse
   IDs, broad updates and long update histories so advantages are not assumed.
4. Decide with the advisor whether resolver variation satisfies the intended
   addressing experiment. If key-versus-address naming is required, specify its
   larger identity, movement and reuse protocol separately.

These are follow-up implementation tasks, not production features completed by
this branch. The current runtime remains the correctness baseline.
