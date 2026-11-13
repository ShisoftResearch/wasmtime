# Direct-offset mutator reads: implementation and experiment ledger

This step starts at `104234e8f31634fb77f21b2c3ad43b0d33e0115d`, the qualified
scoped-reader implementation. The prior performance report remains frozen.
The change removes repeated physical admission work from common Wasm field and
length reads; it adds no ObjectId-to-address directory or payload cache.

## Evidence before implementation

Astra modeled segment protection, immutable framing capabilities, selection
context, and independent polls before production integration. The initial gate
had 49 expected outcomes; the final focused suite has 52, including empty
handoff cases. The parent independently verified the final source/config/log
hashes. See [the model record](2026-11-12-offset-mutator-fastpath-model.md) and
[the receipts](../../../tests/transaction_gc_tla/offset_mutator_view/evidence/checks.json).
These are bounded obligations with explicit native assumptions, not a proof of
the entire GC, Rust memory model, recovery, or every concurrency-control policy.

## Implementation

A Wasm segment owns actual User admission. Entry checks source identity,
incarnation, fresh geometry, and absence of pending or quarantined retirement
intents. Private framing and selected-version facts bind to the actual guard
allocation through Weak identity and to its segment nonce. Facts retain neither
admission nor an individual source lease, and never retain a mapped pointer.

An eight-entry receiver cache is indexed by original physical reference words.
It contains authority/framing metadata, not an object-address directory. The
selected historical body stays separate from the durable/raw anchor. Every
scalar or length read still checks permission, staged-data precedence, and the
policy's read version. Fresh pre/post-selection validation binds cache reuse to
the transaction, snapshot, workspace revision, and CC version. Each newly
accessed block remains validated. Native mapped-copy locks remain intact.

Cold navigation has a 32-hop limit. Long navigation and bulk reads discard the
segment and use the existing leased path. Host/GC pins retain independent
leases. No persistent format or recovery protocol changes are introduced.

Offset-enabled Cranelift code emits inline budget checks at entries, loops,
joins, and periodic straight-line sites. After 64 checks, a cold no-reference-
argument builtin discards capabilities and hands admission off and back on
while Wasm is stopped. This adds no GC service at the poll. Existing live-frame,
active-workspace, sole-Store, snapshot, publication and recovery exclusions
continue to govern moving collection. Enabling collection there would require
actual complete root inventory and a separately checked design.

Ordinary return, trap, abort, workspace switching, runtime/log replacement,
commit preparation, actual host callbacks, blocking, and suspension invalidate
protection. User hooks run outside collective mode. Internal scalar wait/yield
boundaries disable it; unsupported paths keep strict handling. The budget bounds
guest checks, not wall time inside native code, locks, I/O, bulk reads or a slow
version walk. It is not a realtime collector guarantee.

## Integration findings

1. Early compilation showed State needs Sync as well as Send for async Store
   futures. A short-lived mutex protects cache metadata; no lock spans await.
2. The first five native semantic regressions passed with moving offsets/MVCC.
3. The new mechanism test caught a host-boundary defect: optional generic call
   hooks include libcalls and are absent in no-hook builds. Required handoffs
   therefore belong at actual host callback entry/return. Generic host events
   invalidate only when running an actual user hook. Qualification exercises
   both configurations.
4. Internal fuel/epoch waits, atomic waits and async blocking need explicit
   invalidation; ordinary host hooks alone are insufficient. A conservative raw
   argument exclusion is used only when blocking releases an actual segment,
   preserving typed host callbacks' existing root-inventory protocol.

5. The first full library pass had 2,737 successes and six failures in the new
   core test fixture: it took publication admission before bootstrapping the
   stream allocator. The fixture now initializes durable authority first,
   matching production ordering; no admission check was weakened.

6. Final ABI review found that the new builtin and shared Store layout also
   require a serialized-artifact fence. Before any measurements, the initial
   release build was stopped. Offset, table/transaction and plain builds now
   use distinct new tags (6/7/8); every mode includes the tag in its cache key.
   A real-ELF regression accepts the current layout and rejects old/foreign
   layouts even with `ModuleVersionStrategy::None`. Astra reviewed this
   mechanical fence; it adds no GC or transaction semantics. The pre-fence
   qualification remains retained, and the final revision is requalified.

7. The plain-runtime embedding probe caught two feature-gate gaps: the version
   re-export was still transaction-only, and an existing extern helper called
   a transaction/GC-only function outside that configuration. Both guards now
   match their actual use. The plain probe executes four native memory reads
   before/after growth and rejects 16 stale/foreign artifacts under the two
   version strategies. Its observed ABI tag is 8. An attempted minimal-feature
   library-unit build failed on feature-dependent test imports; those logs are
   retained separately, and are not counted as passing qualification. The
   standalone probe tests plain embedding without those unit-only assumptions.

## Qualification and comparison

The campaign compares the previous scoped reader, this candidate and object
tables with identical guest code. It retains the original alias/child controls,
zero-update cases, both visibility modes and independent recovery checks. A new
pre-cast child loop isolates repeated field reads without repeating casts.
Source, common harness, compiler, sysroot and parser identities are recorded.
Final results are added only after frozen native qualification and matched runs.

## Final frozen result

At `b66e224ffe`, qualification-v4 passes all nine profiles: **10,192 test
invocations, zero failures, 98 existing ignored tests**. The plain embedding
probe passes independently. All **324 matched comparison processes** pass.

Pre-cast scalar repeat duration falls 38–60% versus the previous scoped reader;
alias repeat duration falls 40–53%. Tables remain faster: pre-cast scalar reads
take about 2.0–3.1 times table duration. Committed-update medians versus the old
offset reader are broadly unchanged; this is not a write advantage over tables.
First post-update reads are mixed: the two MVCC/64-update groups have 13.7%
and 17.4% higher matched medians, with broad spreads. This tradeoff accompanies
the warm-repeat improvements. Fresh matched profiles identify capability-cache
lookup/copy work among the remaining costs. No new GC service, raw mmap loads, CC-policy proof, Optane
performance claim or persistent-format change is implied.

[Verified result summary and evidence](offset-mutator-fastpath-performance-2026-11-12/SUMMARY.md)
contains the full source/configuration bindings, table comparisons, spreads,
profile limitations and retained failed/interrupted attempts.
