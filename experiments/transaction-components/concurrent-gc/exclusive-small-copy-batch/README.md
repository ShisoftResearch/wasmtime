# Bounded small-copy aggregation under exclusive control preparation

**GO for a separate, measured Linux FileBackedMemory/table-control-capture
experiment using one existing RawCopyReservation.** Gather at most **4096
encoded record bytes and 32 records**, reserve exactly their concatenated
length once, write the aggregate through existing bounded raw increments,
read back each record, consume the existing reservation with one tail
finish, then promote the per-record proofs into the existing GcCopyBatch.
No new physical/virtual tail, raw slot, durable format, or publication LP.

This design task edits only this model directory. It makes no Rust changes,
native-test claims, or commits. The preceding Linux fence-removal task is
separately frozen in `../exclusive-copy-fences`; this is a distinct change.
Native integration details and exact existing hooks are in
[NATIVE.md](NATIVE.md). Source/environment identity is in
[native-scope.json](native-scope.json).

## Contract

1. Hold the existing PreparationExclusion and exclusive maintenance/MVCC
   admission throughout. Fully validate each source with the existing
   ranged validator. Buffer source bytes in bounded steps, retaining exact
   source proofs and expected resident entries. Only one region and storage
   incarnation may enter an aggregate. Preserve object/version/layout/kind,
   source checksum, canonical origin and predecessor semantics.
2. Bound aggregate encoded bytes, including every outer record header, by
   4096; bound count by `min(32, existing_certificate_group_remaining)`.
   Validate arithmetic before reserve. An oversize source, different scope,
   reused certificate, full count/byte bound, or end of input closes the
   current aggregate. Preserve the unconsumed candidate for the next phase.
3. Reserve the **exact total length** using the existing raw reservation.
   Partition that extent into gap-free, non-overlapping record references;
   each retains its source's logical identity/checksum. The single existing
   raw slot excludes legacy/raw/Mixed reservations until finish or refresh.
4. Append the aggregate once when it fits the current byte budget. If a
   later host call lowers its budget, continue through existing sequential
   raw writes, each at most `min(current_budget, 4096, remaining)`; never
   stall waiting for a larger budget or silently exceed it. Keep the existing
   backend flush/fence behavior inside each write call.
5. Run `GcObjectValidation::from_reference(destination, true)` for every
   partition, using the existing byte/block budgets. Do not treat a raw
   aggregate as a single TObjectPub record or a forged GcObjectCopy.
6. After every destination has complete readback, consume the one reservation
   through existing `gc_finish_raw_copy`. Its single tail update/flush/fence
   covers the exact aggregate. Only after success may individual proofs
   change from unpublished to closed and be staged into existing GcCopyBatch.
   Promote/stage one record per existing metadata work unit.
7. Keep the existing bounded certificate-group LP, exact source/provenance
   recheck, acknowledgement, installation, and retirement protocol. On any
   error/drop, discard preparation and pending RAM state, drop the raw token,
   refresh and replay before retry. A consumed token is never retried by
   address. No source is retired on the basis of raw bytes or a raw tail.

This deliberately preserves **body flush before destination readback**, then
**all readback before final tail**. That is the order of the existing raw
primitive. The earlier idea of readback before any body persistence would
require changing that primitive and is not this design.

File-backed MS_SYNC can cover the concatenation in one request. DAX remains
safe in the model only because existing per-write CLWB/SFENCE stays paired
inside one native call; the later finish may run on a different thread.
There is no cross-thread final-drain assumption. Initially route only Linux
FileBackedMemory/table control capture to aggregation. DAX, offset control
capture, offset-moving direct records, the Mixed cleaner, and large-object
copy callers can retain their existing paths without interface changes.

The 4 KiB bound is a **requested encoded byte extent**, not necessarily a
single aligned physical page. A reservation can cross a block boundary
within its chunk; reference partitioning must carry offsets correctly.
MS_SYNC page rounding can touch two 4 KiB pages. No whole-chunk flush or
allocation-size bound is claimed. Existing allocator scans remain unchanged.

## Real TLC results

All **38/38** expected outcomes matched in
[evidence/report.json](evidence/report.json), with real TLC 2.19. Inputs,
runner, configs and JAR hashes are frozen in `evidence`; logs retain complete
fault/witness traces. The runner requires a completed, empty-queue search for
safe cases, and exit 12 plus the exact invariant and nontrivial trace for
negative controls and witnesses.

