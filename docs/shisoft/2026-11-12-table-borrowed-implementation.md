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

## How table lookup is amortized

A field projection first checks transaction-staged and transaction-local values.
For a persistent object, `read_table_object_request` then tries a small cache
owned by `TransactionState`. A warm hit returns before the ordinary resident-table
refresh and visible-version selection. The table continues to resolve objects
on misses; the selected body is reused between misses.

The cache has **eight entries**, keyed by ObjectId, transaction, snapshot and
workspace revision. Each entry holds either an existing decoded MVCC payload
through an Arc, or an authenticated pinned mapping of a current committed record.
The actual User permit stays live for the execution segment. Field index is not
part of the key: projections of several fields of one object reuse the same body.

| Access | Work performed |
| --- | --- |
| First eligible projection / cache miss | Refresh and resolve the resident slot, validate existing permission/visibility, select the body, retain protection and cache the selection. |
| Matching projection before invalidation | Search the eight-entry cache, check current context/permission/admission, and project directly from the selected body. |
| Eviction, invalidation or ineligible path | Select again or use the canonical reader, preserving its checks and errors. |

A warm hit still performs a bounded linear cache search and live checks. It avoids
repeating the main object-table resolution/refresh, MVCC selection and cold
mapping acquisition where required. Exclusive `Mutex::get_mut` access avoids locking the cache
mutex on that path. An MVCC historical hit borrows its existing payload without
cloning its Arc for each field; a current mapped hit still decodes the requested
serialized value. Single-version table reads retain their witness checks before
and after decoding. These details describe the table reader; the newer offset
post-only protocol does not change it.

For `n` eligible projections of one object in the same valid segment, with no
eviction, the approximate average is:

```text
(first-read cost + (n - 1) * warm-hit cost) / n
```

Thus eight such projections pay one cold selection and seven cache hits. This is
amortization of the selection/protection cost; the full per-read cost does not
fall to zero. The count restarts whenever the cached selection is invalidated.

Polls, host transitions, suspension, trap/unwind, workspace changes and transaction
completion discard selections. Insertion beyond eight entries replaces entries
in a ring. Full-payload requests, unsupported mapping pins and other ineligible
cases keep the canonical path. In single-version mode, failed authority-witness
capture or validation clears the cache and backs off for that transaction;
ordinary cache clears do not reset this backoff, while a new transaction does.
Consequently reuse depends on locality and execution boundaries, rather than
lasting for an entire transaction unconditionally. Safety polls bound execution
work between handoffs, not a guaranteed wall-clock interval or fixed hit count.

This also explains the comparison with offsets: repeated field accesses do not
pay a main table lookup every time. Both readers reuse a selected body, and the
remaining comparison includes cold reacquisition and representation costs.
Table MVCC can project an already-decoded RAM payload; offsets decode physical
record bytes. The benchmark's checked loops include polls and reacquisition,
and have not isolated the time attributable to each mechanism.

Source: [priority and dispatch](../../crates/wasmtime/src/runtime/transaction/state.rs),
[cache, cold selection and boundaries](../../crates/wasmtime/src/runtime/transaction/state/table_mutator.rs),
[current mapped projection](../../crates/wasmtime/src/runtime/transaction/object_heap/table_borrowed.rs).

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
- Fence newly compiled table transaction artifacts with serialization tag 10 in the first iteration (tag 11 below),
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

## Second iteration: retain gains, back off repeated recertification

The first campaign exposed a real single-version mixed-loop regression; it is
retained rather than replaced by a successful headline. Before the mitigation,
Astra checked a second finite [model gate](2026-11-13-table-borrowed-backoff-model.md):
31 expected outcomes (seven exhaustive safe checks, ten negative controls and
fourteen reachability witnesses), committed at `46e033f113`.
Together the two gates contain **104 expected outcomes: 25 safe, 45 negative,
and 34 reachability**. These are component checks, not a full-runtime proof.

Implementation `7d49e789a34ba2651419104555022a47894ae12b` adds a private
single-version table eligibility bit owned by each transaction workspace.
After witness capture or any warm/cold stamp check fails, the selected result
is discarded, entries and actual admission are released, and further reads
use the canonical semantic reader. The early eligibility test uses exclusive
State access, before snapshot/authority/cache bookkeeping. Ordinary host,
poll, staged mutation and workspace round trips preserve the bit; a new
transaction resets it. Terminal suppression remains independent. MVCC does
not acquire this field or change its snapshot semantics. Serialization tag 11
fences the changed table artifact contract; no old-format compatibility layer
was added. Offset tag 9 and plain tag 8 are unchanged.

Focused native smokes passed six compiled mutator checks and three workspace
checks, including restoration after failed entry. Astra's static review
confirmed all seven failed-stamp branches discard their candidate and back off.
Fresh validation at the frozen runtime commit passed **10,386 native invocations
across twelve profiles**, with **69 supplemental policy checks**, zero failures
and 98 existing ignored subprocess-entry invocations. The supplemental set
covers all six nondefault single-version policies' authority helper and actual
compiled borrowed read/poll/host/async mechanisms, plus optimistic MVCC borrowed
selection. It is not a full language suite under every policy. The final count
is **10,455 passing invocations**; earlier partial/failed runs are excluded.

All **324/324** matched second-campaign benchmark processes passed their value,
graph, alias, commit, GC and reopening oracles. Current/previous-table warm
scalar paired-median ratios are **0.248–0.272**, or 72.8–75.2% less time;
current/completed-offset ratios are **0.388–0.594**, or 40.6–61.2% less time.
Single-version mixed-alias ratios improve from the first campaign's
1.397–1.489 to **1.152–1.212**, but remain a **15–21% regression**. MVCC mixed
alias ratios are **0.703–0.930**. First-alias single-version ratios are
**1.174–1.477**. Update totals are **0.987–1.024** against the previous table.
The scalar optimization does not establish an all-path performance win.

The four control executables are byte-identical between campaigns. All six
second-campaign executables were rebuilt/copied and hashed after the source
freeze; only the owned Cargo compilation cache was reused. The common
compiler/parser/guest/environment identity gates stayed in force. Results are
local file-backed NVMe measurements on a shared host, with one retained-graph
collector and lock-based concurrency policy, not Optane/PMEM or a full
components performance matrix. Batch time includes guest work and polls and
is not raw load latency. See the [final comparison and evidence](table-borrowed-performance-2026-11-12/SUMMARY.md)
and the preserved [first campaign](table-borrowed-stage1-performance-2026-11-12/SUMMARY.md).

Final independent review: Astra verified native/model counts, binary/output hashes,
paired arithmetic and remaining-regression wording, and gave GO for correctness
and the measured tradeoff. It did not identify another justified runtime change.
The [review record](table-borrowed-performance-2026-11-12/REVIEW.md) distinguishes
plausible overhead sources from an actual cost decomposition. All 30 changed
Rust files pass targeted formatting; whole-workspace formatting reports only
five files unchanged from the control. Exact formatting receipts are archived.
