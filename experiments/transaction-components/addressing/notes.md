# Object naming/addressing exploration

Current module layout and commands are in the [feature guide](../../../docs/shisoft/2026-11-10-component-policy-feature-modules.md).
The qualification below records the earlier pre-feature probe; raw rustc commands
now need explicit policy cfg flags, supplied by the frozen verification runner.

Scope: `explore/logging-addressing-2026-11-09`, inspected HEAD
`7e2af92ac655e72d34adedd131c4252bd7a1d5d5`. Exploration only; no runtime switch,
logging changes, parent TLA work, commits, pushes, PRs, or upstream comments.
Root and worktree AGENTS.md read; recursive search found no nested AGENTS.md.
[Bytecode Alliance policy](https://github.com/bytecodealliance/governance/blob/main/AI_TOOL_POLICY.md)
read. Human review remains necessary before contributing.

## Finding and thesis interpretation

The meaningful experiment is **fully RAM resident dense indexed resolution versus
fully RAM resident sparse tree resolution, holding stable logical names fixed**.
This is resolver/address-resolution variation, not naming variation. It needs no
new persistent directory, object cache, eviction mechanism, or bounds policy.
The existing implementation is already sparse; presenting a sparse table as a new
object cache/directory experiment would misstate the baseline.

[arch.tex:39](/home/shisoft/Dropbox/Research/thesis/proposal/arch.tex:39) defines creation handles,
[arch.tex:41](/home/shisoft/Dropbox/Research/thesis/proposal/arch.tex:41) requires transaction visibility checks,
and [arch.tex:62](/home/shisoft/Dropbox/Research/thesis/proposal/arch.tex:62) allows a key or persistent address.
[proposed.tex:15](/home/shisoft/Dropbox/Research/thesis/proposal/proposed.tex:15),
[38](/home/shisoft/Dropbox/Research/thesis/proposal/proposed.tex:38), and
[163](/home/shisoft/Dropbox/Research/thesis/proposal/proposed.tex:163) motivate configurable addressing.
The defensible claim from this probe is flexibility of resolution representation;
it does not establish interchangeable durable naming schemes or performance benefits.

## Exact implementation anchors

Links are relative to this experiment directory and lines refer to the inspected HEAD.

- [ids.rs:61](../../../crates/wasmtime/src/runtime/transaction/ids.rs#L61): `ObjectId` is a logical u64 object index.
- [object_value.rs:50](../../../crates/wasmtime/src/runtime/transaction/object_value.rs#L50): durable reference is null=0 or object index+1, distinct from live reference ABI; lines 93–122 define the u32 transaction handle wrapper.
- [object_table.rs:49](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L49): slot contains version, persistence status and current record handle; workspace-shared identity is stable through later persistence.
- [object_table.rs:65](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L65): sparse BTreeMap plus allocation high-water mark; lines 74–114 implement lookup, resize and iteration. This is the smallest experimental seam.
- [object_table.rs:1041](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L1041): allocation distinguishes globally allocated persistent/workspace-shared IDs from local freelist reuse. Do not infer that every ObjectId is globally unique forever.
- [object_table.rs:1316](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L1316): handle reservation avoids live GC references; lines 1387–1463 preserve bidirectional associations and reject absent/dead slots.
- [values.rs:20](../../../crates/wasmtime/src/runtime/values.rs#L20): public opaque store-associated TransactionRef uses rooted live handles, not durable address bits (lines 30–94).
- [object_heap.rs:40](../../../crates/wasmtime/src/runtime/transaction/object_heap.rs#L40): TxRecordHandle is distinct from ObjectId; lines 52–68 distinguish location and encoded object header.
- [object_heap.rs:423](../../../crates/wasmtime/src/runtime/transaction/object_heap.rs#L423): compaction returns record-handle remap.
- [object_heap.rs:604](../../../crates/wasmtime/src/runtime/transaction/object_heap.rs#L604): mapped record installation validates supplied source; lines 645 onward check location, headers, identity and version.
- [persist/source.rs:1](../../../crates/wasmtime/src/runtime/transaction/persist/source.rs#L1): process-local source descriptor includes storage incarnation, region/chunk/block/generation/offset, length, object, version, layout and kind. It is explicitly not a persistent object map or reclamation certificate.
- [promotion.rs:195](../../../crates/wasmtime/src/runtime/transaction/promotion.rs#L195): graph walk reserves destination before descendants; lines 263–321 memoize local-to-persistent mapping and retain workspace-shared identity in place. Local source ID need not equal promoted ID; alias equivalence must survive.
- [object_table.rs:2881](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L2881): reconstruction sizes frontier from winners and installs checked records; lines 2953 onward expose reconstruction variants.
- [recovery/relocations.rs:360](../../../crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/relocations.rs#L360): missing selected bodies are errors, no fallback to older source; lines 373–405 validate incarnation and relocation proof preserving logical version/kind.

## Alternatives and integration footprint (estimates, not implementation plans)

| Alternative | Compatibility | Estimated integration footprint |
| --- | --- | --- |
| Dense Vec<Option<slot>> | Same logical names and durable ABI; O(1) index, O(high-water) storage and scans; sparse recovered IDs can cause unacceptable allocation | Roughly 100–250 lines in slot container and iteration callers plus focused recovery/GC tests, 2–4 files; preserve allocation errors and frontier semantics |
| Existing sparse BTreeMap | Baseline O(log live metadata) lookup; storage tracks materialized entries rather than largest ID | No switch required; use as experiment control |
| Paged/radix RAM resolver | Same names; empty pages absent; worth later measuring if dense lookup benefits matter | Roughly 250–600 lines plus 3–6 files of tests/callers; page arithmetic and iteration need care; not implemented here |
| Generation-qualified slot names | Actual naming change; might allow safe slot reuse, but current u64 index+1 ABI has no dedicated generation field | Cross-cutting: IDs, durable payloads/roots, allocator, granules, promotion, recovery and Wasm bridges; likely >10 files and format rejection design; not qualified |
| Raw process pointer as durable name | Incompatible with remapping, relocation and reuse; store-local pointers cannot identify recovered objects | Requires fixed mappings/pinning or rewriting every edge/root plus ABA protection; changes assumptions rather than substituting a resolver |
| Region-relative physical offset | Survives process remapping only; fails relocation/reuse unless augmented by identity/forwarding/rewrite protocol | Cross-cutting persistent format and recovery change; outside authorized experiment |

Dense/sparse is an honest addressing experiment even though it does not exercise
the proposal's strongest “key versus address” naming interpretation. No measured
speed claim follows from asymptotic lookup costs. Future runtime study should vary
ID density, live count, lookup locality, hole creation and recovery winner spacing;
measure latency, resident memory and recovery construction cost separately.

## Non-negotiable semantics

Stable aliases resolve to the same logical object despite changing record location.
Promotion preserves aliases/cycles by reservation and memoization, including
in-place workspace-shared promotion. Visibility/version selection remains with
transaction/recovery machinery, not the resolver. Source checks must retain full
incarnation/generation/location/layout/kind/length validation; identical version
numbers do not authorize an arbitrary physical source. Reconstruction consumes
validated selected winners, retains frontier safety, and rejects invalid/missing
selected bodies rather than falling back. Removed live handles must stay invalid
through physical and local slot reuse; existing retirement/store/root machinery
must remain. Dense iteration must not manufacture objects from holes or accidentally
change GC work accounting. No persistent directory/cache/bounds is introduced.

## Probe and limits

`probe.rs` compiles directly with rustc; no Cargo dependencies. It reuses the real
self-contained `ObjectId` from ids.rs via `#[path]`. Everything else is explicitly
**model-only**, including source tuple, storage, promotion and recovery inputs.
It implements actual Vec indexing and BTreeMap lookup/replacement/removal algorithms.
Shared contract checks exercise both, and a differential test compares all lookups
across holes. Promotion reserves IDs before descending into a duplicate-edge cyclic
graph. Reconstruction restores both cycle nodes from already validated winners.
Negative controls demonstrate raw-address relocation loss and ABA reuse confusion.

The source model checks incarnation/generation/offset and version, but does not
implement full runtime source proof validation, layout checks, crash durability,
transaction visibility, handle retirement, allocation failure handling, promotion
rollback or concurrent publication. It deliberately never reuses a logical ID after
removal: this does not qualify the runtime's local-ID reuse or live-handle behavior.
Raw-address negative controls use a simulated address map, not unsafe dereferences.
No runtime qualification, crash-proof result, benchmark, or production switch is claimed.

## Commands and results

Run from worktree root with `rustc 1.100.0-nightly (5db7f4be8 2026-09-01)`:

```sh
rustc --edition=2024 --test experiments/transaction-components/addressing/probe.rs -o experiments/transaction-components/addressing/probe-tests
experiments/transaction-components/addressing/probe-tests --nocapture
```

Initial compilation caught a model test borrow overlapping mutation (E0502);
fixed by cloning the inspected record before the second promotion call. Final run:

```text
running 4 tests
dense_contract ... ok
raw_address_negative_control ... ok
sparse_contract ... ok
dense slots=4097 sparse entries=3 model slot bytes=64
differential_holes_and_replacement ... ok
4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

4097 dense slots contain three live entries (IDs 0, 3, 4096). At the model's
64-byte Option<Record>, occupied vector length accounts for 262208 inline bytes,
excluding capacity slack and edge allocations. Sparse has three entries; BTree node
allocation overhead is not measured. This is a structural result, not an RSS claim.
Generated test executable removed after verification; source and captured results retained.

## Proposed public ObjectAddressing / Resolver contract

This is a language-neutral research API proposal, not an existing runtime API,
plugin registration mechanism, or promise of runtime interchangeability. “Public”
means the contract presented to component implementers. Transaction orchestration,
proof validation and handle rooting retain their existing responsibilities.

Abstract types:

- `ObjectName`: opaque stable logical identity in a declared namespace; never a payload address. Equality defines alias identity. Null is separate.
- `ObjectAddressing`: naming/encoding policy, distinct from the resolver implementation. For this experiment the only policy is the existing logical-index naming and index+1 durable encoding.
- `SourceIdentity`: complete authenticated storage identity, including incarnation, region, extent generation, offset, length, kind and layout; not just an address.
- `SelectedRecord`: name, logical version, SourceIdentity and record handle, supplied only after transaction/recovery selection and source validation. Slot concurrency version and encoded record version must remain distinct concepts.
- `Resolution`: record handle plus source identity, accessed under caller-held quiescence or a lease whose lifetime prevents invalidation. It is not an unrestricted persistent pointer.
- `Frontier`: logical allocation boundary independent of resident entry count.

| Operation | Required behavior |
| --- | --- |
| `ObjectAddressing.Encode(name)` / `Decode(bits)` | Canonical durable encoding, explicit null and overflow rejection; round trip preserves name equality. Does not resolve, allocate, authenticate or infer liveness. |
| `Resolver.ObserveFrontier(frontier)` | Monotonic within an allocation epoch; no object materialization, no scan through the numeric gap. Removal cannot lower frontier. Reset is a separate exclusive reconstruction operation. |
| `Lookup(name, selectionContext)` | Return Missing or a Resolution for that name and caller-selected version/source; stale/wrong-source entries return an explicit mismatch/refresh requirement. Must not silently select an older source/version. Caller supplies visibility authority. |
| `Install(selectedRecord, expectedCurrent)` | Verify independent expected name against record identity and reject duplicates/mismatch; conditional replacement rejects stale state. Logical publication authority comes from caller, not insertion into a RAM table. Under quiescence this can be a check then install; online use needs a separately specified atomicity protocol. |
| `Relocate(name, expectedVersionAndSource, validatedReplacement)` | Conditional install preserving name and logical version/kind; conflict leaves mapping untouched. Durable authorization and retention proof remain external. |
| `Remove(name, expectedCurrent)` | Remove resident mapping conditionally without shrinking frontier. Higher-level object deletion must also retire handles and bridges; removing metadata alone never authorizes storage reuse. |
| `NextCandidate(after)` | Ordered exclusive seek over materialized candidates, including explicit tombstones/nonpersistent entries when present; return candidate and inspected-work accounting. Numeric holes are not objects. No hidden scan proportional to frontier. |
| `UpdateVisitMetadata(name, epoch, transition)` | Mutate existing slot only; preserve epoch checks and pending-work counts. Never insert a slot for a missing name. Can live in a companion slot-metadata API. |
| `Rebuild(validatedWinners, frontier)` | Build a fresh resolver; reject duplicate names and independent winner/record identity or source/version mismatches. Publish replacement only after success; no partial externally visible reconstruction. Winners/proofs and handles are rebuilt externally, not persisted as a new directory. |

All allocating operations return explicit resource/representation errors without
partially changing visible mappings. No new cache, eviction, persistent directory
or resource-bounds policy is proposed. A backend unable to support a declared
namespace/frontier cannot claim substitutability. Promotion orchestrates reservation
and memoization outside this API; source-local names may map to new durable names,
while workspace-shared promotion preserves its name. Existing store-associated live
handles remain a distinct layer; Encode must not expose them as durable names.
The executable's small `Resolver` trait does not implement this full contract.

## Precise caller coupling and dense-integration correction

The earlier 2–4 file / 100–250 line dense estimate was too optimistic as a runtime
substitution estimate. It is only a small container experiment estimate. A supported
runtime variant requires an inventory of direct callers, frontier admission and GC
budget semantics; no reliable production line-count estimate follows from this probe.

- [object_table.rs:1620](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L1620): frontier observation currently calls metadata-only resize.
- [object_table.rs:1634](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L1634): `next_gc_slot` directly uses `slots.entries.range` at 1643–1644. It charges materialized false candidates, not numeric holes. `next_persistent_object` explicitly allows filtering multiple candidates and is unsuitable for budgeted traversal.
- [object_table.rs:1687](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L1687) and [1710](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L1710): visit/scanned marking directly uses `entries.get_mut`; pending counters and epoch checks must survive abstraction.
- [object_table.rs:1764](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L1764): budgeted persistent cleanup uses ordered seek, advances cursor only after successful membership evaluation and invokes slot clearing.
- [object_table.rs:2754](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L2754): clearing directly calls `entries.remove` at 2762, retires transaction handles and removes bridge associations, then updates live count. A generic container remove is not equivalent to deleting an object.
- [object_table.rs:1794](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L1794): obsolete **chunk record** cleanup uses heap record cursor, scope validation, source pins and `live_slot(...).current_record == handle`; it does not itself call `entries.range/remove` in this revision. It is coupled through slot lookup, quiescence and record identity. Keep this distinction precise rather than attributing every cleanup to the tree API.
- [object_table/chunk_cleanup.rs:34](../../../crates/wasmtime/src/runtime/transaction/object_table/chunk_cleanup.rs#L34): scope validation binds incarnation/generation/extent; source address matching is independent of logical slot representation.
- Other `indexed()` callers at object_table.rs 242, 254, 1242, 2816, 3508 and `iter_mut()` expose materialized iteration semantics. [1615](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L1615) and sparse tests inspect entry counts directly.
- [object_table.rs:3800](../../../crates/wasmtime/src/runtime/transaction/object_table.rs#L3800): extreme-ID test sets high-water to `usize::MAX` at 3825 with zero resident entries and expects immediate EOF. Tests at 3764 and 3840 use very large sparse IDs. A naive dense `resize(frontier,None)` can overflow Vec capacity, panic, or exhaust RAM; a dense numeric scan can effectively hang even without allocation. Do not run such allocation as a test. Separating frontier from vector length avoids this one allocation but does not make high sparse-ID insertion feasible. Supporting the present full domain needs sparse/paged metadata or a restricted experimental domain, explicitly losing drop-in compatibility.

## Naming alternatives: home addresses and qualified IDs

A **stable home-cell address** names an immovable small cell containing the current
payload location, not the movable payload itself. Region-relative cell addressing
can survive process remapping; absolute virtual addresses need fixed mapping.
Moving the payload updates the cell and requires ordered durable publication,
recovery and lease rules. If aliases retain that cell address across restarts, the
cell/forwarding state is persistent indirection even if distributed per object and
never called a “directory.” It conflicts with this experiment's no-new-persistent-
directory constraint. Pinning the entire object avoids the cell indirection but
forgoes movable payloads; it is not an interchangeable moving-collector design.
Home-cell reuse still needs identity qualification or non-reuse to avoid ABA.

A **region/namespace + generation + logical index ObjectId** is a true naming
variation. Region can identify a logical allocation namespace rather than the
current physical region; generation identifies an allocation lifetime rather than
every relocation. Such a name can retain a reconstructible RAM resolver without
adding persistent indirection: durable records/roots carry the qualified name and
existing authoritative publication evidence determines its location. It nevertheless
requires durable allocation-generation authority, wrap/reuse policy, wider/repacked
reference format and coordinated changes across root/payload/granule/bridge interfaces.
It is outside this probe and not a free use of existing spare bits. If region/index
instead directly encodes the current physical slot, it detects stale reuse with a
generation but still cannot locate a moved object. Preserving that old name then
requires forwarding/home cells (persistent indirection), rewriting every alias/root
with a recovery-safe protocol, or pinning. Qualification alone does not solve
relocation. A raw address has neither this ABA rejection nor a stable forwarding
identity; these alternatives should not be conflated.

## Additional test: independent recovery identity

Added `forged_recovery_record_object_mismatch` and model-only
`reconstruct_checked`: selected winner name is provided independently of record
bytes. Both resolvers reject a forged record for object 8 presented as the winner
for object 7 despite identical source/version; both accept the matching record.
The original `reconstruct` still explicitly assumes validated input and indexes by
record.object, so it alone cannot detect this forgery. This distinction prevents
claiming validation from a self-keyed record. Runtime anchor: object_table.rs 2891–2915.

Re-ran the same rustc/test commands after formatting with
`rustfmt --edition 2024 --config skip_children=true .../probe.rs`:
**5 passed, 0 failed**. The structural output remains 4097 dense slots, 3 sparse
entries, 64-byte model slot. Test executable removed.

## Parent AddressPublication.tla review (read-only feedback)

Reviewed [AddressPublication.tla](../models/AddressPublication.tla), AddressSafe.cfg,
RawAlias.cfg, RecoveredRelocation.cfg, UnpublishedCopy.cfg and checks.json. No parent
files edited; this is source-level review, not an independent TLC rerun. Logging
models/source-log lifetime are separate; no conclusion about them is inferred here.

1. **Limit the safety claim to the abstraction.** Lines 24–30 atomically persist
   writer version, mapping and body. Lines 44–52 atomically install mapping and set
   `certified`, while Crash 61–65 retains `certified`, `version`, `copyStage`, source
   and copyVersion. This assumes durable certificate/commit selection; it does not
   verify persist ordering, torn writes, certificates or multiple versions' proofs.
   If certification is intended as volatile installation state, preserving it is
   an invalid crash abstraction that can produce false safety. If intended as
   durable authorization, state that assumption explicitly. Same-version
   competing source/generation identities are absent, so version equality at 45
   is sufficient only because the model excludes that race and ABA.
2. **Crash continuation is an abstraction choice needing explicit scope.** After
   recovery, Prepared/Durable stages can resume PersistCopy/PublishCopy using
   pre-crash captured state without fresh source validation. Real recovered work
   must revalidate durable authority or restart. The model abstracts that away;
   it does not establish that pre-crash workers/leases remain usable. Only one
   crash and one relocation exist; no reuse, generation wrap or repeat-copy claim.
3. **RawAlias negative is valid but narrow.** Lines 17 and 54–59 give a stale raw
   alias to A followed by physical removal. That witnesses failure of an
   unregistered raw location under source retirement. It does not refute a stable
   home-cell address, pinned object, or lease-protected pointer. AliasUsable checks
   availability only, not identity/version: it would miss wrong-object reuse.
   RawAlias deliberately disables Commit, so it isolates relocation loss correctly.
4. **RecoveredRelocation is a positive capability witness expressed negatively.**
   `Fault="Witness"` changes no transitions. Line 89's NoRecoveredRelocation is
   intentionally false on PrepareCopy, PersistCopy, PublishCopy, Crash, Recover.
   Its counterexample shows recovery can select an authorized relocated body;
   it is not an unsafe-recovery counterexample. Labeling every expected invariant
   failure a defect would be misleading. No invalid assumption is needed for
   this specific witness.
5. **UnpublishedCopy/EarlyFree/StaleCopy controls fit their stated guards.**
   RecoverCopy can choose durable-but-uncertified C; EarlyFree can delete the
   currently mapped source before redirection; StaleCopy bypasses version
   equality. Their counterexamples identify precisely those injected omissions,
   not equivalent bugs in the runtime. MappingAuthorized alone says only that
   `certified` is true, not that a full real certificate authenticates C.
6. **Not a reclamation proof.** There are no old readers, leases, source-log,
   layout or backend dependencies. RetireSource assumes those dependencies have
   been discharged; MappingAvailable cannot authorize real physical reclamation.
   No fairness/liveness properties are checked (stuttering is permitted). The
   model usefully checks finite mapping/authorization scenarios under these
   assumptions; it should not be described as full addressing qualification.

## Actual bounded naming-policy experiment: naming.rs

`naming.rs` adds a separate dependency-free standalone executable/test probe. It
compares actual allocation, naming, validation and encoding algorithms, not merely
two resolver containers. Monotonic uses the real `ObjectId`; QualifiedName and all
allocation/address state are model-only. No runtime or durable format changed;
no persistent directory/cache added. `probe.rs` was left byte-for-byte unchanged
(SHA-256 `b712d3bd38274be85c48e894ae0ddea65b5c6fb775b591d08987b5dfc54dbafe`).

| Policy | Allocation and retirement | Toy encoding |
| --- | --- | --- |
| Monotonic durable-name baseline | Four-name namespace; issue increasing indices, never reuse a retired durable name; report Exhausted at frontier 4 even if every object was freed | Existing index+1 shape: null 0, names 0..3 encode as 1..4; other values rejected by this bounded model |
| Generation-qualified slots | Four slots, generations 1..3; reuse an empty slot with incremented generation; retire it permanently after generation 3; never wrap; at most twelve sequential lifetimes | Model-only generation in bits 2..3, slot in bits 0..1: null 0, legal non-null encodings 4..15; 1..3 and >15 rejected |

The monotonic four-lifetime exhaustion is a deliberate **finite name namespace**,
not a production RAM limit. The current sparse table does not allocate RAM per
retired logical index. This model makes no claim that qualified naming generally
saves RAM: it trades index/name space and permitted lifetimes against generation
bits/metadata and durable allocation authority. Both models have four simultaneous
record slots, but that toy representation is not a measurement of runtime storage.
Non-reuse describes this durable-name baseline only; it does not assert that all
existing runtime local IDs or handles never reuse numeric values.

Tests independently check both policies' alias identity across physical record
movement, stale lookup/free/relocate rejection after deletion and address reuse,
all four monotonic lifetimes, all twelve qualified lifetimes, permanent exhaustion
instead of wrap, and full-capacity failure without corrupting surviving aliases.
Codec tests exhaustively inspect values 0..255 plus large invalid values, canonical
round trips, invalid field bounds, and the distinction between syntactically valid
encoding and live allocation. Generation increments only on a new allocation,
not movement; physical locations remain separate from names. Neither codec alone
authenticates an object or permits dereference.

Integration costs remain cross-cutting, not just a slot-table switch:

- **Format:** qualified identity must be represented consistently in durable roots,
  payload edges, record headers, logical granules and checksums/proofs. The toy
  codecs overlap numerically and have no version marker; they must not coexist
  untagged in a real format. Require explicit format rejection and coordinated
  changes, rather than interpreting old name bits under the new policy. This
  model deliberately does not propose a production bit split or format transition.
- **Allocation/recovery:** recover the monotonic allocation frontier even when
  higher names were deleted; for qualified slots recover issued generations and
  permanent retirement, including empty slots, before issuing new names. Committed
  durable authority is required to avoid issuing a name twice after a crash.
  This could use existing publication evidence if sufficient, but the probe does
  not establish sufficiency or authorize a new persistent directory. If available
  evidence cannot reconstruct issuance state safely, this policy is not yet
  feasible under the no-directory constraint. Fixed RAM arrays here are volatile
  test fixtures, not a recovery protocol.
- **GC/promotion/bridges:** use the complete qualified identity in edges, marks,
  roots, promotion memoization, source checks and handle associations; retire
  handles before reuse and reject old generations. Reclamation must still satisfy
  leases and independent backend/recovery dependencies; name expiry does not
  authorize freeing storage. Promotion must preserve alias classes and cycles.
  Existing resolver-probe cycle tests are separate; naming.rs does not qualify
  promotion, concurrency, GC or crash reconstruction.

Thus this is an actual **naming variation** complementing the earlier resolver
variation, with >10-file/format-wide runtime impact still anticipated rather than
implemented. No performance, RAM-saving, crash-safety or runtime-qualification claim.
Parent reports NameReuse.tla/cases now model no-reuse, qualified reuse/exhaustion
and reusedIndex/wrappedGeneration controls; those parent files were not edited or
independently checked here. Parent's reported same-record-type Empty correction
is separate from this Rust probe.

Final commands, run from worktree root:

```sh
rustc --edition=2024 --test experiments/transaction-components/addressing/naming.rs -o experiments/transaction-components/addressing/naming-tests
experiments/transaction-components/addressing/naming-tests --nocapture
rm experiments/transaction-components/addressing/naming-tests
```

Final result: **6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out**.
Captured test output: `naming-results.txt`. Original resolver probe remains at its
previously verified 5 passing tests; logging/TLA parent checks were not rerun here.
Only naming.rs, naming-results.txt and this append were written in this final step.
No commits. Ready for parent final freeze; edits complete.
