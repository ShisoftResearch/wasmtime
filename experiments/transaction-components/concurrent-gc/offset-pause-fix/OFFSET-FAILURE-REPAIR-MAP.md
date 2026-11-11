# Offset library failures: causal repair map

2026-11-11. User now requires every discovered failing test to be repaired.
The earlier baseline comparison is historical evidence, not permission to leave
failures or suppress tests. Parent assigns implementation files and runs native
qualification. This review lane has made no native changes or native test runs.

The full current log has 268 failures, including 266 reproduced baseline failures
and two new selected-C fixtures. `offset-failure-repair-map.json` preserves a
per-test proposed routing and diagnostic status. No entry is marked fixed by
this source audit. Existing ten table-fixture exclusions also need active
capability-specific assertions or valid offset counterparts; exclusion alone
does not satisfy the new no-suppression requirement.

## 1. Valid publication fixture shared by persistence tests

`transaction/persist/gc_copy/tests.rs::publish_object` builds a draft object,
then calls `stream_sink(7)` without a publication binding. Other repeated sites
are `persist.rs::publish_single_object_publication_for_test`,
`publish_record_for_gc_cleaner_test`, and `assert_gc_mixed_log_and_cleaner`.
`persist/direct_append.rs::prepare_bound_direct_records` rejects these before
the intended collector/certificate/recovery assertions.

Cheapest reusable repair: a test fixture owning the runtime, attachment and
execution-owned native log, with a publish-batch method returning actual markers
and object locations. Follow the existing `direct_append.rs` test construction:
`create_file_backed_for_execution`, `prepare_publication_target`,
`acquire_log_segment`, target `bind`, and `bound_stream_sink`. Preserve one
binding/stream/transaction across object preparation and final LP. Do not
substitute guessed stream IDs or construct fake bindings.

Use `publish_object_publications_before_commit_with_markers` for the complete
reachable object graph and roots in that transaction. Its current offset path
intentionally rejects a root-only batch referring to an omitted object. Tests
requiring publication of a root to an existing graph should use the actual
state/commit path or an explicitly authenticated existing-object resolver;
do not weaken the publisher's missing-graph rejection.

Fixtures that assert a specific stream ID, duplicate LP or txid collision must
control and assert the issued binding identity instead of allowing a helper to
silently assign a different stream. Separate valid-publish helpers from raw
malformed-record constructors: fault tests must retain the ability to create
their exact invalid input.

`RecordingDurability` lacks direct reservation/write support. Tests of durable
event ordering can use an instrumented real reservation-capable backend, or a
test backend implementing the reservation contract and recording writes. Keep
the no-final-LP-before-commit assertion; don't change the test to assert the
backend's default unsupported error. A mock reservation must not emit data/LP
events until its write stage, and must return the exact reserved destinations.

## 2. Persisted records and roots need the selected format

`recovery.rs::tests::encode_root_object_refs`, recovery object-metadata `root`,
nonobject `publication` callers, paged tests and marker helpers assume table
roots are persisted as eight-byte ObjectId+1 values. Offset roots have **16-byte
slots**: a real durable direct-reference word followed by cached ObjectId+1;
null is two zero words. Recovery validates both the slot and its target header.

Provide a small test-owned map from identity to the actual publication marker
and generation. It is fixture construction metadata, not a runtime scan lookup
or a new persistent object table. Encode roots using those addresses. Do not
pad a logical ID to 16 bytes or fabricate an address. For rooted graphs, register
valid layouts and preserve all target header/generation/identity checks.

For persisted object bodies, use `direct_graph::serialize_reserved_graph` with
actual reservations and an explicit fixture resolver. It sets
`DIRECT_OBJECT_RECORD_FLAG` and converts reference slots to tag 9 plus physical
reference/cached identity. Simply setting the flag is insufficient when the
object contains references. Do not globally alter `encode_object_record_for_test`:
it is also used for volatile objects and the publisher's draft IR, which have
different contracts. Keep separate draft and persisted encoders.

Raw `object_metadata/tests.rs::object` and carried-record fixtures currently
write draft bytes directly through `TMemory::encode_publication_data_record`.
Their `publication` return values include CRCs, so compute these after final
encoding. Keep corrupt-header, old-version and conflicting-origin tests corrupt
in precisely their intended field.

Critical oracle: nonobject tests use `[0;16]` as a malformed global root. That is
a **valid null root** in offsets. Use `ROOT_OBJECT_REF_BYTES + 1` for malformed
framing and `2 * ROOT_OBJECT_REF_BYTES` for a forbidden two-slot global. The
obsolete-invalid-body test must still skip the malformed obsolete body while
the selected-invalid-body test rejects without falling back. Existing ranged
validation tests already use the selected-width constant.

## 3. GCIP1 is not a renamed moving certificate

