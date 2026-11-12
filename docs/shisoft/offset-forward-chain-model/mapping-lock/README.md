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
