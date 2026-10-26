# Paged durable GC

The TLA+ gate passed before implementation. `durable_gc.rs` retains its
DGC1 collector and tests as the oracle, alongside the new paged, context,
storage, and cleaner modules. `paged.rs` uses the `GcPageStore`
contract and has no storage-wide map, set, winner index, or collected live-ID
iterator. Storage-wide maps in `tests.rs` implement only the simulated backend
and independent reachability oracle.

## Persistent representation

`GPL1` leaves cover 256 full-width identities. Zero and `u64::MAX` are valid.
Each entry distinguishes discovered, scanned, and root flags and carries a
partial scan cursor. `GPI1` immutable radix nodes have sixteen children; fourteen
levels index the 56-bit page key. Each link binds an 80-byte addressed page ref,
live/pending counts, and a pending summary. Pending lookup follows summaries
and merges the current dirty overlay, rather than searching every live page.

`PGC1` is the sole authoritative publication. It includes epoch, sequence,
retained view/generation/allocation frontier, allocation floor, root scan cursor,
phase, work/live/pending counts, tree root, and at most 4096 opaque context bytes.
The runtime owns context encoding, root capture, application frontiers, and all
context-page dependencies. External `GcGraph::root_at` can use a prefetched root
page and `Yield` when the caller must refill it. An object callback similarly
consumes bounded spans of giant arrays instead of decoding the whole object.

`durable_gc/context.rs` supplies immutable `RGL5`/`RGI5` context trees. Headers
bind a Roots/Frontier tag, level, starting byte, child span, covered length, and
checksum. The opaque 172-byte `RGC4` descriptor inside PGC1 still carries two
tree references and a root count. Positional headers permit an exact physical
dependency comparison after an aborted capture reused an epoch and sequence.
Abandoned pages are not retained merely because their epoch matches.

`recover_ref` validates the addressed manifest, schema/checksum/framing,
phase/count/coverage consistency, and root node's prefix and subtree counts.
Descendants are checked lazily with fixed-depth lookups: missing referenced
pages, bad checksums, mismatched keys/prefixes, bad flags, and summary/count
disagreements are errors. Only a validated absent link means known empty
coverage. This is not an eager whole-tree scrub. A committed manifest and the
underlying source view must come from the trusted publication protocol; checksums
are integrity checks, not an authentication mechanism.

## Bounds and publication

The dirty leaf vector grows without a configured RAM cap by default:
`PagedGcConfig::max_dirty_pages` and the public
`TransactionPersistentGcConfig::metadata_cache_bytes` are both `None`.
Memory consumption can grow with the dirty working set. Cumulative batch work,
slice budgets, phase transitions, and durability batching still request
publication; memory pressure alone does not request a default flush.

`Some` selects an explicit experimental RAM limit. At least two dirty leaves
are required, because a source update can discover a target on another page.
For this mode only, the source/target reservation is checked before the graph
callback. `from_cache_bytes` reserves fixed traversal/checkpoint paths,
source/target scratch, context copies and I/O scratch before deriving the leaf
limit. Limits must be representable, with checked allocation layout and byte
arithmetic; there is no 1024-leaf or 8 MiB ceiling. Graph adapters, backend
buffers, allocator bookkeeping and compiler stack-frame layout are outside
this accounting.

`set_config` permits relaxing or removing the RAM limit without flushing dirty
work. A smaller limit that requires shrinking the allocated dirty vector needs
a clean overlay first; a limit that already accommodates the allocation can be
installed immediately. Reducing the work limit below buffered work also needs a
flush. When replacing a clean buffer, the old allocation is released first.

`report.cache_bound_bytes` is `None` when no RAM limit is configured, or the
configured dirty-leaf reservation plus fixed scratch for an explicit limit.
`dirty_pages` counts populated leaves; `dirty_allocated_bytes` is exactly the
current dirty Vec capacity multiplied by leaf size. It is not total collector
memory or peak RAM. Peak page reservations remain available separately.

`flush_step` freezes working state, retains a fourteen-node checkpoint path,
appends one dirty leaf and its changed ancestor path at a time, and publishes
the root manifest only after all dependencies have been appended. Each call
respects its encoded-write-byte limit, including the backend's 44-byte record
framing. A minimum 8192-byte flush budget fits every single page/manifest.
Unchanged subtrees remain shared. Repeated dirty leaves may copy overlapping
ancestors more than once; unrelated leaves are never rewritten.

The backend must fence staged pages before making the manifest durable. Any
append/publication error poisons the instance, including an error returned after
the manifest committed. The caller discards speculative state and reopens the
last published manifest. Recovery never advances to an uncommitted staged root.
`contains_live` and `next_live` require completed durable liveness; partial marks
cannot authorize reclamation. There is one writer and one fixed retained graph.

## Bounded metadata retirement

`contains_page_ref` avoids both a full closure set and a full closure traversal
for each retirement candidate. A candidate GPL1 page supplies its key; a GPI1
page supplies its level/prefix. The method validates the candidate and follows
the matching position in the current tree, comparing the actual physical ref.
At most sixteen page reads are needed, independent of the number of live pages.
Shared unchanged pages return true; obsolete leaf/path versions return false.
The current manifest is retained, and older manifests are obsolete.

This method requires a completed, clean, stable publication and a known manifest
handle. It refuses to discard a previous completed proof during a partial new
epoch. Unknown runtime page formats conservatively return true. The runtime
must dispatch its root/frontier/context formats to equivalent bounded dependency
lookups and pin source/history/layout dependencies separately. Retirement must
keep this dependency cut fixed and honor physical generations and main-log
consumers. Core dependency lookup alone does not implement runtime history trim.

