# Offset addressing integration status

Follow-up: the optional [moving offset collector](2026-11-10-moving-offset-gc.md)
adds an exclusive compaction phase. The implementation and frozen results below
describe the preceding ABI/nonmoving integration.

As of 2026-11-10, `transaction-address-offset` selects a real native 64-bit
Cranelift transactional reference ABI in Wasmtime. This is an integrated
research implementation, beyond the earlier standalone offset-store prototype.
It is not a fully qualified implementation of every proposal configuration.
Without that feature, the stable-ID/object-table build remains the default.

The [evidence index](component-evidence/2026-11-10-offset-abi/README.md)
records final commands, source hashes, model results, review improvements, and
the historical failure ledger. The local logs below are earlier checkpoints.

## Current implementation and support matrix

| Area | Implemented behavior | Qualification or restriction |
| --- | --- | --- |
| Build selection and reporting | `TransactionBuildComponents::compiled()` reports `TransactionAddressingMode::{ObjectTable, PersistentOffset}`; `validate()` rejects a request inconsistent with the compiled addressing, CC, or visibility choice. Build queries expose the actual selection. | `transaction-address-offset` is an exact compile-time choice, not a runtime switch or silent fallback. Since 2026-11-19 the runtime is generic over an `Addressing` type and the feature only picks `SelectedAddressing`; see section 4.5 of `component-manuals/04-storage-and-addressing.md`. |
| Compiler and target | Native 64-bit Cranelift lowers transactional object references as 64-bit words. Configuration rejects 32-bit hosts/targets, Winch, Pulley before code generation, and incompatible ABI overrides/artifacts. | This does not qualify a second compiler or engine. Ordinary native WasmGC references and exact native extern references retain their existing representation. |
| Direct object reads | Persistent words encode a physical offset and generation. Reads validate the addressed mapped record and its framing, bounds, generation, and integrity under source admission. | The persistent payload lookup uses neither a live scan nor an ObjectTable payload resolver. Null, i31, volatile handles, and extern bridges retain distinct handling. |
| Metadata and identity | ObjectTable metadata still exists for CC/visibility, logical identity, layout/type information, inventory, and recovery coordination. | Direct addressing removes an indirection from payload lookup; it does not remove all object metadata or identity tables. The publication target map is temporary relocation evidence, not a permanent lookup table. |
| Commit publication | Copy-on-write closes and writes the full persistent graph, rewriting incoming edges and durable root words to the new publication targets, then publishes one LP in the combined main log. | Current publication is single-region and sole-Store. Attachment admission is frozen before graph preparation or application RAM writes and held through root application. Full-graph copying is a conservative policy, not a performance result. |
| Wasm and host roots | A separate transaction stack-map section describes explicitly marked I64 roots. The adapter walks actual nested Wasm frames and retains writable spill locations for locals and operands. Composite plans include registered host cells, typed raw-call buffers, physical globals/tables/passive segments, and active/suspended State workspace roots. | Ordinary i64 scalars are excluded. Plans prepare and validate before the LP, apply without fallible root operations afterward, and defer cleanup until roots are installed. Unknown or undisclosed execution/root carriers must reject or defer. |
| Component and continuation inventory | Empty component concurrent state permits ordinary core Stores even when concurrency support is enabled. The query checks actual fibers, tasks, queued work, and futures. Supported continuation frame chains use the native backtrace facilities. | Untraceable component execution and occupied untyped continuation payload buffers defer before publication. Successful continuation fixup/resume is not established by the nested core-Wasm tests. |
| Public raw-slice callbacks | A callback borrowing a public raw slice cannot permit relocation of that allocation during the borrow. Borrow exposure must be disclosed and relocation rejected before the LP. | Safe callbacks use raw buffer tokens across reentry/await; typed result registration remains active through the return hook. Unchecked slice borrows defer relocation. Four focused callback regressions passed and bounded Astra re-review found no remaining concrete alias/lifetime blocker; this is not a universal Rust soundness proof. |
| Native exception and converted-extern carriers | Since 2026-11-20, native exception payloads carry object-table names (transaction ref handles), never offset words: codegen converts at `throw` and at catch, so no heap-root disclosure is needed (M04 4.5; `2026-11-20-offset-exception-payload-disclosure.md`). Converted extern references retained in native aggregate fields likewise require a store-aware lifetime and mutable-carrier disclosure capability. | Unsupported carriers are rejected; their absence from an inventory is not permission to move or reclaim their targets. Store-free aggregate `DirectRef::Extern` field construction is not qualified. This does not reject every exact transactional extern host argument/result. |
| Offset persistent GC | Direct-offset collection is exclusive and **nonmoving**. GCIP1 validates original in-place survivor sources and carries their authority through the selected combined-main-log control seal. | A GCIP1 witness alone does not authorize retirement. Live offsets remain at their original locations; only authorized dead storage can retire. Moving offset GC, byte-equal copies followed by live-source retirement, and offset GC interleaving are not supported. |
| Collector capability validation | `supports_interleaved_marking()` is false in the offset build; checked component configuration rejects interleaved marking early. `TransactionPersistentGcConfig::validate()` also rejects it before scheduling or persistent work. The automatic-GC default follows the selected capability, so offset schedules default to exclusive collection. | Application MVCC does not imply interleaved offset collection. COW/interleaved survivor retention remains unqualified; the supported offset policy is exclusive. |
| Default stable-ID collector | The existing stable-ID moving retained-E collector, its qualified interleaving behavior, and its object-table relocation strategy remain the separate default path. | The offset build does not inherit its moving/interleaving capability. The exact native WasmGC algorithms and existing native stack-map channel are untouched. |
| Storage and logging choices | Native file-backed storage and the runtime's combined publication/GC authority are integrated. The independent Zero/Redo/Undo policy package and its harness provide separate comparison evidence. | Those package modes are not a production-integrated runtime cross-product. A DAX storage path is not hardware power-cut qualification; filesystem/process fault tests do not establish device persistence behavior. |