`gc_copy/certificate.rs::tests::certificate`, `origin_index::tests::first` and
`successor`, `context` fixtures, recovery certificate and carried fixtures build
relocated GCRL2 chains. In offsets, GCIP1 requires predecessor zero and
`origin.initial == expected == replacement`, region zero. Those restrictions
are intentional and must remain.

Share a valid certificate fixture selected for the compiled proof kind. Keep
framing, serial, CRC, origin, duplicate/conflict, complete-group and untrusted
decode checks active for both. Build faults from a valid starting certificate
and verify that the intended gate is reached. For lineage/movement tests, table
mode exercises valid relocation; nonmoving mode exercises explicit relocation
or predecessor rejection, then verifies the valid original survivor remains
usable. Do not mutate a successor into an in-place certificate and continue
claiming that a relocation chain was exercised.

`TxDurableLog::begin_gc_object_copy` refuses offset operation without Store root
authority. Low-level offset copy tests should verify that refusal leaves
source bytes, roots, LPs and publication authority unchanged. CRC/provenance
validation can still be tested on valid direct sources before the refusal.
Tests whose purpose requires successful movement need the actual Store moving
capability profile, with source/roots/reopen assertions there. Neither replacing
every copy test by `is_err()` nor discarding its shared safety assertions is an
adequate repair. An invalid certificate never gains commitment merely by
decoding; GCIP1 authority still comes from the selected control seal.

## 4. Capability-specific oracles, not disabled tests

`transaction/tests.rs::all_persistent_gc_policy_calls` always includes explicit
object-table compaction. In the current nonmoving offset profile, its refusal
precedes the callback/visibility assertion some tests intend to exercise.
Exercise every supported policy entry with all existing permit, callback-error
and visibility assertions. Separately exercise unsupported compaction and prove
no callback/retirement effects and released permits. Do not gate the whole test
or weaken the expected errors of supported operations.

Direct reservation is currently one-native-region only; ordinary storage,
generic recovery and metadata routing may still have legitimate multi-region
tests. Separate these capabilities. For true direct-publication tests, keep an
active multi-region refusal test at the correct boundary and a valid
single-region success case. For region-routing tests that don't require object
address resolution, use valid metadata/linear inputs and preserve the original
region ownership, flush/fence and all-or-nothing assertions. Don't change the
runtime to accept unencodable regionful direct references just to pass fixtures.

## 5. Generation exhaustion: confirmed oracle mismatch

`control_reservation_geometry_generation_exhaustion_cannot_wrap` retires one
extent at `TxEntryMeta::MAX_DATA_BLOCK_GENERATION` and requires allocation to
fail even though other free extents remain. Offset references have a smaller
13-bit generation. `block_region.rs::reusable_chunk_generation` intentionally
returns ineligible for the exhausted extent, and the control simulator safely
chooses another extent. The observed successful plan is consistent with no wrap.

Repair the oracle with three cases: exhausted extent excluded while other space
is usable; all eligible space exhausted causes refusal; last encodable reuse
succeeds without wrapping and the next reuse cannot select that extent. Preserve
the no-I/O preparation assertions and inspect every returned claim. Table mode
retains its existing error contract. No production behavior change is needed
for the observed failure.

## 6. VM/host and concurrency diagnostics (parent-owned)

`durable_func_extern_registry_hooks_rebind_live_refs_after_reopen` passes fake raw
externref `0x5142` without allocating any externref. In offset mode,
`store.rs::transaction_register_durable_extern_ref` resolves and roots the actual
ExternRef. That fabricated value reaches the unallocated-GC-heap panic. Use a
real rooted ExternRef and its current raw value, then assert the durable registry
identity and lifetime behavior. Keep native Wasmtime GC algorithms unchanged.
The current test name says reopen but its body does not actually reopen a store;
retain honest naming or add the intended reopen/rebinding coverage explicitly.

The five-second `mvcc_commit_prepare_disjoint_installations_overlap` timeout is
not yet causally classified. Read worker Results and reliably release/join the
hook on failure before interpreting it as a scheduling issue. Do not increase
the timeout or reduce the assertion to eventual serial completion. If offset
publication serializes a transaction class that should overlap, that is a
runtime/design issue requiring a model before modification.

VM direct-reference/extern/i31 tests also need compile-selected real handles;
classify each before changing expected errors. The nine VM ABI failures are
not all established fixture errors by this audit.

## Model-first boundary and qualification

The confirmed fixes above repair test construction or assert the already
implemented capability. They do not authorize runtime semantic changes. Before
changing publication admission, multi-region address meaning, visibility,
certificate acceptance, reservation ownership or reclamation authority, freeze
a narrow TLA+ model with the old failure witness and safety/fault cases, then
issue implementation GO. There is no such new runtime GO in this report.

Workers should first make shared helpers correct, rerun their complete owned
test families, and report remaining first causes. Parent then reruns the full
offset+MVCC library and the corresponding table library without suppressions,
followed by supported component-profile qualification. Updated counts must
distinguish fixture repairs, capability assertions and actual runtime fixes.
