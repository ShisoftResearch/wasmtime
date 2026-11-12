# Scoped direct-offset read optimization

Starting source: `025987b94e`, the qualified shortening implementation and report.
Worktree: `.worktrees/offset-read-fastpath-2026-11-12`.
The transaction checkout's unrelated Kotlin edits are preserved.

## Motivation and measured baseline

The preceding comparison measured complete implementations. With 128 parents
and 64 updates, repeated MVCC alias-loop iterations took 46.91 µs with shortened
offsets versus 2.12 µs with table addressing. Avoiding one table lookup did not
offset the direct path's repeated storage authentication and allocation work.

A read-heavy native `perf` sample of the frozen shortened-offset MVCC binary
used 128 parents, one update and 100,000 iterations. It reported zero lost
samples. Approximately 44% of self samples were in mapped-slice access and the
mapped GC backend's read/block-metadata routines, 8.7% in malloc/free and 4.8%
in source-lease acquisition. This is whole-process sampling, dominated by the
read phases, rather than an isolated field-load attribution.

## Candidate and proof boundary

Use a **User-only scoped reader**. The scope borrows the actual user-admission
permit. Each resolved physical record owns its source lease through all reads.
The existing strict pinned-record interface remains available for GC and pins
that outlive an application operation; it does not inherit relaxed checks.

Within that scope:

- Authenticate a complete record's framing, object/auxiliary extents and native
  chunk/tail bounds after acquiring its provisional lease.
- Validate every block touched by a requested range after pinning. Keep a small
  cache of those exact block facts; a wider request validates missing blocks,
  and eviction merely causes revalidation. A single-field read need not scan
  every block of a huge array's unread payload.
- Reuse immutable headers, version metadata, and epoch/ordinal certificates.
  Capture the shared outcome Arc with its exact membership certificate, then
  sample its state dynamically. Always read mutable forward cells fresh.
- Keep mapping read locks for each byte copy. Store offsets and validated
  extents, not unprotected virtual pointers across mapping callbacks.
- Use stack buffers for fixed-size headers, words and value slots. Whole-object
  payload requests can allocate their returned owned payload.
- Pass the initially resolved record into version selection rather than
  resolving it again for identity and navigation.

The durable-log instance can cache its native source adapter. The cache holds
no object payload or ObjectId-to-address map. It is bound to backend-instance
and runtime identity, not just a matching owner/incarnation. Release the cache
mutex before admission, registry calls or mapped callbacks.

Each scope reads fresh published region geometry. Supported growth keeps the
metadata-table base fixed, remaps capacity first and publishes capacity second.
Old validated prefixes remain valid. A newly followed target refreshes geometry
when its **complete extent**, including its end, exceeds the captured limit.
Mapped-but-unpublished capacity does not authorize data access. GC role changes,
normalization and recovery remain outside a live user-admitted scope.

These facts rely on legal immutable-record storage operations: appends publish
new records and may extend tails or seal chunks; they do not rewrite existing
immutable object/auxiliary bytes. Source leases protect allocation lifetime,
while user admission protects the current topology epoch. Neither permits
caching a mutable decision, dropping bounds checks or retaining raw mmap
pointers across remapping.

## Model and implementation ledger

Runtime edits are gated on the focused model checks and Astra's review. The
models check obligations, not an unbounded composition/MVCC/recovery theorem.
The existing visibility and recovery protocols remain the baseline contracts.

- `ReadScope.tla`: scope/lease binding, backend/epoch changes, immutable-fact
  reuse, fresh mutable samples, object bounds and mapped callback protection.
  All 24 checks passed: seven exhaustive safety cases, ten negative controls,
  seven reachable witnesses.
- `SourceProof.tla`: post-pin generation checks at the same address, complete
  touched spans, lease coverage and published tails. All 13 checks passed.
- `BlockCache.tla`: widening requests, missing block facts, eviction/revisit
  and rejection of corrupt newly touched members. All seven checks passed.
- `Geometry.tla`: all 22 checks passed (seven exhaustive safe cases, seven
  exact negative controls and eight witnesses). The combined safe case explored
  126,420 distinct states with zero states queued.

Astra reviewed the actual model sources and hashed evidence, approved the
scoped implementation gate, and required explicit session binding on version
selection in addition to the Rust permit lifetime. Production edits began
after that review. All 66 checks met their expected outcomes.

Planned sequence:

1. Finish the model gate and record exact inputs/results before runtime edits.
2. Add fixed-buffer copies, scoped record proofs and source-adapter reuse.
3. Route field, array length and identity reads through the User-only path;
   preserve permission, visibility, live/E and ABI rules.
4. Verify corruption/reuse/remap/growth, fresh outcomes, old snapshots,
   permissions/identity, and GC/recovery with both visibility modes.