The implementation boundaries above are represented in
[component reports and capability validation](../../crates/wasmtime/src/runtime/transaction/components.rs),
[compiler configuration](../../crates/wasmtime/src/config.rs),
[transaction frame/composite plans](../../crates/wasmtime/src/runtime/store/transaction_stack_roots.rs),
[host/physical plans](../../crates/wasmtime/src/runtime/store/transaction_host_roots.rs),
and [nonmoving direct GC](../../crates/wasmtime/src/runtime/transaction/direct_gc.rs).

## What has actually been exercised

The native test in
[transaction_offset_refs.rs](../../crates/wasmtime/tests/transaction_offset_refs.rs)
executes a cyclic `tstruct` graph and a transactional reference array with shared
aliases, performs updates, inspects directly addressed file records, and performs
**two cold Engine/Store reopens** with further updates between them. The same
positive path has passed with MVCC. It also keeps a real Wasm local and an
operand alias alive across the file-backed commit: both must change to the newly
published offset while an ordinary i64 containing the old bits remains unchanged.
Fresh Engine instances are still Wasmtime;
they are not a second engine implementation. Cold reopen here does not imply a
cold OS page cache or a hardware power failure.

The compiled safepoint tests run nested core Wasm calls with inlining disabled.
They exercise local and operand roots, changes only above bit 31, an ordinary i64
scalar containing identical bits, and a discarded prepared plan. The LP tests
use production State authority with a recording backend, real registered host
cells/raw buffers, and synthetic spill frames. They show validation before the
LP, no root writes on a rejected receipt, and root application before a deferred
cleanup-retirement fault. They do not independently prove durable disk relocation
or every host alias/lifetime rule.

Final verification is pinned to implementation commit `4ee2441146`. All nine
runs passed with unchanged source inputs; the evidence manifest verifies
those inputs against the commit. Ignored child-entry tests remain ignored.

| Final check | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| default-full-library | 2,073 | 0 | 17 |
| table-mvcc-full-library | 2,213 | 0 | 18 |
| offset-qualified-library | 98 | 0 | 1 |
| offset-mvcc-qualified-library | 103 | 0 | 1 |
| offset-native-file | 2 | 0 | 0 |
| offset-mvcc-native-file | 2 | 0 | 0 |
| environ-native-stack-maps | 3 | 0 | 0 |
| environ-offset-stack-maps | 7 | 0 | 0 |
| cranelift-offset-stack-maps | 3 | 0 | 0 |

The offset library rows are explicit supported subsets, with `call-hook`.
They do not turn the complete offset suite green. Exact filters, commands,
input hashes and archived logs are in the
[evidence index](component-evidence/2026-11-10-offset-abi/README.md).

### Historical offset failure ledger

The first comprehensive offset library run remains **1,860 passed, 281 failed,
18 ignored**, recorded in `/tmp/wasmtime-offset-full-parent.log`. Preserve that
failed result even when a later focused regression passes.

The [complete ledger](component-evidence/2026-11-10-offset-abi/historical/offset-failure-ledger.json)
classifies all 281 failures: 268 policy-specific fixture/backend/admission cases,
12 genuine historical semantic failures, and one unconfirmed environment/timing
case. Classification is triage, not passing qualification or permission to
suppress tests. Focused fixes retain separate source/binary evidence and do not
erase the original run. Full offset fixture migration remains work.

### Review findings and bounded follow-ups

- Astra found deferred MVCC table-growth plans retaining stale physical slots.
  The fix resolves committed destinations before mapping installation; the new
  focused regression passed in
  `/tmp/wasmtime-offset-mvcc-grown-table-parent2.log`.
