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
  unchanged selection context, live admission, and single-version authority
  witness pre/post checks. Fixed-snapshot MVCC semantics are preserved. Parent
  mapped decoding and post-CC validation end before child resolution or cache
  replacement. Child identity admission grants no payload read permission.

There is no persistence-format, guest-ABI, poll-placement or collector-interface
change. Offset serialization tag 9 and table tag 11 remain valid. No decoded
persistent payload cache, address directory, compatibility layer or changes to
original Wasmtime GC were introduced.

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