5. Compare the qualified shortened-offset baseline, optimized offsets and table
   addressing using one locked native harness. Add zero-update cases to measure
   current single-version records separately from stale aliases.
6. Profile and report actual gains, remaining costs and write-accounting
   effects. Preserve failed experiments and commit reproducible evidence.

The Optane component campaign and original Wasmtime collectors remain outside
this work. No persistent directory, old-format fallback or global payload cache
is introduced by this candidate.

## Implementation review

The implementation adds a separate `persist/direct_address/user_read.rs` path.
Strict `PinnedPersistentRecord` readers remain unchanged. The durable-log cache
is tied to the log's immutable backend lifetime; supported replacement creates
an entire new log and an empty cache. A test that swapped its private transport
field was corrected to exercise the actual whole-log replacement/reopen API.

Astra's first code review identified insufficient canonical geometry checking:
a merely in-range metadata table was not enough. Every initial/refresh header
now passes the native image's canonical layout checks. Follow-up review found
no remaining core blocker. This was a review finding before adoption, not a
native benchmark result.

Early native testing compiled successfully. Its first filtered run had 18 passes
and three fixture failures: an uninitialized lease registry was treated as
missing rather than empty, independently published records were assumed to share
one allocation, and a replacement fixture attempted to change a runtime's durable
storage cohort. Preserve that run's log alongside the corrected qualification.

The four initial mechanism tests passed: selection consumes the initial resolved
record exactly once; even a shared permit cannot mix sessions; cached immutable
auxiliary metadata does not freeze a forward cell; and a 24-member walk with an
old snapshot retains at most three leases while traversing immutable history.
Final frozen qualification will rerun these alongside the existing suites.

The next broad MVCC run exposed one remaining fixture error after 2,733 passes:
the growth test used the original mapping after claiming its backing but had not
bound that write handle to the execution owner. Binding that handle preserves
the same mapping identity for growth; its targeted regression then passed.
An earlier draft had instead grown an independently opened mapping, which cannot
extend the cached mapping's virtual capacity; the test now grows the actual
source mapping. A cross-block fixture was also corrected to use native 512 KiB
blocks rather than assuming that 2,048 value slots span a block.

Changing this fixture invalidates the first benchmark-build freeze even though
no production code changed. Keep that attempt and rerun the guarded builder and
all native qualification against the corrected committed source.

## Qualified outcome

Corrected frozen source `cda1f346c3` passed all eight native profiles: **10,150
passed, zero failed**, with the same 98 existing ignored cases. The guarded
second benchmark build produced six common-harness binaries. All **324** matched
benchmark processes passed their graph, identity, checksum, completed-GC and
reopen contracts. No production edits followed qualification.

Repeated-alias duration group medians improved 76.6–77.9% against the already
shortened offset baseline, across both visibility modes and all nine workloads.
Zero-update current-child controls improved 74.1–76.0%; object-table addressing
remains faster. At 128 parents/64 updates, MVCC repeated alias iterations went
from 41.086 to 9.280 µs; table mode measured 1.580 µs. These are complete native
guest-loop costs, not isolated loads or claims about Optane.

Matched update-duration medians stayed within roughly -2.4% to +2.2% of baseline,
with wide spreads. Separate common-harness self profiles had no lost samples.
Mapped-GC read/metadata routines fell from 23.65% to 0.21% of self samples;
malloc/free fell from 9.46% to 1.54%. Source-lease acquisition is now 15.42% of a
much smaller run; its higher share does not establish a higher absolute cost.
The strict GC source path remains unchanged.

The [performance summary](offset-read-fastpath-performance-2026-11-12/SUMMARY.md)
links full tables, plots, exact source/binary bindings and the self-contained
small-evidence archive. Large binary, Store and perf artifacts stay in the cache;
binary/perf hashes are retained with the report. The archive also retains early
fixture failures and the discarded build freeze, separating them from the final
passing qualification.

Astra's final read-only review independently recomputed the duration comparisons,
verified all 324 case evidence hashes and qualification totals, and approved the
report's mapped-payload explanation and self-profile caveats without blockers.
The final compressed archive is verified independently against each member's
length and SHA-256; the report bundle binds the remaining generated outputs.

## Follow-up: correcting the architectural interpretation

The performance numbers above describe this implementation, not an inherent
cost of direct-offset references. A subsequent primary-source GC comparison and
Astra review found that per-record leases and repeated storage authentication
are choices of our current per-operation read boundary. Mature collectors use
managed-reference invariants, mutator coordination and conditional barriers to
amortize that work. The [direct-reference GC review](2026-11-12-direct-reference-gc-review.md)
records the evidence and a bounded execution-segment/receiver-capability
candidate, including its unresolved MVCC, root, mapping and progress obligations.
That replacement is not model-checked or implemented. Existing measured results
and their frozen evidence bundle are preserved unchanged.
