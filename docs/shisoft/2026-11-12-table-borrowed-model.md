# Borrowed object-table selections: design and model gate

Base: `71e68482eb`, branch `research/table-borrowed-reader-2026-11-12`.
This lane owns only this document and `tests/transaction_gc_tla/table_borrowed_view/`.
No production source changes or benchmark runs were made by this lane.

## Implementation gate

GO for the bounded-segment protocol below. Fresh TLC execution completed **73/73
expected outcomes: 18 exhaustive safe checks, 35 negative controls, and 20
reachability witnesses**. All safe checks finished with zero queued states.
Negative controls and witnesses exited 12 for their exact configured invariant;
parser errors and incomplete runs are not passes.

Receipt: `tests/transaction_gc_tla/table_borrowed_view/evidence/checks.json`.
SHA-256: `c8bffbc2039f6548920d00161828cf9e95c82110dfab922033c19c2b8fae11bd`.
The receipt binds source/config/runner hashes, commands, log hashes, Java version,
and TLC jar hash. `run.log` is the console ledger. Run from the worktree with:

```sh
python3 tests/transaction_gc_tla/table_borrowed_view/check.py
```

Do not overwrite this evidence for later protocol changes; preserve a separate
frozen batch. The inherited Borrowed, Admission, PinnedPayload, and Authority
modules were copied unchanged from the completed offset baseline and executed
again in this subtree. Their 57 cases establish the reused component contracts.
No atomic forwarding-chain models or protocol changes are needed for tables.
The new TableSelection module adds 16 cases. Its safe state counts are:

| Case | Generated | Distinct | Queued |
| --- | ---: | ---: | ---: |
| Single current selection | 242 | 134 | 0 |
| MVCC current fallback | 242 | 134 | 0 |
| MVCC historical owned selection | 242 | 134 | 0 |
| Present history with no visible version | 127 | 68 | 0 |

Nine table controls catch current-for-history, current-for-missing, ignored
workspace/boundary/permission invalidation, unprotected physical reuse,
retargeting a borrowed location after movement, dropping historical ownership,
and granting target permission through projection. Three witnesses reach mapped,
historical, and post-relocation reads. Movement here abstracts directory
replacement while the old allocation stays protected; it does not authorize a
collector to ignore its existing User exclusion.

These are separate finite component models, not a composed proof of the runtime,
all concrete CC policies, Rust/OS memory ordering, durable publication, or GC
liveness. TableSelection abstracts selection as an atomic cold operation and
permission revocation as an observed permission change. Native synchronization
must implement those assumptions. Authority models the split cold validation
and warm pre/post witness protocol. External abort publication must be audited
in the actual policy; the table model is not a proof that local State observes a
remote abort. There is no performance claim at this gate.

## Actual read path and minimal change

`TransactionState::read_object_request` (`state.rs`, baseline line 4873) checks
staged and transaction-local payloads first, refreshes the shared directory,
checks persistence and read permission, obtains the semantic version, validates
reads, and clones a visibility context. `mvcc/domains.rs::read_object_request`
locks domains and selects a `VersionChain<ObjectPayload>` value. A present chain
without a visible value returns missing; only an absent chain calls the current
closure. `ObjectTable::current_read_snapshot` refreshes again before reading the
current heap handle. `ObjectHeap::read` already projects individual fields and
lengths, but `with_record_range` invokes `source.with_mapped_slice` for every
mapped projection.

Amortize those translations and protection over an existing-style bounded Wasm
execution segment. This applies the interval-local translation/protection idea
recorded in the offset design; it adds no table forwarding chain or replacement
GC algorithm. Preserve the project's persistent GC variants and their source
admission/retirement interfaces. No old-format compatibility layer is required.

Use a bounded table cache keyed by object identity plus transaction context,
not an unbounded payload cache. Proposed private interface shapes (names are
illustrative, not production APIs):

```rust
enum ObjectSelection {
    NoChain,
    MissingAtSnapshot,
    Owned(Arc<ObjectPayload>),
}
enum TableSelectedValue {
    HistoricalOwned(Arc<ObjectPayload>),
    MappedCommitted(TableMappedView),
}
// Cold: select under visibility synchronization, acquire ownership/protection,
// authenticate selected facts, then insert after all byte borrows end.
// Warm: borrow selected value + actual segment guard; return owned scalar/length
// or ColdRequired. No mapped reference or pointer escapes the decoder.
```

