# Shared fixture API and source-review decisions

2026-11-11. Parent approved these test-only API boundaries. Darwin owns
`transaction/persist/test_support.rs`; Carver owns raw native recovery adapters;
Popper owns GC-copy/certificate fixtures. Parent owns transaction/store/VM ABI
tests and runtime corrections. No production changes in this review lane.

```rust
encode_persisted_publications_for_test(
    drafts: &[PendingPublication],
    assigned: &[DurableDataRecordPointer],
    resolve_existing: impl FnMut(ObjectId) -> Result<DurableDataRecordPointer>,
) -> Result<Vec<PendingPublication>>

encode_root_slots_for_test(
    roots: &[Option<(ObjectId, DurableDataRecordPointer)>],
) -> Result<Vec<u8>>
```

The batch encoder delegates to existing crate-visible
`persist::direct_graph::serialize_reserved_graph` in offset builds; table builds
retain draft encodings. Assigned pointers are for object drafts only, in their
input order, and name actual outer-record locations and generations. Native
offset pointers must be region zero. The resolver supplies declared existing
objects, not inferred objects from a scan. Object reservations precede edge
serialization, including cycles. Draft roots are eight-byte identity slots;
persisted offset roots are sixteen bytes. Never feed an already converted root
back through the draft serializer.

Raw codec/recovery tests can reserve/write actual native records and exact LPs
without the front-end publisher. They must preserve LP CRC, commit cut, ordinal,
generation and explicit stream provenance. Actual publisher/order tests use
real prepare-target/acquire-segment/bind/bound-sink flow. A local logical stream
label can map to an issued stream, but the test must use and assert the issued
identity consistently. Default in-memory publishers remain legitimate and need
the runtime capability correction, not blanket conversion to file fixtures.

Carver's proposed file fixture owns a map of actual committed outputs. That map
may resolve valid graph builders; missing/dangling fixtures use explicit raw
writers. Keep per-cut/version snapshots where historical edges matter. Child
reordering is valid only for tests that do not assert publication order/cuts.
Cross-region metadata merging remains a valid test even where durable direct
object publication is unsupported.

## Rejected helper and corrected boundary

The first unwired recovery helper scanned raw LPs, selected maximum versions,
rewrote already appended edges and allocated fallback referents. Source review
rejected it: raw latest LPs need not be committed, conflict/cut distinctions can
be lost, missing targets can be hidden, and post-write edits can invalidate CRC
and provenance assertions. Carver removed it before wiring any call sites.

The replacement tiny helper explicitly emits a null root in the compiled width
or sets DIRECT on a declared scalar-only body before checksums/fault injection.
Reviewed null-root substitutions in nonobject/capture tests and the I32-only
selection fixture are appropriate for native qualification. Sixteen zero bytes
are valid offset null-root data; malformed global framing must stay invalid in
both profiles (the revised 24-byte case does). These are source approvals, not
native pass results. Graph fixtures use the shared serializer, never flag-only
conversion.

An explicitly named data-only framing target builder is acceptable for tests
that inspect decoded root facts/target prefixes without object materialization.
The caller must explicitly request it, verify that no object LP was fabricated,
and preserve winner/frontier assertions. It is not an implicit missing-target
fallback and must not be used by full-graph positive or dangling-object tests.

## Certificate and tracing scope

A selected-proof constructor may derive valid GCIP1 from a known-valid template
before fault mutation: original/expected/replacement equal, predecessor zero.
It must never normalize the malformed certificate or successor under test.
Test naming/documentation must make that distinction visible. Table GCRL2
movement and offset rejection retain their respective assertions; common
provenance and unchanged-state checks remain active.

`ObjectTable::persistent_recovery_gc_report` remains a supported logical-ID
tracing oracle under offsets. Its slot decoder reaches
`ObjectValueAbi::from_parts/to_object_value`, which accepts direct tag 9 and
extracts its cached identity. Proper DIRECT/reference fixtures can use the same
trace assertions. This is not itself a complete physical-address validation
oracle; actual source/target checks remain separate.

Repeated GCIP1 does not imply a relocated successor chain. The real control
capture queries `committed_current_copy` and reuses the exact existing witness;
`InPlaceSurvivorWitness::prepare` requires no existing selected predecessor.
Two independently selected epochs can be tested separately; exact carried
certificate replay can be tested together. Do not change the canonical global
join to accept synthetic higher-serial predecessor-zero chains without first
showing a legitimate reachable producer and modeling the semantic change.

## Runtime gaps tracked separately

The explicit volatile/native/no-move design is frozen in
`commit-no-move/GO.md` after 15/15 TLC outcomes. It does not authorize fixture
helpers to work around real default-Store pglobal or multi-Store linear-commit
failures. Parent reported replacing the fabricated externref with a real rooted
ExternRef and splitting supported GC policy calls from the explicit compaction
refusal assertion; native results remain separate qualification evidence.
