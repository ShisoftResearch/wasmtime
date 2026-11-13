# Borrowed object-table reads: implementation and experiment ledger

Baseline: `71e68482ebf84dc7ee2631ebf7ae90e59a0b024a`, the completed borrowed
direct-offset reader. Worktree: `research/table-borrowed-reader-2026-11-12`.

## Model before implementation

The [model gate](2026-11-12-table-borrowed-model.md) completed 73 expected
outcomes: 18 exhaustive safe explorations, 35 negative controls and 20
reachability witnesses. The model/evidence commit is `8a19021120`.
These finite component checks are not a proof of the complete Rust runtime,
all concurrency policies, physical durability or collector liveness.

The transferred idea from [Alaska, sections 4.1–4.2](https://users.cs.northwestern.edu/~simonec/files/Research/papers/MODERN_AR_2024.pdf)
is to amortize translation and protection within a bounded execution interval.
The existing object table remains the resolver; table references gain no
forwarding chain or persistent-format compatibility layer.

## Integration decisions

- Preserve source priority: transaction-owned staged and local values precede
  any saved persistent selection. Full payloads and unsupported source pins
  retain the existing path.
- Own selected MVCC history payloads through an Arc installed with the version.
  Cold selection may clone the Arc; warm projections borrow the existing value.
  Distinguish no history from history without a visible version. Absent-history
  current selection remains under the domains lock.
- Reuse the existing independent read-only mapping capability for current
  committed records. Its address lifetime is separate from the actual User
  permit and storage-owner authentication required against reuse/reclamation.
  Existing source retirement/quarantine intents prevent collective borrowing.
- Use one shared execution-boundary API dispatching to table or offset readers.
  Table compilation now emits the existing bounded mutator polls. Host calls,
  suspension, trap/unwind, workspace changes and transaction completion discard
  borrowed selections. Polls add no new collector service or GC eligibility.
- Generalize the existing single-version authority epoch to table mode. An
  unchanged atomic witness can avoid repeated authority locking; changed,
  exhausted or poisoned witnesses require the established validation path.
- Preserve existing persistent MVCC permission and fixed-snapshot semantics.
  Persistent MVCC read casts are local read registrations; they are not
  single-version locks. Applying single-version lock validation to them would
  reject valid snapshots, so no such helper was added. This step does not add
  a remote-abort mirror or redesign the existing MVCC policy.
- Fence newly compiled table transaction artifacts with serialization tag 10,
  because old table artifacts lack the newly required bounded polls. Offset
  tag 9 and plain tag 8 retain their meanings.

## Integration findings and repairs

1. Static review identified a cold single-version race: refreshing an old
   table slot before capturing a new authority stamp could label the old body
   with the new stamp. Re-refresh and select within the captured interval,
   and check that same stamp before and after decoding. No authority query is
   performed inside that interval: such a query would invalidate its own stamp.
2. Preserve suppression across host reenable, make revision exhaustion sticky,
   and regrant actual protection at bounded polls. Lazy regrant only at the
   next object read would fail to produce repeated integer-loop handoffs.
3. Recovered current records can use composite mapped sources. Astra approved
   their single-child pin adapter under the existing model contracts. Native
   tests check physical namespace, local offsets, boundary/overflow rejection,
   unsupported-child fallback and independent mapping lifetime after growth.
4. The first compile smoke caught use of a private metadata-clone method in
   the composite test fixture. The fixture now uses the existing public clone;
   it still owns the bytes exclusively. The next historical-reader smoke
   passed both selected cases.
5. The first full table library gates passed 2,498 MVCC and 2,354 single-version
   invocations; five call-hook checks passed too. Wider native testing exposed
   an existing meeting fixture opening live-owned storage through an independent
   execution runtime. Recovery assertions now use independent log copies at
   synchronous quiescent checkpoints. Actual Store close/reopen still uses
   the original storage, and execution-owner exclusion remains intact.
   The focused meeting/reference/reopen repair passed 21 tests.
6. The fresh table gate at `b6f3121437` passed 4,919 invocations across five
   profiles, with zero failures. This includes actual recovered-current warm
   hits, repeated bounded integer-loop handoffs, host sleep/reentry/error,
   trap/abort cleanup and cancelled asynchronous host calls. Earlier partial
   and failed runs are preserved separately and excluded from final totals.
7. The completed first iteration passed **10,382 invocations across twelve
   table/offset profiles**, plus **63 supplemental checks** (authority and real
   compiled read/poll/host/async mechanisms for six nondefault single-version
   policies, and borrowed reads under optimistic MVCC). All 324 matched native
   benchmark processes passed. Warm scalar ratios were 0.247–0.278 against the
   previous table reader and 0.396–0.598 against the completed offset reader.
   Single-version alias loops regressed by 40–49%: repeated permission casts
   invalidate the conservative authority stamp, causing cold-cache work.
   Preserve this result in the [first-iteration report](table-borrowed-stage1-performance-2026-11-12/SUMMARY.md).
   The next iteration checks a cache-eligibility backoff before changing code;
   it does not weaken read validation or elide permission acquisition.

Implementation commit: `328cf0d95c`. Fixture correction: `0071108e7b`.
Qualification/benchmark source: `b6f3121437`. Astra gave static-review GO;
native and measurement receipts remain the empirical gate.

## Validation and performance

Native validation and matched measurements are recorded below after the source
is frozen. Baseline table, optimized table and the completed direct-offset
reader use the same existing guest/driver, both visibility modes and separate
fresh stores. Local file-backed measurements cannot establish Optane/PMEM
performance or raw CPU load latency.