Change only the object history chain value to `Arc<ObjectPayload>`; leave generic
VersionChain algorithms and other domain payload representations unchanged.
Cold visibility selection clones the selected Arc under the domains lock and
retains the transaction's snapshot registration. Warm projection borrows the
payload without locking domains or cloning/dropping an Arc. Pruning cannot free
an owned payload, but snapshot retention remains required for transaction
semantics and reference-target lifetime.

The three selection outcomes must remain distinct. `MissingAtSnapshot` is an
invisible-object error, never permission to read the current heap. `NoChain`
permits the synchronized current fallback under the existing publication and
snapshot-floor contract. If that current record cannot be certified visible,
committed, immutable and protected, keep cold handling. Do not infer an old
snapshot's visibility merely from a current slot's existence.

Staged and local payloads precede cache use. Workspace revision changes on every
mutation, replacement, take/restore and abort path. Full-payload and unsupported
source requests keep cold handling. Volatile and transaction-local objects keep
their existing CC and tracing behavior.

## Exact mapped certificate

Bind the selected committed heap record's object ID, semantic version,
kind/layout, record and array lengths, exact backing namespace, physical range
and incarnation to runtime identity, transaction, snapshot, workspace revision,
actual User permit allocation and segment nonce. A reusable handle or directory
revision is not a semantic-version or physical-incarnation certificate.

Cold acquisition must prove committed immutable installation and physical
protection before calling `MappedRegionSource::pin_immutable_range`. Check the
returned pin's backing key, source offset and exact length against authenticated
source coordinates. Own the independently stable mapping generation, never the
writer's remappable window. Pin application bytes only, including an immutable
array length when appropriate; do not expose mutable headers/control regions.
Use checked bounds and bytewise decoding, without assuming eight-byte alignment.

The User permit excludes physical retirement/reuse/truncation. Mapping ownership
alone does not. Use fresh open/unpoisoned admission sampling; closure must publish
before canonical recovery/pending/retained mutation. Reopening follows repair and
existing quiescence. A changed table location does not retarget an old view: its
old physical allocation remains protected until the segment ends. Missing or
unsupported pin/protection certification is ColdRequired. Composite mapped
sources currently lack pin support and should remain fallback-only initially;
any later translation override needs exact backing/range tests.

## Lifecycle and CC obligations

Lifecycle lane: generalize execution entry/exit, host transitions, async/fiber
suspension, trap/unwind, transaction changes, workspace changes, and bounded
poll/budget invalidation to table mode. Table polls previously did no work.
Do not retain a User permit across host sleeps. Preserve the current no-new-GC-
service poll contract; dropping a segment is not permission to add collector
service at a no-reference poll. Host-escaping values retain their existing
explicit protection paths, never a cached mapped pointer.

Borrow cache storage exclusively. If temporarily detached to split mutable
borrows, authoritative enabled/suppressed/context counters stay in State.
Restore only on success with unchanged nonzero restore revision and matching
context. Clear-only invalidation must also advance that revision. Panic/error
must discard the detached grant. Counter exhaustion permanently disables reuse.
No mapped decode may reenter resolution, cache mutation, or another mapping read.

Parent authority lane: enable the existing atomic authority mechanism for table
single-version policies with generic naming. Under the same authority lock,
validate the selected semantic version and policy permission and capture that
guard's future even epoch. Never sample an epoch after unlock and associate it
with an older selection. Every authority mutation must invalidate before becoming
observable, including external conflict abort, release, recovery, and terminal
publication. Pending terminal decisions cannot mint a witness. Check the same
nonzero even epoch before and after decoding; mismatch/odd/zero/poison falls back
to full policy validation, and a rejected decode must not be returned. Overflow
is sticky zero. This design applies to all single-version policies only if each
policy's authoritative mutations use that stamped path; native audit is required.
Local/no-shared-authority contexts retain strict fallback.

MVCC can retain its exact fixed-snapshot selection without polling the latest
object-directory version, but must retain acquired read permission, snapshot
registration, and active transaction/thread/publication/terminal-state checks.
`ensure_active` at the inspected baseline checks local/thread/publication and
MVCC terminal state; it is not itself a shared external-abort query. A policy
that permits external abortion needs authoritative liveness validation; do not
silently equate local active state with absence of external abort. This gate
introduces no new abort mirror. Preserve existing policy checks, or separately
model any proposed replacement. Owned payload lifetime is not permission to use
an aborted transaction. Volatile reads under MVCC retain single-version checks.

