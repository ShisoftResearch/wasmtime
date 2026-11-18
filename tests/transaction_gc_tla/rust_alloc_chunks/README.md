# Per-worker allocation chunks for transactional Rust: bounded protocol check

Run `python3 check.py` here. Requires Java and tla2tools.jar; `TLA_JAR`
overrides the default `~/.local/lib/tla2tools.jar`. The safe check must finish
exhaustively with no error. Each negative control and witness must fail with
exit 12 on its named invariant. Logs, state counts, the Java version, the jar
hash and the source hashes go to `evidence/`.

Code: `crates/transaction-sdk/src/alloc.rs` (`persistent_alloc`,
`claim_chunk`, `grow_in_place`).

## Protocol

Persistent, transactional state: a global chunk cursor, and a header
`[bump, end]` in each chunk's first granule. Volatile state: each worker
instance's hint, the base of the chunk it allocates from, kept in a
rewriter-provided mutable `tglobal`. An abort rolls back the persistent writes
and the hint together; a restart clears every hint. (Until 2026-11-18 the hint
was ordinary memory and survived an abort; `hint_survives_abort` keeps that
behaviour as a control.)

An allocation bumps the hinted chunk when its header is claimed and has room.
Otherwise it claims `ceil((header + size) / chunk)` chunks at the cursor,
writes their header and advances the cursor. A one-chunk claim becomes the
hint; a larger claim, which holds one large block, does not.

## Model

Cells are `free`, `hdr` or `data`. Each step is one whole transaction, run
atomically against the committed state, that then commits or aborts. This
assumes what the Rust path already needs: the concurrency control serializes
committed transactions and gives every transaction, doomed ones included, a
consistent snapshot. Crashes clear the hints. Bounds (`safe.cfg`): three
workers, chunks of three cells (header and two data cells), 16 cells, sizes 1,
2 and 3 (3 needs two chunks), nine transactions, two crashes.

Invariants (`Safe`):

- `NoClobber`: no committed write lands on a non-free cell, so no two objects,
  and no object and header, overlap.
- `HintSafe`: a hint names a free cell or a header, never object bytes, so
  reading a hinted header never interprets user data as allocator metadata.
- `BelowCursor`, `HeadersSane`: everything allocated is below the cursor, and
  every header's `bump` and `end` lie within its claim.
- `NoSharedChunk`: no two workers hint at the same claimed chunk. Under MVCC a
  shared header is written by both workers on every allocation, so one sharer
  can lose certification over and over.

| Config | Change | Expected |
|---|---|---|
| `safe` | none | no error |
| `adopt_unclaimed` | a hinted header reading zero is initialized in place, with a hint that survives abort | `NoClobber` violated: the cursor later hands the same chunk to another worker. With the tglobal hint a hinted header is never unclaimed; the rule stays as defense in depth |
| `large_hint_interior` | a large claim hints at its second chunk | `HintSafe` violated: the hint points into an object |
| `zombie_hint` | an aborted transaction may leave any hint (no consistent snapshot) | `HintSafe` violated: the protocol relies on opacity |
| `hint_survives_abort` | the hint is ordinary memory, kept on abort | `NoSharedChunk` violated: an aborted claim's hint names the chunk another worker's committed claim took, so both bump one header |
| `disjoint_chunks_witness` | none | `NoDisjointChunks` violated: workers do reach separate chunks |

## Limits

Not modeled: the concurrency control itself (it is assumed serializable and
opaque), alignment padding, in-place growth as a separate path (it is a bump
of the hinted chunk, the same transition as an allocation), reclamation (the
heap never frees), and tmemory growth (an exhausted tmemory traps).
