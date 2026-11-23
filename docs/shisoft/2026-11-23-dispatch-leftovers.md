# The last two avoidable trait objects (2026-11-23)

Item 7 of the pre-freeze queue: remove the two trait-object dispatch points
of M00 0.1.2 that looked removable at no cost, (a) `MappedRegionSource` and
(b) `ErasedReaderCache`, or record why not. Result: **no code change**. Both
stay trait objects; this note records what was tried and measured. Branch
`refactor/dispatch-leftovers-2026-11-23` at base `5d2c3b1c46` (code identical
to `cde2a9326c`, the tree of the previous round's correctness matrix).

## (b) A typed reader-cache slot: tried, not adopted

`TxDurableLog::direct_user_reader` caches the offset direct reader as
`Mutex<Option<Box<dyn ErasedReaderCache>>>` and downcasts it through `dyn Any`
on every lookup (once per direct-mutator segment). `DirectUserAddressSpace` is
compiled in every build, so the slot can name it. Commit `cbe0c9afe0`
(`experiment/dispatch-reader-slot-2026-11-23`) did that: a
`DirectUserReaderSlot { reader: Mutex<Option<DirectUserAddressSpace>>, _layout: usize }`
replaced the box and `ErasedReaderCache` was deleted.

**Layout.** The earlier review (F12) expected the risk here. The padding word
keeps the slot at 24 bytes, so layout did not change: `-Zprint-type-sizes`
gives `TxDurableLog` 88 bytes with the same field sizes and order, and
`TransactionStateG` identical in the offset and table builds.

**Machine code.** Release CGU 16, built at one path for base and candidate.
Functions whose normalized code differs: harness offset 868, table 165,
offset+MVCC 1069; CLI table 404, offset 2398, offset+MVCC 1295. All 27
`.cwasm` files are identical. The offset read path changed with unchanged
source. `StableReadRange::with_range::<DirectBorrowedRead…>` became an
out-of-line function, where base inlines it into
`DirectBorrowedView::read_admitted`. Removing the trait's small items moves
the inliner's and the CGU partitioner's decisions, not the data layout.

**Instructions** (Genoa, `perf stat instructions:u` of the focused loop only,
medians of 3; per iteration, per transaction for `cold_transactions`):

| Zero case | base | typed slot (b1) | b1 + `#[inline]` (b2) |
| --- | --- | --- | --- |
| offset scalar_precast | 813.0 | 852.9 (+4.9%) | 825.9 (+1.6%) |
| offset scalar_cast | 6081.7 | 6175.5 (+1.5%) | 6148.5 (+1.1%) |
| offset array_scalar | 6293.8 | 6387.5 (+1.5%) | 6360.6 (+1.1%) |
| offset alias / round_robin | 14879.1 / 10866.3 | +1.4% / +1.3% | +0.9% / +0.7% |
| offset cold_transactions | 37315.8 | −0.3% | −0.3% |
| offset+MVCC warm cases | – | within ±0.1% | −0.5 … −3.2%, own_write +0.0% (the `#[inline]` alone gives the same, control `bi`) |
| offset+MVCC cold_transactions | 30459.5 | −0.7% | −0.7% |
| table, all 8 cases | – | identical | +0.0 … +0.6% |

The increase does not depend on where the slot is defined: an unpadded slot
(`bu`) and the slot as a private tuple struct in `persist.rs` (`b3`) give the
same +39.8 / +93.8 on offset `scalar_precast` / `scalar_cast`. b2 adds
`#[inline]` to `ImmutableMappedRange::with_range` and
`StableReadRange::with_range` (`experiment/dispatch-reader-slot-inline-2026-11-23`).
That restores the decoder's inlining, but `LockBased::validate_read` and
`release_transaction` then come out of line, so offset warm reads stay
0.7–1.6% above base. Chasing these call sites one by one would put inlining
attributes on unrelated components for a slot that runs once per segment.

**Selene A/B** (Optane data dir, CPU 14, cold 3 × 20 and warm 3 × 6 rounds,
pooled; `aabase` is a byte copy of base; idle check before every batch;
`gradle --stop` before the run). Median time against base:

| Zero case | A/A | b1 | b2 |
| --- | --- | --- | --- |
| offset scalar_precast | −0.9% | +1.3% | +0.2% |
| offset scalar_cast | +0.5% | +1.9% | **+4.2%** |
| offset alias | +0.2% | +0.2% | +0.3% |
| offset round_robin | +0.0% | −0.4% | +0.4% |
| offset array_scalar | +0.2% | **+4.3%** [+2.7, +6.0] | **+4.4%** [+3.2, +5.3] |
| offset cold_transactions | −0.2% | −1.9% | −0.4% |
| mvcc scalar_precast | +0.3% | +0.9% | −1.4% |
| mvcc scalar_cast | +0.7% | **+4.3%** [+0.8, +5.6] | +0.5% |
| mvcc alias | +1.8% | +1.1% | +1.3% |
| mvcc round_robin | +1.2% | +0.1% | +2.3% |
| mvcc array_scalar | +1.3% | +2.1% | +1.7% |
| mvcc cold_transactions | +0.6% | −2.8% | −3.4% |
| table scalar_cast | −0.7% | +1.2% | +1.0% |
| table cold_transactions | −0.6% | −3.5% | −5.1% |
| worst | +1.8% | +4.3% | +4.4% |

Both fail the 3% bound, and the offset `array_scalar` intervals lie wholly
above it. The instruction counts show the same direction. So the slot stays
type-erased. It costs two vtable calls per direct-mutator segment, about one
per offset transaction.

## (a) A static `MappedRegionSource`: measured, not attempted

A generic parameter or a `Selected*` alias needs a build-time choice, and
there is none. The source behind a record is chosen at run time: a
`FileBackedMapping` for one file-backed or DAX region, a
`CompositeMappedRegionSource` for a region set, or a `RecordBytesSource` for a
retained view. A static form would be a closed enum over these sources, plus a
`#[cfg(test)]` variant for the 26 test sources, across about 180 sites. That
is the shape measured for the log backend (`experiment/dispatch-enum-2026-11-21`,
M00 0.1.2): the match compiles to branches or jump tables, and the codegen-unit
shift cost up to 6.1% on Zero reads.

To bound what such an enum could save, gdb attribution on the harness
(`scalar_cast`, file-backed) shows that every `MappedRegionSource` call on
the read path reaches `FileBackedMapping`. The per-read ones come from
`ObjectHeap::record_matches_mapped_source`, which makes two
`storage_coordination_key_for_range` calls per check, and from one
`with_mapped_slice` in `ObjectHeap::read` on the table. Probe `p1`
(measurement only, `dl-probe.py`) called `FileBackedMapping`'s impl directly
in `record_matches_mapped_source`, through an unchecked cast. That is an upper
bound with no `match` cost:

| Zero case | base | probe p1 |
| --- | --- | --- |
| table scalar_cast / array_scalar | 8052.9 / 8784.9 | −14.2 (−0.2%) / −14.2 (−0.2%) |
| table cold_transactions | 29344.6 | −79.3 (−0.3%) |
| table scalar_precast | 1075.9 | +12.8 (+1.2%) (code movement) |
| offset, offset+MVCC, every case | – | within ±3.4 instructions |

An indirect call through a vtable slot costs one memory-operand `call`, the
same instruction count as a direct call. The callee does the work: it clones
and compares a coordination key. At most 0.3% is to be gained, against a
change that touches recovery, GC and the object heap. So `MappedRegionSource`
stays `Arc<dyn …>`.

## Bar

- Gate count: 1279 before and after (no code change).
- rustfmt (stdin, base vs candidate): no drift in the three files the
  experiment touched, nor in `immutable_read.rs` (b2).
- Interface reference: regenerated from this branch, 100% documented. No
  trait was added or renamed. `ErasedReaderCache` was never in its list.
- Correctness: not rerun. The branch changes documentation only, and its
  code is identical to `cde2a9326c` (`git diff cde2a9326c 5d2c3b1c46 -- .
  ':!docs'` is empty). That tree passed the previous round's Genoa matrix and
  Selene rows: PMEM 7/7/7, CXL 20 (1 ignored), root 101/101/115/115/112. The
  experiment `cbe0c9afe0` passes the `direct_address`/`persist::` lib tests
  in the default and offset builds (230 and 326 passed, 0 failed).

## Evidence

Genoa `~/.cache/wasmtime-dispatch-20261123/evidence` (TREES, scripts `dl-*`,
`tsizes/`, `cmp/b1-vs-base`, `ic-1`..`ic-3`, `gdb/`, `insprof/`), Selene
`/mnt/nvme-scratch/shisoft/dispatch/evidence` (`ab-ab1`, `ab-md5-1.txt`).