The integrated context lookup uses positional RGL5/RGI5 headers, with at most
eleven page reads (candidate plus ten path pages). Current roots and shared
descendants remain retained; same-epoch orphan versions compare unequal. Tags,
levels, child ranges, sizes, references, and checksums are validated along the
path. A missing current child is an error, not evidence that a candidate died.

## Exact scoped limits

- Mark leaves cover 256 IDs, including zero and `u64::MAX`; index depth is 14,
  fanout 16. Dirty leaf capacity is unbounded by default. An explicit experimental
  limit requires at least two leaves and representable allocation sizes;
  `minimum_cache_bytes` reports the architecture-dependent minimum for that mode.
- Mark membership takes at most 15 page reads; physical mark dependency lookup
  at most 16. A live successor uses at most two seeks (a conservative 58 reads).
  Pending lookup merges at most N dirty overrides and uses at most N+1 seeks
  (a conservative `28*(N+1)+1` reads). These metadata reads are separate from
  graph callback byte/work budgets.
- Core publication writes at most the caller's `max_bytes` per flush step,
  including framing; its minimum accepted budget is 8192 bytes. There is one
  in-flight publication and a fixed fourteen-node checkpoint path.
- Context writes accept at most 4096 input bytes; fanout is 64 and root-to-leaf
  paths contain at most ten pages. Each write/finish appends at most 64 KiB
  including framing. Builder buffers plus an encoding cascade have a conservative
  128 KiB reservation, released before core construction.
- For an explicit public RAM budget only, runtime reserves 16 KiB for prefetched
  root buffers before deriving core capacity. The default has no such RAM cap.
  Context building is a separate phase and does not coexist with the core overlay.

These bounds exclude the initial Store handle vector, application frontier
snapshot/map, existing object table, recovery winner vector/index, allocator
bookkeeping, compiler stack-frame layout, and persistent backend buffers.
Startup snapshot/recovery and handle enumeration also lie outside the public
slice limit; the current MVCC adapter additionally performs full admission/rebase
before entering that limit. Runtime cleanup cursors are process-local: reopening
after completed marking can conservatively defer unfinished cleanup to a new
cycle rather than resume its exact cursor. These remain end-to-end scalability
gaps; collector page bounds
must not be presented as a total Rust RAM/I/O bound.

## Validation

Initial validation passed 30 durable-GC tests (nine paged and 21 DGC1) on
2026-10-23. The command below also includes context tests added subsequently:

```sh
cargo test -p wasmtime --lib --offline -j 2 \
  runtime::transaction::durable_gc:: -- --test-threads=2
```

The new tests cover:

- All 256 bounded three-node graphs, cycles/aliases/nulls, crash after each
  published prefix, and loss of speculative scanning compared with an oracle.
- Failure before and after every append and manifest operation on a graph whose
  source/children occupy different sparse leaves. This includes publication
  committed with lost response, restart, and duplicate recovery.
- Sparse IDs zero/high-bit/`u64::MAX`, a two-leaf working limit, exact completed
  reachability, and bounded successor enumeration.
- A 1000-slot partial array cursor across restart, including scalar-only work.
- A 64-leaf tree where one changed leaf rewrites exactly fifteen pages, each
  flush call stays within its byte bound, intermediate flushes preserve the old
  manifest, and a context-only checkpoint writes zero tree pages.
- Missing current child versus missing root, corrupt framing/checksum, invalid
  phase/counts, incomplete liveness rejection, and impossible cache limits.
- Dirty growth past 1024 leaves without a memory-triggered default flush;
  relaxation/removal without flushing; explicit shrinking, representability and
  overflow checks; and preserved work/phase flush triggers.
- Shared physical refs versus obsolete versions, context publication interlock,
  and a sixteen-read maximum for dependency lookup.

Full runtime/backend integration and physical history trimming have separate
tests. These unit tests do not claim end-to-end paged root capture,
bounded reopening of the object winner index, mixed-segment cleaning, MVCC
barriers, or total runtime RAM bounds.

The combined final targeted run also passed all 37 tests (30 above plus seven
backend tests), including
`paged_gc_backend_completed_pgc_survives_physical_history_trim`. That test uses
an actual completed PGC tree, publishes a context-only checkpoint sharing its
pages, physically retires an old main-log block through `contains_page_ref`,
reopens, and verifies latest-manifest selection, live lookup, and context. The
run includes the completed-context `needs_flush` scheduling fix and the rule
that unflushed context blocks dependency retirement.

Four later context tests cover positional boundaries, bounded writes/sealing,
tag separation/shared roots/missing children/corrupt ranges, and failures before
and after every append in a 67-leaf tree. A new builder reuses the epoch and
restarts its sequence at zero, proves all abandoned refs obsolete within eleven
reads, removes those simulated pages, and still reads the successful tree.
They landed after the 37-test result above. The integrator subsequently reported
the parent's full runs passing with these tests: 1359 default tests and 1498
MVCC tests. Those runs preceded a final runtime metadata-byte reporting fix;
the parent owns its targeted recheck. These full-suite results were reported by
the integration worker, not independently rerun by the collector worker.

```sh
cargo test -p wasmtime --lib --offline -j 2 -- \
  runtime::transaction::durable_gc:: paged_gc_backend --test-threads=2
```