| Exhaustive safe configuration | Distinct states |
|---|---:|
| SafeFileAggregate | 7,305 |
| SafeFileB1 | 1,553 |
| SafeDaxAggregate | 7,305 |
| SafeVariableLength | 32,021 |
| SafeFullWindow | 125,349 |
| SafeCountBoundary | 1,551 |
| SafeWindowBoundary | 1,551 |
| SafeScopeBoundary | 1,551 |
| SafeLargeFallback | 1,565 |
| SafeInitialLargeFallback | 25 |

The 14 negative controls detect overlapping reference partitions, mixed
storage scope, aggregate/count overflow, omitted body persistence, unsafe
DAX cross-thread draining, incomplete readback, early closed proof, early
LP, early source retirement, a separate competing raw slot, reuse before
refresh, stale-token writes, and committed incomplete DAX destinations.
They are deliberate faulty designs, not reported native bugs.

The 14 witnesses reach amortized one-body-flush/one-finish publication of
two records; completion after shrinking the host budget; File and DAX
thread handoff; partial-body crash; finished-but-uncommitted crash; lost
acknowledgement; recovery replay; partial installation; post-refresh reuse;
legacy reservation rejection; and large/scope/capacity fallback boundaries.

The model separates validation, bounded buffering, plan admission, exact
reserve, physical write, synchronous body flush, per-record readback, tail
write, tail flush/fence, finish return, proof promotion, group staging/LP,
acknowledgement, partial installation, retirement, failure, crash, refresh,
and reuse. Crash can persist any subset of written bytes and either valid
old/new aggregate tail. Source preservation is independent of raw-tail
visibility. Host budget changes cannot split a paired native persistence
call.

Bounds are two logical records, one-to-three persistence atoms per record,
one-to-four-atom safe aggregate windows, two issuing threads, and one through
four units of changing byte budget. This is finite protocol evidence, not
a proof for arbitrary record counts or full Wasmtime/MVCC correctness.
Source contents/checksums, fixed native claim identity, allocator framing,
admission, and completed retirement authority are inherited obligations.
The model checks scope and partition structure but does not reimplement CRC,
generation validation, checked integer overflow, torn-header parsing, or
physical allocator reclamation. Refresh/reuse is one terminal fresh-token
boundary, not an unbounded second collection. The native implementation must
continue to call existing validators/claim checks; this model does not
authorize bypassing them.

Reproduce from the repository root using a fresh evidence directory:

```sh
python3 experiments/transaction-components/concurrent-gc/exclusive-small-copy-batch/check.py \
  --output-dir experiments/transaction-components/concurrent-gc/exclusive-small-copy-batch/evidence-rerun \
  --jar /home/shisoft/.cache/wasmtime-component-policies/2026-11-10-final/tla2tools.jar
```

## Expected value and evaluation gate

The parent's completed Step 8 measurements removed 1,033 table-distinct
increment fences but left the median final pause essentially unchanged:
2670.16 to 2693.13 ms. Increment MS_SYNC and 1,028 per-record finishes remain.
This model targets those repeated calls. For N small records fitting one
aggregate and one host write budget, the raw phase makes one reserve, one
body flush, and one finish instead of N of each. Source validation and
per-record readback remain. Native fence behavior is retained, including
allocator synchronization; only the number of aggregate operations changes.

With a 32-record cap, a hypothetical 1,024 equal 116-byte records would use
32 aggregates of 3712 bytes. That is an operation-count illustration, not
the measured record distribution or a speedup prediction. Existing group LP
batching should span multiple aggregates; forcing a new LP per 4 KiB window
would add avoidable publication cost. The 64 KiB certificate cap remains
`floor(65536 / 264) = 248` certificates.

Before retaining a native experiment, compare the same table alias/distinct
workloads and verify raw reserve/body-flush/finish reductions, unchanged
encoded copy bytes and recovery result, and byte/work limits under budget
shrink. Large-record alias copying may gain little. Offset and Mixed paths
should continue through their old entry points. Add native tests for exact
partitioning across a block boundary, failed/lost-ack aggregate finish,
readback failure of a later member, pending-group replay, and shared-slot
exclusion; the model is not a substitute for those native tests.
