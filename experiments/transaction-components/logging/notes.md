# Logging/persistence exploration: bounded thesis experiment

Current module layout and commands are in the [feature guide](../../../docs/shisoft/2026-11-10-component-policy-feature-modules.md).
The qualification below records the earlier pre-feature probe; raw rustc commands
now need explicit policy cfg flags, supplied by the frozen verification runner.

Recommendation: retain the production algorithm. The cheapest viable **second
publication/log encoding under the same commit protocol** is immutable field-delta
redo, alongside whole-object redo. This is an experimental encoding dimension,
not evidence of two interchangeable persistence protocols. Publication ordering
and storage primitives are separate dimensions. No runtime selector is supplied.
No addressing experiment or parent TLA implementation is duplicated here.

Worktree: `.worktrees/logging-addressing`; branch:
`explore/logging-addressing-2026-11-09`; source HEAD examined:
`7e2af92ac655e72d34adedd131c4252bd7a1d5d5`.
Only this `logging/` directory is this worker's write scope. No commits, pushes,
PRs, or upstream comments. Root AGENTS.md and nested-instruction discovery were
read; no nested AGENTS.md existed under the relevant crates or new directory.
The [Bytecode Alliance policy](https://github.com/bytecodealliance/governance/blob/main/AI_TOOL_POLICY.md)
was read. Human review remains necessary before any contribution.

## Existing implementation, with exact source references

All paths below are relative to repository root, at the HEAD above. “object_log”
is used as a conceptual name: there is no `object_log.rs` module at this revision;
the following are the actual record construction, encoding, and replay sites.

| Source reference | Observed behavior |
|---|---|
| `crates/wasmtime/src/runtime/transaction/object_table.rs:2248` | Builds publication from the complete payload, validates persistent refs, serializes a whole object and wraps it as PendingPublication. |
| `crates/wasmtime/src/runtime/transaction/object_heap.rs:1280` and `:1692` | TxObjectHeader, optional array length, then all fields/elements; `append_payload_bytes` at `:1720` iterates every value. Not field-delta encoding. |
| `crates/wasmtime/src/runtime/transaction/persist.rs:64`, `:76`, `:590` | Publication carries logical identity/version/kind/layout/payload; object granule version-bump metadata is volatile, excluded from durable encoding. |
| `crates/wasmtime/src/runtime/vm/memory/tmemory.rs:223` | Outer publication data header followed by payload. |
| `crates/wasmtime/src/runtime/vm/memory/tmemory/durable_log.rs:380`, `:661` | 32-byte TxLogEntry fields include CRC, role/generation, tx_meta and data coordinates; outer TxDataRecordHeader is 24 bytes. Inner object framing is additional. |
| `crates/wasmtime/src/runtime/transaction/state.rs:2076` | Binds publication route/lease and ensures required type layouts before object publication. |
| `crates/wasmtime/src/runtime/transaction/persist.rs:3284` | Single publication: append data; flush data; fence; append provisional log entry with `txid << 1`; flush log; fence. |
| `crates/wasmtime/src/runtime/transaction/persist.rs:3339` | Batched objects: append all bodies; flush data; fence; append provisional entries; flush log; return markers. **No second fence in this function.** |
| `crates/wasmtime/src/runtime/transaction/persist.rs:3405` | Commit validates receipt/txid; marks final entry committed; flushes its log; fences. Error can mean durable commit: quarantine required. Abort at `:3427` does not erase appended bytes. |
| `crates/wasmtime/src/runtime/transaction/state.rs:2171` | CommitAttempted transitions to RecoveryRequired on publication error; successful LP clears uncommitted stream tracking. |
| `crates/wasmtime/src/runtime/vm/libcalls.rs:1220`, `:1240` | Durable LP publication precedes mapped committed-object installation in this application path. |
| `crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs:3814` | Validates stream tail, position, CRC and receipt preimage; sets low tx_meta bit in final log entry and rewrites encoding. LP is not a new independent runtime record. |
| `crates/wasmtime/src/runtime/transaction/persist.rs:2943` | Backend routes marking/flush/fence under shared storage coordination; flushes pending data chunks and log blocks. |
| `crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs:3870` | Flush unit is whole data chunk / log block, not necessarily record-sized. File-backed mapping flush and sync_data are at `:666`, `:710`; DAX flush/fence at `:2163`, `:2173`. |
| `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/committed_scan.rs:1`, `:98` | Contiguous per-stream transactions; txid change abandons provisional transaction; effects published at Commit only. |
| `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery.rs:580` | Winner reduction validates conflicting duplicate committed object versions. Latest committed images are not a delta materialization chain. |
| `crates/wasmtime/src/runtime/transaction/persist.rs:3239` | Linear-memory undo body and log entry fenced before an in-place write is permitted. This is already a distinct domain-specific policy. |
| `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/undo_recovery.rs:1`, `:32` | Required undo joined with committed floors across streams/regions; missing body is not proof of discharge. |
| `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/retained.rs:1`, `:26`, `:36` | Retained E is a cut relative to C/genesis with exact stream boundaries; keep C authority, publication proofs, layouts and selected bodies. Later commits are allowed, missing proof is not. |
| `crates/wasmtime/src/runtime/transaction/durable_gc.rs:1`, `:27`, `:972` | Fixed retained graph; main-log committed GC payloads, no separate journal. |
| `crates/wasmtime/src/runtime/transaction/durable_gc/paged/README.md:17`, `:77` | Immutable mark/context trees and PGC1 manifest publication after dependencies; error requires reopening committed authority. |
| `crates/wasmtime/src/runtime/transaction/persist/gc_copy/publisher.rs:25` | GC copy certificates commit before resident mapping updates; append errors require replay before retry/retirement. |
| `crates/wasmtime/src/runtime/transaction/persist/gc_retirement.rs:19` | Complete transitive dependency lookup: retained OR unknown must stay; only proven obsolete may be retired. |

Thus current application objects use append-only complete redo images with
transaction LP gating; GC also publishes immutable metadata and replacement
proofs in shared durable infrastructure. Neither the current GC nor shared log
is “log-less.” Root-value publications are themselves transaction records
(`persist.rs:545`); they are not automatically a shadow-paging root switch.

## Alternatives and write accounting

Count logical writes separately from durable bytes, fences, and backend I/O.
Let N be changed objects, S_i full serialized object bytes, L=32 entry bytes,
H=24 outer header bytes, and D_i delta bytes including base identity, field
positions, values and framing. These exclude layout installation, allocation,
chunk headers, alignment, metadata updates, GC work and retries.

| Encoding/protocol | Logical writes and bytes | Failure / retained E implications |
|---|---|---|
| Existing whole-object redo | N bodies + N entries + one final-entry rewrite; approximately sum(H+S_i)+N*L+L bytes issued. | Uncommitted append garbage invisible; committed complete images independent of prior object contents. Keep E's old bodies/proofs independently. |
| Proposed field-delta redo, same LP ordering | N delta bodies + N entries + final-entry rewrite; sum(H+D_i)+N*L+L. Fewer bytes only if D_i<S_i. | Must materialize exact committed base chain, reject absent/wrong/malformed bases. Aborted versions must never become bases. Keep both current chain dependencies and E. |
| Undo + in-place objects | N old-image/old-field undo records and index entries, changed target writes, final decision; at least undo durability before target durability before commit. | Recovery must roll back uncommitted target bytes, including interrupted rollback. In-place overwrite of an E body violates E; preserving another immutable E copy/copy-on-write adds writes and authority. Existing linear undo cannot simply be relabeled object undo. |
| Shadow data + atomic root publication | N new bodies, changed tree/path pages P, root decision (plus any required validation/selection metadata); roughly N+P+1 logical writes in an ideal atomic-root model. | Data/path dependencies must precede selected durable root; old E root and reachable pages remain retained. Atomic root/fallback selection, torn-root handling and multiobject atomicity need a different authority contract; current root log records do not implement it. |

Current batched object preparation has one flush_data call, one fence and one
flush_log call. Commit adds one flush_log_for and one fence: **two fences in the
shown batched path**, not three. N single-object calls instead incur 2N+1 fences
including commit. Actual flush invocation counts depend on distinct pending
chunks/blocks. Fewer record bytes can leave physical chunk/block writeback
unchanged. These formulas are not a bandwidth/latency benchmark.

The probe reports 84 whole-body bytes versus 56 delta-body bytes for two fixed
four-u64 objects with one changed field each: 28 fewer bytes, one third of the
modeled body bytes. Both have two body stores, two entry stores, one LP store,
five cell flush requests and three fences. This tiny format has no runtime
headers/ABI/checksum and is not an estimate of production byte savings. Dense
changes can make deltas larger; new objects and array resize/layout change
should use complete images first. No speedup, throughput or endurance claim.

## Semantic interfaces and GC coupling

The actual small generic `PublicationEncoding` trait in `probe.rs` separates
`encode`, `dependencies` and `materialize`; WholeEncoding and DeltaEncoding are
used by a generic roundtrip. Crash exploration enumerates the same encodings
under one shared ordering algorithm. It is an encoding interface, not a
PersistenceProtocol implementation or a runtime knob. Base lookup in the toy
model is scoped to one object; production dependency identity must also bind
object/domain, committed version, store incarnation and layout, and retain
publication/replacement authority, not merely accept a matching integer.

A future **semantic** PersistenceProtocol boundary, specified here rather than
installed as a placeholder setting, would have these operations/contracts:

- `prepare(transaction, committed_view, mutations) -> Prepared`: validate semantic
  identities/layouts, build encoded bodies, enumerate transitive read/retention
  dependencies, and describe which writes may affect visible durable state.
- `publish(prepared, Storage) -> PublicationOutcome`: protocol owns undo/redo or
  shadow dependency ordering and the durable decision. Result is NotCommitted,
  Committed(receipt), or Unknown(transaction_identity). A storage error is not
  an automatic abortion. Installation and reply delivery are separate actions.
- `recover(Storage, selected_authority) -> RecoveredView`: derive commitment from
  validated durable evidence, ignore provisional redo, or finish required undo;
  refuse missing/corrupt required sources. Reconcile Unknown by transaction
  identity before reopening admission; no blind retry/double application.
- `dependencies(view_or_record) -> validated dependency traversal` and
  `materialize(record, dependency_reader, cursor, budget) -> Done/Yield/Error`:
  enumerate and validate required sources before retirement; support incremental
  graph reads and recovery. Publishing replacement authority precedes dropping
  old dependencies. Do not pretend a successfully decoded body grants authority.

Storage supplies primitive append/read/write, flush(range), fence, validated
coordinates/generations and any explicitly guaranteed atomic-write capability.
Storage does not decide commit, undo discharge, semantic visibility, E liveness,
or whether a replacement certificate permits reclamation. The protocol must
state which primitive guarantees it needs. Whole and Delta currently change
only the record encoding/dependency/materialization part of that boundary.

GC retains immutable E as well as the materialization closure of the current
view. They are different obligations: for delta version 2 based on version 1,
retaining E/version 0 alone does not permit deleting version 1. After a committed
full materialization/replacement, current reads may stop requiring that chain,
but E's own dependency closure must remain until its authority is released.
Unknown dependencies stay retained. Existing copying/certification and source
retirement logic must understand the delta closure and prove replacement
before any runtime selection is viable. No separate GC log, directory/cache,
new RAM cap, compatibility mode or WasmGC change is proposed.

A second coupling is **GcGraph cursor/budget semantics** (`durable_gc.rs:39`).
Reading one edge must not silently replay an unbounded chain or allocate an
unbounded materialized array under one callback. A runtime delta reader needs
resumable chain/patch traversal charged to byte/work budgets, or durable complete
materialization through validated replacement publication before marking. A
periodic full checkpoint alone needs explicit policy/cost accounting and is not
a newly established bound. No such reader, checkpoint policy or bound is proved
here; this is the main integration gate despite the cheap encoding experiment.

## Probe, acknowledgements and limits

Run from repo root:

```sh
experiments/transaction-components/logging/run.sh > experiments/transaction-components/logging/results.txt 2>&1
```

`run.sh` records compiler, formatting check, exact dependency-free `rustc --test`
command, test output and standalone executable output. It removes local binaries.
Nine tests pass; the initial transaction sweep covers 74 crash images across
both encodings, every operation prefix including store/flush/fence/reply, and
all subsets of dirty cells persisting early. A separate aborted-then-committed
history sweep checks two-object atomic visibility, no aborted-base leakage,
chain decoding and byte-preserved encoded E reads. It also checks malformed
base framing/version/field selectors, wrong/missing base version, missing
committed bodies, lost reply after durable LP, and deleting an intermediate
publication while E remains. Whole still decodes; Delta reports missing base.
Generic encoding tests verify distinct wire bytes and explicit dependencies.

Acknowledgement model: NotCommitted is known only before LP attempt; once LP
store is attempted, errors/crashes give Unknown even if no commit survives.
After successful durability and delivered reply, Committed must survive. Crash
after durable LP but before reply is Unknown to the caller and committed on
recovery. An Unknown error may also recover uncommitted. Aborted means no LP
attempt; it is never a synonym for Unknown. Production quarantine is compatible
with this distinction; this is not a claim that runtime exports this exact enum.

This is **model-only**, not runtime or hardware qualification. Runtime record
types are not self-contained, so no imports were copied or dependencies added.
Atomic cells stand for whole validated records; no torn records/cache lines,
CRC collision, concurrent writers, mmap/msync/CLWB behavior, allocator/reuse,
region routing, persistent layout changes or real GC retirement is simulated.
Baseline E records are already durable and kept outside the mutable append
cells; their bytes and decoding are checked, not an actual retained-cut scan.
The model uses an extra fence between provisional entries and LP for a clear
ordering contract, stronger than current batched preparation. Its 74 images do
not establish that current two-fence batching has equivalent hardware behavior.
Fixed two objects/three transactions are a finite probe, not exhaustive runtime
history coverage. Malformed sources are explicit decoder errors; no arbitrary
corruption campaign or authenticity guarantee. No runtime tests or benchmarks
were run, because production behavior was not edited.

## Read-only review of parent LoggingProtocol.tla

Reviewed `experiments/transaction-components/models/LoggingProtocol.tla` only;
no edits or rerun of parent checks. Coordinator reports 12 checks with expected
outcomes; that result is not independently reproduced by this worker.

- `Dependencies(v)` models Whole as `{v}` and Delta as `0..v`. This correctly
  distinguishes self-contained images from a contiguous predecessor chain for
  this two-version model. It is not general patch-DAG/full-checkpoint dependency
  discovery. `Required` unions E `{0}`, capturing the two retention obligations.
- `PersistBody` and `Publish` are distinct atomic durable events. Safe Publish
  requires Body stage; this assumes complete valid durable data before decision.
  It abstracts storage fences, tears, receipts, generations, CRC and multiobject
  entries. It does not independently prove Wasmtime's batching order.
- `Recover` sets RAM to accepted without reading bodies. `AcceptedDecodable`
  separately checks body availability. This is a safety abstraction, not a
  decoder validation/fail-closed implementation. Bodies are just version IDs,
  so malformed bases and graph edges/budgets are absent.
- Abort leaves an orphan body and next Begin reuses `accepted+1`; the set model
  collapses physical retries/payload identity. It cannot establish same-version
  collision/fork handling or that an aborted payload cannot be mistaken for a
  later payload. The Rust probe uses distinct reserved transaction cells and
  tests a skipped aborted version, but also lacks production provenance proofs.
- Only one crash is permitted by `~crashed`; accepted is limited to 2. No fairness
  or eventual completion/reclamation is established. InstallAndAcknowledge is
  one action and there is no caller-ack variable: crash after Publish represents
  the lost-ack window abstractly, not a checked three-outcome response contract.
- `EarlyDecision`, `DropBase` and `OverwriteE` deliberately remove assumptions
  needed for availability/E safety. `Witness` has no action-level special case;
  its role depends on the external checked property/config. In particular
  `NoRestartedPublication` is a reachability control expected to fail when a
  post-recovery commit is reached, not a desired production safety invariant.

Recommendation to coordinator: report two experimental dimensions separately
(encoding/dependency behavior here; broader publication/authority choices in
parent comparison), both unintegrated. Whole/Delta prove a useful encoding
contrast under shared ordering; choosing a genuinely different persistence
protocol requires additional authority, recovery and GC work beyond this probe.
