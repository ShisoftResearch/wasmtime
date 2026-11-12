# Native E-only authority source review

Source-binding GO for the reviewed patch below. No new blocker found in the
selected-member producer, enum-aware joins or cold-output validation. This is
read-only source review plus independent inspection of the parent-run artifacts
recorded below. This reviewer did not execute the native suite and does not claim
a proof of arbitrary candidate-reducer compositions. Parent owns compilation and
native acceptance; Gibbs owns the implementation.

- Fresh selected authority requires the currently selected batch and exact full
  ChainMember equality; aborted members fail and the new variant requires the
  E-only move role. An E source may originally be in the live chain; only its
  copied destination must be detached. Current/E role assignment is separately
  checked against the current directory and frozen E source inventory.
- `validate_fresh` now checks already-read outer/inner headers against expected
  object/version/layout/kind and immutable length, as well as hash and footer
  key/stamp/predecessor. This adds no I/O. `read_gc_object_ref_in_view` and the
  graph comparison also validate the physical source, shape and own semantics.
- The E preparation branch selects exact currently certified destination member
  authority, including after prior movement/carry. It does not catch a selected
  membership failure and convert it into ordinary authority. A shared CURRENT|E
  source stays on the ordinary current-source path.
- `join_member_moving` treats identical descriptors as fact-preserving carries.
  A differing later move must name the exact prior witness batch/destination,
  matching kind/publication and semantic digest. Ordinary/copy joins bind the
  exact source reference through their real certificate. Key equality alone
  never supplies lineage. Ordinary moving reducers remain separate. Conflicting
  same-epoch descriptors fail rather than selecting one silently.
- Cold `validate_moving` requires an older scoped provenance batch; fresh
  normalized records name the immediate predecessor. It requires exact committed
  detached destination membership, predecessor zero, preserved key/stamp, valid
  replacement bytes and normalization digest. Carried descriptors need not
  reopen retired source bodies, old controls or original LPs. These checks bind
  the model's selected-checkpoint transition; they do not cryptographically
  reconstruct a retired producer's work from an unauthenticated batch number.
- `object_metadata/direct_chain.rs` obtains transaction identity through the
  authority enum and records exact expected/replacement exclusions. It does not
  fabricate LP coordinates for member-backed E witnesses. E candidates remain
  subject to the existing current-role filter before application selection.
- GCMV0003 enforces exact 288/332-byte lengths by tag, zero reserved fields and
  complete decode. The ranged reader's existing ENCODED_LEN name now denotes
  the 332-byte upper bound; the synchronous codec enforces the actual tag size.

The 17-run selected-member model/receipt remains unchanged. Its checked bounded
case includes two moves, unchanged carry, source/control reclamation and recovery.
The parent-run native fixture below now establishes member-only E copy and
renewal after LP retirement in both tested feature profiles. Nonmoving unchanged
control carry between member copies remains model coverage, not a native case
established by these two runs.

## Verified parent-run native fixture

Reviewed `tests/overlap/member_source.rs` and its public Store/guest-call helpers.
The fixture does not inject State fields or fabricate opaque source authority.
Its read-only inspection helpers assert:

1. An initially unrooted resident is copied with Ordinary authority and combined
   CURRENT|E roles, then its original LP and object source are retired (or reused
   at a different generation).
2. Cold reopen removes the object from the current directory but retains its
   exact E version and scalar payload 909 with the original committed outcome.
3. The second move is E-only and names the immediate selected batch and exact
   first destination ChainMember. Its closed output is committed, detached,
   predecessor zero, with the original publication key and timestamp. The first
   destination is retired before another cold reopen.
4. The third move renews member authority from the latest selected checkpoint
   and second destination, not the previous descriptor's retired source. Another
   cold reopen preserves the third descriptor and E metadata after retiring the
   second destination.
5. Applications remain uninstantiable during unfinished exclusive tracing;
   tracing then finishes, normal graph reads succeed, the unrooted object is
   absent from current facts, and a final reopen still permits those reads.

Both stored parent commands selected exactly this test. `command.json`,
`exit.json` and `raw.log` agree on successful execution:

| Parent run | Features relevant here | Exit | Result |
| --- | --- | ---: | --- |
| native-member-e-v2 | offset, moving, reference, parallel, MVCC | 0 | 1 passed; 0 failed; 0 ignored |
| native-member-e-single-v1 | offset, moving, reference, parallel; no MVCC | 0 | 1 passed; 0 failed; 0 ignored |

Exact command arrays, original receipt paths, artifact hashes and review-time
source hashes are in [native-evidence/receipt.json](native-evidence/receipt.json).
The six original parent artifacts are archived byte-for-byte in that directory.
This reviewer independently inspected and hashed the stored evidence, but did
not rerun Cargo. The original run receipts contain no frozen source manifest;
review-time source hashes are recorded separately. All nine production-source
hashes matched the prior review at this inspection.

**Scope:** this is clean Store close/reopen on real file-backed storage, not a
process-kill/power-cut experiment. It establishes successive moving checkpoints
and fresh member-authority renewal; it does **not** insert an explicit nonmoving
unchanged control carry between member-backed copies. That carry case remains
covered by the 17-run bounded model, not claimed native coverage here. No full
suite pass or active-snapshot movement claim follows from these two focused runs.

## Final handoff at frozen production HEAD

Reviewed committed production HEAD `d81419710e718a827b0bb3d31be05eebf63bc2e7`
after formatting. The selected-member producer, exact-lineage reducer and cold
output checks retain the reviewed contract. The enum-aware stream-forgetting
checks retain ordinary-origin dependencies only for the Ordinary variant;
member provenance is carried by the selected checkpoint, not an invented LP.
No new source-binding blocker found.

Production files were clean against HEAD before and after this documentation
update. No production edits, Cargo run, or commit was made. The parent's frozen
nine-run qualification is separate and no result for that ongoing qualification
is asserted here. Both focused native run artifacts were rechecked against their
archived hashes and the original parent receipt directories. The native evidence
receipt preserves the earlier review-time hashes and adds this final HEAD-bound
source snapshot; original commands, exits and raw logs remain unchanged.

## Reviewed source SHA-256 at d81419710e

- `crates/wasmtime/src/runtime/transaction/persist/direct_move/source_authority.rs`: `5ae93b87d60bea868de16e1abe03100f4a4f8063d594c7cfa12c8e7019cf82af`
- `crates/wasmtime/src/runtime/transaction/persist/direct_move.rs`: `ba5a22a2e5ef60e76f0f5a058458f5bea251af4d5fa8dc9876aee1206d8baf5a`
- `crates/wasmtime/src/runtime/transaction/state/direct_moving_gc.rs`: `4e09bf4671cecde82f42c3542b6e1daae23140632569c45b6632afd22633524f`
- `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/relocations.rs`: `bc846eab35ca42c5195ac5e600db63901ac0b37554b08fad52d895f296131875`
- `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/relocations/member_moving.rs`: `93a0a31f06d32495ad5983460af79fb21f51953a1339a61208a9e2ea7b13d6f2`
- `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/control/semantic/direct_move.rs`: `9270a1abbd9649fd44b001b04bc97beff49b8f3fe082d034a31c88ef172067c8`
- `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/control/semantic.rs`: `4ee350618158043cfe2e286b6bfdb7f292677d3a42ed7b629548ae5e3578ea60`
- `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/object_metadata/direct_chain.rs`: `6b8b3ab066e4542a7ad253e98f743d099fd12600ff02622fd2f311654a80d6dd`
- `crates/wasmtime/src/runtime/transaction/persist/gc_control/ranged.rs`: `b83dc5f58a6b069cff7b22ba461dea2221a0ef9562655510b0dc4d50066d5da1`
- `crates/wasmtime/src/runtime/store/transaction_direct_gc/tests/overlap/member_source.rs`: `367135a9aab5011fe8b83c0406adfcde5d237abc7d343c0918d017f45f4ac71a`
- `crates/wasmtime/src/runtime/store/transaction_direct_gc/tests/overlap.rs`: `1420efaad0cc5e7f8ac98e022cc51648300dc04969728df241b31988cb2bd5d0`
- `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/control/semantic/forget.rs`: `6602e7bad3ea953d697e9f3bd406deebb4614f9864a6649e2fc7bddd6f2a004f`