- The COW/interleaved-retention finding is qualified by restricting offset GC
  to exclusive operation. The retained-cut inventory follow-up passed in
  `/tmp/wasmtime-offset-retained-cut-parent2.log`; it is not qualification for
  offset interleaving.
- Astra requested a negative physical-root recovery check before rebinding.
  The native-file negative test rejects a changed root generation or an address
  naming a different identity before rebinding, with unchanged file bytes.
  The negative and existing cyclic recovery tests both pass. Astra re-reviewed
  all three changes and found no remaining blocker within that scope.
- Host-buffer review found Rust slice aliasing and a pending-result lifetime
  gap. Safe wrappers now retain raw tokens across callbacks/await, unchecked
  slice borrows block root reads and relocation, and result registration spans
  `ReturningFromHost`. Four focused regressions pass; bounded Astra re-review
  found no remaining concrete blocker.
- Native copying GC exposed stale extern snapshots and an undisclosed exact
  transactional-extern table root. Table root disclosure now covers that native
  carrier without changing native collector algorithms. MVCC stores durable
  extern identities and materializes their current owned binding. Copying and
  DRC regressions exercise four global/table readers, same-binding reuse,
  conflicting-binding rejection, history retention and bridge pruning.
  Explicit durable bindings remain rooted until Store drop; unregister is
  backlog. Store-free converted-extern aggregate fields still reject.

## Correspondence to the thesis proposal

The reference proposal is the abstract in `proposal.tex`, the System Design and
Evaluation Methodology in `proposed.tex`, the component interfaces in `arch.tex`,
and the architecture/progress discussion in `progress.tex` under
`/home/shisoft/Dropbox/Research/thesis/proposal/`. Their Wizard-based plan is the
research target; the implementation reported here is the Wasmtime prototype.

| Proposal idea | Current correspondence | Remaining qualification |
| --- | --- | --- |
| Integrated persistent transactional Wasm and persistence by reachability | Native transactional objects, globals, arrays, commit promotion, file recovery, and the cyclic/aliasing Wasm example execute inside Wasmtime. | End-to-end language coverage and unsupported carrier disclosure remain bounded by the support matrix. |
| Configurable addressing and type-safe handles (`arch.tex`, transactional interface) | Stable logical identity is separate from physical address; the compile-selected table and offset ABIs preserve CC/type metadata. | No claim that physical addressing eliminates metadata or that every configuration is interchangeable. |
| Relevant-graph publication followed by one commitment marker (`proposed.tex`) | Full-graph COW publication and rewritten direct edges precede one combined-main-log LP. | Full-graph copying is more conservative than tracing only the relevant changed subgraph; cost and optimization remain to be measured. |
| Persistent GC and configurable collectors | Stable-ID retained-E moving collection and offset-exclusive GCIP1 nonmoving authority provide distinct integrated paths. | This is not completion of the proposed concurrent LXR/Immix performance program or moving/interleaved offset GC. |
| Multiple CC and visibility mechanisms | Runtime modules select CC and single-version/MVCC visibility; native offset/MVCC positive tests have passed. | Focused evidence is not the complete CC × visibility × addressing × logging × storage cross-product. |
| Layered storage and configurable logging | Native storage/publication contracts and independent Zero/Redo/Undo package/harness evidence establish reusable component boundaries. | Independent policy qualification is not integrated production logging composition. |
| Hardware-aware persistence and evaluation | File-backed reopen, fault, and finite-model evidence support correctness investigation; a DAX path exists. | Hardware power-cut/eADR qualification, throughput/latency/memory/recovery/scaling measurements, and workload comparisons remain backlog. |
| Wizard-based implementation and portability | Wasmtime supplies a concrete native engine implementation of most core proposal ideas. | A second engine/Wizard implementation and broader platform qualification remain backlog. |

This is a sufficient prototype of most proposal ideas to support the next
research phase. It is not completion of the dissertation's performance
evaluation, second-engine work, or logging/runtime composition matrix.

## Relationship to earlier component evidence

The [offset-store harness](../../experiments/transaction-components/offset-store/README.md)
and [direct-offset TLA+ sidecar](../../experiments/transaction-components/direct-offsets/README.md)
remain independent finite-model/file-process evidence. Their extent/checkpoint
protocol does not establish this native ABI, its GCIP1 authority, or hardware
crash safety. Conversely, the new native integration must not be described as
only that harness.

The [runtime module report](2026-11-10-wasmtime-component-modules.md),
[indexed policy evidence](../../experiments/transaction-components/policy-store/indexed-evidence/README.md),
and [earlier collector evidence](../../experiments/transaction-components/offset-store/evidence/README.md)
retain their original scope and checkpoints. The
[offset ABI evidence index](component-evidence/2026-11-10-offset-abi/README.md)
consolidates current qualification, historical failures, and review dispositions. No cross-product or review-closure claim should be inferred
from an earlier green component result.
