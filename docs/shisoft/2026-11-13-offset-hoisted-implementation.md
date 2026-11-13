# Hoisted direct-offset read checks: implementation ledger

Baseline `26223e7c3b3b9ab42319fefc8b5cc85b737d188f` contains the completed
borrowed-offset reader and optimized table reader. Work is isolated on
`research/offset-proof-hoist-2026-11-13`.

The [model gate](2026-11-13-offset-hoisted-model.md) passed 112 expected outcomes:
46 exhaustive safety cases, 48 negative controls, and 18 reachability witnesses.
The parent independently verified every source/log hash and zero queues for
safety runs, then committed the frozen evidence at `a54dea8860` before changing
production. Contract and model limits were recorded at `b726f069c2`.

## Changes

- Cold view construction authenticates the exact native mapping, then validates
  the complete payload allocation and every touched block under actual User
  protection. It derives request shape/count through the existing checked
  projection and certifies native stride/prefix arithmetic. An incomplete or
  malformed range never mints a warm view.
- Cold insertion authenticates the actual cache segment, original physical
  anchor and full transaction/snapshot/workspace/read-version key. Private
  ownership and boundary invalidation retain these fixed facts.
- Warm projection checks request kind/index and uses the checked native mapping
  range. It removes repeated binding equality, allocation/tail arithmetic,
  per-field block-proof scans and header/shape decoding. Array length comes
  from certified immutable metadata. Scalar/reference value decoding remains.
- The warm caller borrows the cache in place alongside separate read-only State
  fields. No callback receives mutable whole-State access. An RAII owner clears
  capabilities before guard release on error/unwind; success needs no cache
  take/restore or restoration revalidation. Existing detached helpers remain
  for paths whose callbacks can access State.
- Keep staged-value priority, read permission, active/thread/terminal context,
  unchanged selection context, live admission, and single-version semantic
  certification (the second iteration below uses post-only validation). Fixed-snapshot MVCC semantics are preserved. Parent
  mapped decoding and post-CC validation end before child resolution or cache
  replacement. Child identity admission grants no payload read permission.

There is no persistence-format, guest-ABI, poll-placement or collector-interface
change. Offset serialization tag 9 and table tag 11 remain valid. No decoded
persistent payload cache, address directory, compatibility layer or changes to
original Wasmtime GC were introduced.

## Comparison and direct-reference requirement

