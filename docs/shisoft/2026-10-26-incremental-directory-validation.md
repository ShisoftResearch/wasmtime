# Incremental directory validation

> Historical direction, superseded by the user's explicit request to drop the
> radix directory and object-table caching, and to measure GC/recovery buffers
> before imposing bounds. Follow the revised completion plan. This file preserves
> prior evidence/design history; it is not the current implementation target.


Status: compact candidate `f6d3557109` has passed both full library suites and
clean-checkout workload comparisons in both configurations. This report does not close the seven-milestone completion plan.

## Implemented behavior

Current writers construct a stable-ID radix directory from the complete sorted
current-object sequence. Sixteen IDs share a leaf; immutable ancestor paths
cover the remaining identity bits. Equal leaves and index contents reuse exact
physical references. No dirty-ID map or extra durable change journal is added.
Object publication, relocation, and completed-liveness deletion remain the
change authority. A replacement root, exact cuts, and frontiers publish only
after dependencies are durable; the previous head remains protected through
uncertain outcomes.

`DGL2` leaves and compact `DGI3` indexes are written now. Readers retain explicit
support for positional checkpoints and fixed-width `DGI2` indexes. Migration
retains equal leaves where possible. Missing/corrupt/unsupported dependencies
are errors, including empty checkpoints; they never imply an empty object set.
Typed directory/cut membership permits actual obsolete-page reclamation while
preserving shared pages and conservative protection of unknown formats.

## Executed validation

| Check | Result | Evidence |
| --- | --- | --- |
| Incremental-directory formal gate before runtime changes | 24 expected outcomes matched: four positive, fifteen fault controls, five reachability witnesses | [Formal evidence](gc-evidence/2026-10-26-incremental-directory-tlc.json) |
| Compact directory-focused runtime tests | 67 passed; zero failed | `/tmp/transaction-gc-compact-directory-focused-2.log` |
| Clean compact default library suite | 1,418 passed; zero failed; ten ignored; 44.33 seconds | `/home/shisoft/.cache/wasmtime-gc-measurements/compact-f6d35571/default-tests.log` |
| Clean compact MVCC library suite | 1,557 passed; zero failed; ten ignored; 47.80 seconds | `/home/shisoft/.cache/wasmtime-gc-measurements/compact-f6d35571/mvcc-tests.log` |
| Clean default measurements | 36 GC rows and twelve whole-scenario summaries; frozen harness comparison validated | [Compact evidence](gc-evidence/2026-10-26-compact-directory-measurements.json) |
| Clean MVCC measurements | 36 GC rows and twelve whole-scenario summaries; frozen harness comparison validated | [Compact evidence](gc-evidence/2026-10-26-compact-directory-measurements.json) |

Focused cases include sparse IDs through the full ID range, page boundaries,
insert/delete pruning, repeated updates, empty transitions, three shared
checkpoint generations, orphan attempts, malformed lengths before allocation,
legacy migration, aliases, versions, failed publication and lost acknowledgements.
Real-file tests physically retire obsolete chunks, reuse their generation, and
reopen. Membership-only assertions are supplemented by these physical tests.

The finite gate abstracts page encodings and checks its documented bounded
histories. It is not a Rust refinement proof or an enumeration of all runtime
heaps. Compact framing therefore has separate decoder/corruption tests.

## Write and resource results

The identical-workload default comparison against instrumented baseline
`13a7ea3b952df7eca088624dd7b0574b6908a81b` reports the following final GC rounds.
Backend bytes mean successful FileBackedMapping writes during GC calls, not
filesystem allocation, flush coverage, device writes, or whole-scenario totals.

| Case | Size | Directory payload, baseline → compact | Backend bytes, baseline → compact |
| --- | --- | --- | --- |
| Unchanged | 32 | 4,504 → 0 | 32,270 → 27,550 |
| Unchanged | 128 | 17,152 → 0 | 45,134 → 27,550 |
| Few updates | 32 | 4,504 → 4,120 | 32,270 → 32,822 |
| Few updates | 128 | 17,152 → 4,648 | 45,134 → 33,350 |
| Root removal | 128 | 296 → 2,152 | 27,918 → 30,854 |
| Churn | 128 | 17,152 → 19,648 | 118,488 → 122,424 |

All unchanged rounds at both sizes wrote zero replacement directory pages.
Necessary mark/cut/manifests remain measured separately. A core scaling test
updates one leaf at unrelated heap sizes of 1, 64 and 2,048 leaves and writes
exactly sixteen nodes in each case. A dense 32-object core hot update writes
4,032 payload / 4,736 framed bytes. Those core byte counts describe a different
fixture from the end-to-end table.

The fixed-width first candidate cost 23,744 payload bytes for the few-updates
workload; compact links remove most of that amplification. Some small heaps,
root removal and churn still write more than the positional baseline, due to
fixed-depth ancestors and per-page framing. These regressions remain explicit
input to milestone 6. This report makes no universal write-volume reduction claim.

Construction holds one leaf, fifteen frames and bounded comparison scratch
within its 128 KiB reservation. The worst encoded append burst remains 24,448
bytes. Root validation reads only one root page; it cannot recursively scan
the complete directory on every cursor step. Identity and ordinal reads have
fixed-depth paths; source validation and complete recovery traversal remain
separate charged stages. Complete capture and graph tracing still read the live
heap. Process RSS does not prove component memory bounds.

Eager runtime slots, mutable overlays, historical version maps, nonobject recovery,
physical cleanup reconstruction, sustained storage envelopes and random allocator
metadata writes are unfinished work in milestones 3–7. The proposed
[bounded-access contract](2026-10-26-bounded-object-directory-contract.md) describes
the next coherent change, whose separate formal gates must pass before runtime
implementation. See the [execution ledger](2026-10-26-gc-execution-ledger.md) for
the full objective and remaining accounting requirements.
