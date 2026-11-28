# Two mappings and rebuildable-cell atomicity

Scoped refinement check during native integration; original 32-run evidence is
unchanged. No runtime files were edited by this reviewer.

`FileBackedMapping::clone` / `metadata_clone` share an `inner.memory` RW lock.
However, `finish_existing_file_backed_mapping` and its fixed-window variant create
new `Arc<FileBackedMappingInner>` / `RwLock` instances for independently opened
mappings of the same file. A common storage execution owner or publication gate
does not by itself exclude an independently mapped reader during a cell write.
This is a concrete missing binding if two Stores resolve cells through separate
opens. It does not assert an observed native torn read in the current tests.

`MappingCell.tla` decomposes an eight-byte copy into two partial writes. Readers
sample under their own mapping lock. A single publication writer is already
assumed. Shared-lock mode excludes readers while either partial write is active;
separate-lock mode admits a mixed cell. The decomposition represents behavior
not excluded by the proposed byte-copy API; it is not a hardware instruction
model or an assertion that every native copy tears.

Actual TLC results (one worker, seed 1):

| Configuration | Exit | Generated | Distinct | Queue | Result |
| --- | ---: | ---: | ---: | ---: | --- |
| shared.cfg | 0 | 25 | 11 | 0 | Exhaustive bounded safety |
| separate.cfg | 12 | 14 | 7 | 2 | Expected `CoherentCell` counterexample |

Run `python3 run.py` here. Exact commands and input/log/jar hashes are in
[receipt.json](receipt.json); logs preserve both results and the negative trace.

Approved refinements: route all cell accesses through one canonical mapping, or
use a common backing-scoped cell-access lock across every alias. If choosing the
latter, include any byte-slice reader whose range can overlap a cell (including
broad scans), and keep lock order consistent. The per-mapping lock still protects
mapping lifetime/remaps. Never return a borrowed mapped slice beyond its guard.
This common lock supplies the original model's atomic cell action without an
alignment-dependent atomic-pointer cast. A writer-only publication gate cannot
supply this reader/writer exclusion.

## Striped byte-access exclusion (2026-11-28)

The runtime first realized the approved refinement as one backing-wide
`RwLock`: every non-atomic mapped read or write took it in write mode, every
atomic cell access in read mode. That serialized every mapped access of a
backing, so commits of different workers into their own chunks waited for
each other (offset builds, 8 workers; `docs/shisoft/2026-11-28-offset-scaling.md`).
`ByteAccessStripes` (`block_region/append_policy/capture/byte_access.rs`)
keeps the exclusion backing-scoped and shared by every alias, but cuts it
into 64 stripes of one cache line each: each granule (4 KiB) maps to a
stripe by a multiplicative hash (modulo put the first block of every arena
on one stripe), and an
access takes the stripe of every granule its range touches, in ascending
order, in one of three classes: a write (non-atomic copy into the mapping)
alone, a read (copy out or borrow) with other reads, a cell access (atomic)
with other cell accesses. A waiting write stops new reads and cell accesses
of its stripe; a waiting cell access stops new reads. Overlapping accesses
share a granule and so a stripe; they run at once only if both read or both
are atomic. A region exempts its header and block table, which hold no
forward cell and are read and written by every commit
(`exempt_cell_free_prefix`); a cell access there is refused. A first version
kept reads exclusive, mapped granules by modulo and exempted nothing; one
stripe then serialized the workers again.

`StripedMappingCell.tla` checks this with three writes (two on one stripe,
one over every granule), two reads (one over every granule) and three
atomic cell accessors (two of one cell), each run once and acquiring one
stripe per step: `NoRace` (two accesses in progress whose ranges overlap
are both atomic or both reads) and deadlock freedom (a terminal stutter once
every access is done). Expected results (`run_striped.py`,
`striped_receipt.json`):

| config | expected | result |
| --- | --- | --- |
| `striped_safe` | pass | 19,494 distinct states, no error |
| `striped_safe_reads_exclusive` (the earlier rule) | pass | 37,071 distinct states, no error |
| `striped_safe_hashed` (another granule-to-stripe map) | pass | 22,659 distinct states, no error |
| `striped_bad_first_only` (only the first granule's stripe) | `NoRace` violated | violated |
| `striped_bad_symmetric_wait` (waiting reads also stop cell accesses) | deadlock | deadlock |
| `striped_witness_disjoint` (a write and a cell access of another stripe at once) | reachable | reachable |
| `striped_witness_shared_cell` (two accessors of one cell at once) | reachable | reachable |
| `striped_witness_shared_read` (two overlapping reads at once) | reachable | reachable |

The exemption is not modelled: it only removes exclusion between non-atomic
accesses of bytes no cell can occupy (as in object-table builds, which have
no byte-access exclusion at all), and the refusal keeps cells out of them.