## Aliases and references

Cache by canonical object identity while retaining all existing raw-reference
classification/bridge validation. Do not turn an arbitrary raw integer into an
object merely because its bits match a cached key. Alias equality does not select
a version or acquire permission. Reference-valued projection returns an owned
ObjectValue/ABI value only after parent decoding and post-CC validation finish.
Then use the existing handle/bridge conversion. A target identity cache may avoid
repeated conversion work only under its authentic binding; it must grant neither
target read permission nor target version selection. Dereferencing a projected
child without an explicit read cast must still fail. Null/i31 paths need no
mapped storage scope. Keep result scratch reuse already supplied by the baseline.

## Integration split and meaningful qualification

- Lorentz: shared bounded lifecycle and actual guard ownership.
- Boyle: object-only Arc history, tri-state cold selection, mapped certificate,
  warm scalar/array projections.
- Parent: State/libcall integration, authority generalization, policy and boundary
  audits. No production protocol changes preceded this model gate in this lane.
- Wegener: matched benchmark wrapper and evidence. This lane owns models/design.

Required native regressions should exercise semantic seams, not mirror structs:

1. Old snapshot after a new commit returns old fields through two aliases;
   present-but-invisible history never reads a newer current body. Prune history
   while a selected Arc remains owned; it stays valid until segment teardown.
2. Staged field/array writes shadow warmed committed views; workspace switching,
   clear-only invalidation, errors and unwind cannot restore detached stale facts.
3. A warmed reader subjected to external abort or a conflicting writer cannot
   return a stale accepted value. Exercise every supported single-version CC
   policy, pending terminal decisions, unrelated epoch activity and exhaustion.
4. Moving/nonmoving GC and reopening preserve graph/aliases. Host sleep and
   suspension release the actual User permit; tight loops reach bounded release.
   Retired backing cannot be reused while a mapped view remains protected.
5. Mapping growth/cache replacement keeps pinned bytes valid. Foreign backing,
   wrong offset/extent, unsupported composite pins, bounds overflow, cross-block
   fields and four-aligned payloads reject or fall back correctly.
6. A projected reference does not grant target permission; explicit cast then
   reads the correct historical target. Cover null/i31 and live bridge aliases.
7. Warm-hit counters show no domains/cache lock, source callback, intermediate
   encoded-slot allocation or per-field Arc clone. Cold misses and fallbacks must
   remain visible, so aggregate timings cannot hide missed optimization coverage.

Run the existing native profile matrix across table/offset, single/MVCC,
moving/nonmoving and available collectors, plus all nondefault CC profiles and
call-hook lifecycle coverage. The reference baseline's complete matrix is
recorded in `2026-11-12-offset-borrowed-implementation.md`; new outcomes belong
in separate evidence directories.

## Matched benchmarking

Use `experiments/transaction-components/offset-chain-comparison/compare.py` and
its native harness/independent `analyze.py` oracle. (The harness was removed
from the tree on 2026-11-24, when it no longer built against the runtime; the
last tree that has it is `0a68873009`.) Its current variants build
baseline-offset from reference and object-table from candidate, so a table study
needs an explicit wrapper/variant mapping: baseline-table at `71e68482eb`,
candidate-table, and borrowed-offset at that same baseline. Build both visibility
modes with identical guest/harness/parser/compiler/sysroot/flags and recorded
source and binary hashes. The existing builder overlays driver files into its
reference tree: use a disposable dedicated reference checkout, never the shared
baseline or dirty main branch. Do not touch the remote Kuhn campaign.

Preserve existing workloads and budgets, cold first use, warmed scalar and mixed
reference/alias loops, root/cast child loops, updates, completed GC, and reopening
oracles. Rotate order in paired repetitions on the same available pinned CPU;
use fresh stores and evidence directories. Report paired medians and dispersion
per visibility/workload, with cold misses separated from warm hits. Compare table
candidate/base as the primary result and offsets as context. Include host-boundary
and multi-reader contention measurements separately if added, rather than
changing the existing warm-loop denominator. Do not call whole-loop timing raw
load latency, or infer PMEM/durability performance from local-NVMe runs.