The [table lookup amortization explanation](2026-11-12-table-borrowed-implementation.md#how-table-lookup-is-amortized)
describes the eight-entry selected-body cache, per-hit work and invalidation
boundaries. A repeated table field read can reuse its selected body, so the
comparison includes more than the cost of resolving an ObjectId.

The intended direct-reference path is **read through the mapped offset and chase
the forwarding/version chain, without acquiring an object-access scope for each
dereference**. Select the appropriate committed version before exposing its field
result. Moving links and MVCC visibility still need their publication and
selection rules; the reference's physical address should locate the record.

This is a design requirement beyond the implementation measured above. The
current offset reader still performs cold scope/version selection, mapping pinning
and certification on cache misses and after execution-boundary invalidation.
Warm projections reuse those facts. The recorded check reductions do not claim
to have implemented an acquisition-free dereference path on every access.

A read barrier is allowed, with the explicit cost target **no more addressing
and barrier overhead than the current optimized, amortized object-table path**.
The intended common path is mapped-address calculation, the necessary atomic
forwarding/version observation, and the selected field load. Per-dereference
scope acquisition, mapping pinning, source leases, mutexes, Arc ownership changes
and repeated allocation/block-proof validation do not belong on that common
path. Uncommon resolution or repair work needs a separate slow path; its
frequency and cost must remain visible in results.

Evaluate the target in two ways: compare addressing/barrier work using equivalent
value representations and visibility rules, and compare the complete field-read
path including decoding, transaction checks, polls and slow paths. Use the current
optimized table reader as the control. A cheap isolated barrier cannot establish
end-to-end parity by excluding costs paid by the actual offset implementation.
Model checking establishes safety obligations and which observations can be
removed; profiling and matched measurements establish cost. The current measured
offset/table warm-read gap means this performance target remains unmet.

GC and the storage mapping must make direct loads safe: a reader must not lose
its mapping or encounter a reclaimed/reused chain node while following links.
A possible approach is stable mappings with mutator epochs and deferred reuse,
managed at execution boundaries. This needs a separate model-checked design;
replacing explicit per-object acquisition does not by itself establish those
lifetime guarantees. Transaction permissions and snapshot semantics remain
separate language obligations.

## Tradeoffs to measure

Whole-payload block validation moves work to cold acquisition and is linear in
the payload's block span. It can make first use of a large object more expensive
while amortizing warm access; measurements must report both. The four-entry
record proof cache can evict without undoing the whole-range certificate, because
actual admission prevents reuse and the pinned mapping retains immutable bytes.
Dynamic validity checks remain: this is not a globally unchecked read path.

Direct-offset still reads encoded persistent payloads. Table MVCC can project
an existing decoded historical payload in RAM. Their comparison therefore
includes representation and runtime differences beyond address translation.

## Validation and measurements

Native results, static review, exact source identities and paired performance
will be recorded here after freezing the implementation. The comparison uses
previous offsets, reduced-check offsets and current optimized tables with the
same guest/driver/compiler/parser, both visibility modes, nine graph/update
workloads and fresh separate stores. Local file-backed NVMe measurements do not
establish Optane/PMEM performance or raw field-load latency.

## First frozen iteration

Runtime change `258c3cbcd9`; tooling/source freeze
`b0d5b2f6e70e52067d2e4971d36dbd96c8b2e265`.
Astra's review found an early context-error return before the cleanup guard.
Preflight now holds its Result until the guard owns the cache. A real certified
receiver regression warms through the public read path, forces a TLS mismatch,
and verifies zero further exposure, empty cache, actual permit destruction and
successful GC admission. The focused MVCC check passed; full single/MVCC gates
also exercise it. Twelve focused borrowed-reader checks passed as well.

The exact frozen source passed **10,395 native invocations across twelve
profiles**, **114 supplemental policy invocations**, zero failures and 98
existing ignored invocations. All **324/324** matched benchmark processes passed
the graph/value/alias/commit/GC/reopen oracles. All four changed Rust files pass
formatting. Earlier diagnostic smokes are excluded from frozen counts.

Compared with previous offsets, warm scalar paired-median ratios are
**0.983–1.032 single-version** and **0.883–0.917 MVCC**. Mixed-alias ratios are
**0.951–0.984 single-version** and **0.933–0.960 MVCC**. First-alias totals reach
**1.263** of baseline; first-use full-range validation is a tradeoff, not an
isolated measured cause. Current tables remain faster on warm scalar cohorts:
new offsets take **1.569–1.765× single-version** and **2.088–2.381× MVCC**.
The measurements do not justify claiming the overall gap is solved by this step.
See the preserved [first-iteration report](offset-hoisted-stage1-performance-2026-11-13/SUMMARY.md).

The next model gate examines two remaining costs: post-decode-only semantic
validation with exact-version canonical recertification, and certifying every
cached frame's immutable identity binding at its destination insertion. It is
checked outside the repository while the first campaign stays frozen. No
second-iteration production change precedes that gate. A speculative decoder
Result must be held through semantic certification, including malformed-value
errors; merely delaying successful values would be insufficient.

## Second iteration: post-only certification and owned identity frames

The fresh [follow-up gate](2026-11-13-offset-post-only-model.md) ran outside the
repository while the first campaign stayed frozen. It passed 66 expected
outcomes: 30 exhaustive safe cases, 17 exact negative controls, and 19 witnesses.
The parent independently verified source/log hashes and safe exhausted queues,
then committed the unchanged gate at `e927e6a179` before production changes.
Together the two gates cover **178 expected outcomes: 76 safe, 65 negative,
and 37 witnesses**, under their documented finite component assumptions.

Runtime/test implementation: `de1d1b406ffa3c2e3bb6010f9d2817fac1b1f9cf`.

- Single-version warm reads hold the decoder Result, then validate their saved
  semantic witness. A mismatch calls canonical certification for the exact
  selected `read_version`. Success linearizes the owned result under that lock;
  another atomic reload is unnecessary. None discards it and requests strict
  fallback; canonical errors propagate with cleanup. A body-dependent decoder
  error is held through this protocol too. Fixed-snapshot MVCC remains unchanged.
- Every inserted/replaced physical frame authenticates against the destination
  cache's actual segment, guard, source, nonce and raw key. Warm child projection
  then uses the certified identity and preserves the encoded-ID comparison.
  New child insertion is deferred until the mapped callback, semantic validation
  and projection closure have completed.
- Metadata-only cached identity borrows its owner in place and checks live
  admission on actual hits. It grants neither payload permission nor a snapshot
  and needs no duplicate active/TLS check: cast/permission callers own those
  checks. Null/nonpersistent words and cache misses expose no facts and retain
  ordinary fallback without an admission failure.
- With no production detachment/restoration caller left, remove that helper,
  its offset-only restoration revision and four obsolete helper tests. Actual
  in-place error/unwind cleanup, receiver-before-permit destruction, checked
  non-wrapping nonce advancement and workspace-clear-before-wrap remain.
  The table reader and its restoration counter remain outside this change.

Astra reviewed all adapters, the unsafe contract, exact-version recertification,
post-closure insertion and the null/cache-miss behavior, returning static GO.
Pre-freeze smokes passed thirteen MVCC owner/identity tests and sixteen
single-version tests, including unrelated-authority recertification without cold
scopes, stale malformed Result suppression on version mismatch, and certified
error cleanup. The final exact-source matrix and measurements are recorded
separately below; those diagnostics do not replace the frozen gate.

## Final frozen qualification and comparison

Frozen source: `0826713fe1b2d37b250676705f8c2a36342b7e1b` (runtime/test
change `de1d1b406f`). All **10,422 native invocations across twelve profiles**
passed, with zero failures and 98 existing ignored subprocess-entry invocations.
The supplemental helper/view matrix passed **114** invocations. After timing
finished, the already compiled policy binaries also passed **109 actual State
protocol/identity invocations**: sixteen under each of six nondefault single
policies and thirteen under optimistic MVCC. The final total is **10,645 passing
invocations**. These repeat cases across feature profiles and do not constitute
full language suites under every concurrency policy. All five changed Rust files
pass targeted formatting; native/policy receipts bind the exact frozen source.

All **324/324** final benchmark processes passed graph, values, alias, commit,
collection and reopening checks. The four control executables are byte-identical
between campaigns. Candidate binaries were rebuilt and hashed in the same owned
Cargo cache; no old candidate executable was reused. The extra policy-State
checks ran only after all timings completed.

Against previous offsets, warm scalar paired-median duration ratios are
**0.708–0.885 single-version** (11.5–29.2% less time) and **0.892–0.927 MVCC**
(7.3–10.8% less time). Mixed-alias ratios are **0.911–0.971 single-version** and
**0.965–0.997 MVCC**. The current table reader remains faster on warm scalar
cohorts: final offsets take **1.432–1.631× single-version** and
**2.125–2.369× MVCC** of its time. First-alias totals against baseline offsets
range **0.843–1.043**; update totals range **0.989–1.016**; explicit GC totals
range **0.979–1.024**. This is not an all-operation speedup claim or a measured
cost decomposition. Separate campaigns do not isolate phase-2 versus phase-1
causality.

The [final report](offset-hoisted-performance-2026-11-13/SUMMARY.md) retains full
cohort/trial tables, raw native/measurement receipts, commands, source and binary
identities, and both model gates. Measurements use a shared Linux host, local
file-backed NVMe, one retained-graph collector and lock-based concurrency policy;
they are neither Optane/PMEM results nor a full components performance matrix.
The scalar figure measures checked guest batches including polls/transaction
boundaries. Full-payload cold certification remains linear in payload blocks;
large-payload first-use scaling is not established by these small fixtures.
The table MVCC representation can use decoded history in RAM while offsets
project encoded physical bytes, so the remaining gap includes representation
and runtime work beyond address translation.

Astra independently reviewed the final counts, receipt/binary hashes, paired
calculations, all 138 cohort rows and caveats, returning GO with no blocking
fixes. The [review record](offset-hoisted-performance-2026-11-13/REVIEW.md) and
hashed evidence bundle preserve the final qualified result and both iterations.
