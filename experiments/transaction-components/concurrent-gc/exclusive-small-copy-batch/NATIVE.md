# Minimal native integration sketch

This is a design sketch, not a Rust patch. Keep the block-region raw methods
and their slot/claim types unchanged.

## Existing compatibility evidence

- `block_region/gc_copy.rs::gc_reserve_copy_extent(len)` checks `len >= 56`
  and reserves raw bytes. It does not require one encoded object. Its claim
  fixes the real tail, exact length, region incarnation, chunk metadata,
  generation and stream sequence.
- `gc_write_copy_extent` accepts ordered bytes within that claim, limited
  to 4096 per call. A concatenation is ordinary raw data to this method.
  It checks touched block identities and uses existing backend persistence.
- `gc_finish_copy_extent` requires `written == extent.len`, validates the
  complete claim, advances the actual tail to `start + extent.len`, flushes,
  fences, and releases the same RawCopySlot. It does not parse a single
  object header. Thus aggregate finish needs no native tail redesign.
- `GcObjectValidation::from_reference(ref, unpublished=true)` permits an
  object inside allocated capacity beyond the old tail while checking
  record headers, all physical spans and the expected CRC. It can validate
  each partition independently. It must receive a reference constructed
  from the owned aggregate reservation, not an arbitrary address.
- `GcCopyBatch::stage/publish` already handles independent source and
  destination proofs, exact expected resident entries, one same-scope
  certificate group, one LP, and replay after uncertain publication.

Do not call `finish_gc_object_copy` once per partition: that wrapper expects
one GcObjectCopy's source/destination lengths to match its raw reservation
and consumes its unique token. Do not fabricate a GcObjectCopy for the
concatenation: its object header/CRC identity would be invalid.

## Private process-local batch state

Put a sibling private batch owner in `transaction/persist/gc_copy` with:

- scope and at most 32 validated source proofs;
- a Vec of at most 4096 encoded bytes, built using ranged source reads;
- exact per-record offsets/lengths and unpublished destination references;
- one `Option<RawCopyReservation>` and aggregate write cursor;
- one current ranged destination validator and completed unpublished proofs;
- a closed/failed state that cannot be reconstructed from addresses.

Expected resident entries and the deferred next candidate belong to the
existing PreparedControlCapture owner. Drop the batch/token before its
PreparationExclusion, matching current field-order requirements.

For each selected source, retain the existing fixed identity/provenance
checks. Copy bytes from that source in current-budget ranges, retaining
the source proof until publication. The aggregate buffer is process-local
scratch; an error during collection can simply discard it before reserve.
Once a raw reservation exists, drop/error follows the existing abandoned
slot and refresh protocol.

After collection, checked-add all encoded lengths. Reserve exactly that
sum. For partition offset `p`, compute the destination absolute byte address
from `extent.block * block_size + extent.offset + p`, then derive its block
and in-block offset. Set chunk/generation from the reservation; retain
incarnation/region/object/version/layout/checksum from the matched source.
Require each end to stay in the reservation, ordered without gaps or overlap.
Do not insert padding between encoded records.

## Adapter surface

Use the existing DurableRegionStorage operations for reserve/write/finish.
No new block-region method is necessary. A small private TxDurableLog/storage
adapter can provide the following conceptual operations:

1. Begin the aggregate from the validated bounded plan/buffer, reserving
   the total and returning its owned cursor and partition references.
2. Advance aggregate writing by the current byte budget via
   `gc_write_raw_copy`, retaining the one token on successful partial writes.
3. Advance one partition's existing GcObjectValidation with byte/block caps.
4. Check every completed unpublished proof's fixed metadata and exact
   partition binding, then consume `gc_finish_raw_copy` once. After success,
   return a closed batch from which proofs can be promoted/staged one at a
   time. An error leaves no reusable raw token or closed batch.

The concrete method split can follow nearby storage traits. Keep the
adapter private; do not expose address-only publication or writable
destination capabilities. Existing single-object methods stay unchanged.
Use `with_shared_storage_lock` for each native operation and reader access,
as current raw copy does. Keep each body flush/local fence and final
tail flush/fence inside the same native call.

For a RegionSet, bind the entire batch to one `GcCopyScope`. Route only to
that region, remap every source/reference/validator to region zero while
inside its backend, and restore the original region index on **both success
and error**, following current single-copy routing. A different-scope next
candidate closes the current aggregate and remains unconsumed.

## Control state integration and accounting

Branch only from exclusive **table** control preparation after a source is
validated and known not to have a reusable committed certificate. Collect
more same-scope small sources with the existing ordered resident traversal.
Use an explicit suspended candidate when a source won't fit. Do not silently
skip a source because the batch is full. Source traversal progress remains
process-local and is discarded on failed preparation.

The accumulator's cap is `min(32, pending_remaining_certificates)` and 4096
encoded bytes. A private remaining-capacity accessor on GcCopyBatch is enough;
its fixed producer limit stays 64 KiB / 264 = 248. Drain an incompatible/full
existing pending group before starting another aggregate. After aggregate
finish, stage members one per metadata work unit; allow the existing pending
group to span several aggregates. Do not publish one LP per aggregate merely
because its raw destination has finished.

Charge actual source-validation reads, source-buffer reads, aggregate writes,
and destination-readback reads to the current byte allowance, without doing
two full transfers in one byte-budgeted step. An aggregate write generally
fits the default 4096-byte allowance. If the host later supplies a smaller
allowance, split writes through the unchanged raw increment method. Metadata
reserve/finish remains the same explicit synchronous category as today;
proof promotion and pending staging use per-record work units. Preserve
`copied_objects/copied_bytes` reporting at actual certificate commitment,
not at buffer completion. This path adds a bounded temporary aggregate buffer;
it does not claim the whole control preparation's memory is bounded.

At most 32 fixed proof metadata checks may be required around aggregate
close. Prefer checking one member per metadata work unit while retaining
exclusion, followed by the existing full raw extent validation at finish.
If the implementation instead checks all 32 in one close call, document and
measure that fixed extra metadata work; do not call it one object check.

Keep original single-object copy for encoded lengths above 4096 and the
Mixed cleaner. Offset control capture continues its in-place witness path;
offset-moving direct batches remain independent. Retained and parallel
collectors share the exclusive control preparation, so no collector-specific
algorithm change is required. MVCC/root/retirement admission remains held
exactly as today. The model does not license concurrent mutation or release
of those guards while an aggregate is live.

## Failure handling

Before reserve, partial collection is only bounded RAM. After reserve,
partial write/readback cannot release or reuse the slot. Failed native
finish consumes the token; discard preparation and perform existing refresh
and committed replay. A successful tail with no LP leaves complete but
unauthoritative scratch. A lost LP acknowledgement or partial installation
must replay the committed group before retry/retirement. Never attempt to
roll the physical tail backwards using a saved process-local cursor.

When the old tail survives a crash, refresh may allow overwriting the
uncommitted aggregate range with a new token. When the advanced tail survives,
new reservations start after it. Neither case gives an old reservation or
an unpublished per-record proof permission to write or publish again.
