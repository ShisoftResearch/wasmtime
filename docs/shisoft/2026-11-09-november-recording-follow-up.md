# November recordings: what the project still needs

Reviewed November 9, 2026 against Wasmtime worktree commit `9c772714e3`.
The new relevant meeting is **November 4**. November 2 is a teaching/grading
meeting and adds no transactional-WebAssembly work items.

The main change is priority: a working transactional runtime and GC provide
the experimental foundation. The thesis still needs evidence that its component
interfaces allow useful choices without a large performance penalty, and a
persistence specification that explains more than reopening the same module.
This is additional work beyond the completed October 28 GC checklist.

## Recordings and transcription

| Recording | Duration | Contents | GPU ASR |
| --- | --- | --- | --- |
| [November 2 transcript](<../../reports/meeting-transcripts/2026-11-02 10-06-24.txt>) | 28:01 | Teaching/project grading and meeting administration | 14 segments, 956 words; 4.4 s inference |
| [November 4 transcript](<../../reports/meeting-transcripts/2026-11-04 15-45-01.txt>) | 1:07:28 | Thesis contribution/evaluation, persistent-module universe, GC reference loss | 134 segments, 7,305 words; 20.0 s inference |

Both ran locally on the RTX 5090 using cached large-v3, CUDA FP16, beam 5 and
batch 8. Source hashes/stat information matched before and after transcription.
[Validation](../../reports/meeting-transcripts/2026-11-recordings-validation.json)
records coverage and timestamp checks. No audio was uploaded; source videos
were unchanged. The raw segment/text files remain unedited.

The November 2 decoder joined speech on either side of a long silence in one
segment. Word-level subtitle regrouping separates those gaps. A second,
nonbatched, no-VAD GPU decode of November 4 at **51:30–55:30** recovered wording
omitted around the primary decoder's 52-minute gap; it is preserved separately
in the [review decode](<../../reports/meeting-transcripts/2026-11-04 15-45-01.review.json>).
This remains automatic transcription without diarization or a full manual
audio review. Names and technical homophones can be wrong; “persistent routes”
is interpreted as persistent roots from context.

## New or sharpened work items

| ID | Recording time | Meeting requirement or question | Current state and concrete next deliverable |
| --- | --- | --- | --- |
| N1 | 07:18–09:10; 14:37–18:53 | The contribution combines flexibility with comparable performance. Merely building a system and comparing known CC algorithms is insufficient. | Agree a short research contract: component dimensions, supported alternatives, when each choice is made, scientific claim, comparisons and scope. Two or three dimensions/alternatives are recalled in the meeting; the exact list should be confirmed rather than invented. |
| N2 | 09:39–11:11 | Compare with a system specialized to one choice, and show what compilation removes. | Existing CC/storage benchmarks are useful, but do not establish the cost of flexibility. Design matched flexible-versus-specialized builds with identical policy, semantics, workload, compiler/optimization settings and hardware; inspect relevant IR/native code for calls, dispatch and inlining. Agree a meaningful performance criterion and repeated-run method. |
| N3 | 39:59–43:39; 49:19–49:47 | Write the persistent extension to simple transactions: binary encoding, module fields, and semantics. Think through which module entities **can** be persistent. | `pglobal` already has an experimental encoding and runtime implementation. Produce a module-entity persistence matrix and specification covering supported, rejected and undecided cases for globals, memories, tables, types, functions, imports/exports, instances and initialization/data/element state. Do not mistake one implemented tag for a complete extension. |
| N4 | 43:08–49:47 | Explain types, roots, functions/code and tables when program A+B writes objects and A+C later uses them. | Current checked storage binds exact Wasm bytes and one module instance. Design a shared-module identity/type/root/import contract and a minimal sequential A+B → A+C example. Decide which code/metadata must remain stored or be supplied by the loader. This is separate from running concurrent processes or multi-Store GC. |
| N5 | 20:34–26:39; 38:55–39:24 | The researcher must explain and defend the implementation and its interfaces; agents can help with coding details. Prefer coherent interfaces and modest generalizations over duplicated side systems. | Use the existing GC document as a starting point, then prepare a short interface walkthrough of the CC, persistence/publication/recovery and GC boundaries. Review the critical production paths and actual dispatch choices. Tie cleanup to concrete duplication or a failed interface/evaluation requirement. |

These are design, evaluation and understanding tasks. This review does not
implement new runtime features or declare a new thesis scope approved.
Cross-program sharing does not require old-format readers or schema migration.
Start with identical shared-module A bytes and a specified compatible ABI, and
reject mismatches under the existing no-backward-compatibility constraint.

## Existing implementation: what should be reused

The following findings are source inspection, not new runtime test results.
The earlier [completion report](2026-11-09-gc-autopilot-completion-results.md)
continues to describe the completed GC qualification.

| Area | Existing support | Remaining boundary |
| --- | --- | --- |
| Persistent globals | [`transactional-globals.md`](transactional-globals.md) defines `tglobal` flags `0x40/0x41`, `pglobal` flags `0x50/0x51`, and import/export kinds `0x43/0x53`. Both use transactional get/set operators. Ordinary transactional object types are reused; root reachability selects persistence. | Checked durable roots are limited to supported any-hierarchy object references; a scalar `pglobal` being transactional does not establish scalar durability. Imported transactional globals are rejected by checked storage. See [validation](../../crates/wasmtime/src/runtime/transaction/reopen.rs#L42). |
| Type/layout recovery | Object headers/layout IDs, a durable layout registry and runtime type rebinding already exist; the [Eliot document](persistent-gc-design-for-eliot.md#implementation-encodings-and-type-binding) explains them. | Same-module recovery is different from interoperable types across independently composed programs/modules. No second type system is justified merely because the meeting asks how binding works. |
| Module identity and code | The [manifest](../../crates/wasmtime/src/runtime/transaction/reopen.rs#L140) stores complete Wasm bytes and compares them exactly on reopen. Existing function identities use a module fingerprint, function index and layout; external identities use a namespace, handle and layout. | [Checked binding](../../crates/wasmtime/src/runtime/transaction/reopen.rs#L169) allows one module instance. Storing code bytes is not a multi-module loader, dependency-lifetime policy or A+B/A+C compatibility contract. Recovered function/external leaves still need appropriate registration. |
| Tables and callable references | Lower-level table root/publication and durable-reference machinery exist. See [table publication](../../crates/wasmtime/src/runtime/transaction/state.rs#L4765) and [durable identities](../../crates/wasmtime/src/runtime/transaction/durable_ref.rs#L5). | Checked storage rejects transactional tables, and there is no complete persistent-table declaration/reopen contract. A scalar integer used as a function-table index does not itself name its table/module. Higher-language object/method associations need an explicit compiler/loader contract. |
| CC flexibility | [`SelectedConcurrencyControl`](../../crates/wasmtime/src/runtime/transaction/concurrency/mod.rs#L79) selects a concrete implementation at build time. The [existing benchmark](2026-07-31-transaction-cc-benchmark.md) exercises CC/MVCC configurations. | This is not evidence of changing arbitrary CC policies per transaction at runtime, nor a paired specialized/flexible cost comparison. The occasional pessimistic-read retry discussed at 15:46 is a runtime-flexibility example, not an instruction to mix incompatible CC implementations. |
| Storage flexibility | The backend is selected during construction. Actual [transactional memory](../../crates/wasmtime/src/runtime/vm/memory/tmemory.rs#L86) and [durable-log](../../crates/wasmtime/src/runtime/transaction/persist.rs#L718) fields retain boxed trait objects. | A Rust trait or Cargo feature does not prove devirtualization on every hot path. Inspect generated code and measure the relevant paths before promising negligible abstraction cost. No live backend switching is established. |

The sibling simple-transactions proposal at
`/home/shisoft/Dropbox/Code/Research/wasm-persistence/proposals/simple-transactions/MVP.md`
(inspected at `9a1151b4`) explicitly treats persistence as a further extension;
its opcode section is a foundation, not a complete persistent specification.
The local parser fork inspected at `wasm-tools-transaction@048b5f89` implements
the global persistence bits. Those are separate repositories, not files pinned
by this Wasmtime commit. No official WebAssembly standardization claim follows.

## The GC discussion largely confirms the work already completed

At **50:19–51:44**, the conversation treats new objects and newly published
versions as live for the cycle. At **51:45–55:42**, it considers tracing the
latest committed contents and asks for a counterexample. At **55:42–58:55**,
the example becomes two transactions: obtain X from A, clear A's edge, retain
X temporarily, and later put X into B while GC runs between them.

At **58:55–1:04:29**, retaining old versions or recording deleted references
are discussed as ways to preserve the missing edge. A write barrier could log
old pointer values at commit or field update; a different entry type could use
the same main log. The discussion does **not** establish that both full version
retention and an additional deletion log are mandatory.

Our chosen fixed-E implementation already uses the retained-version alternative:

1. If E precedes removal of `A → X`, the E reader still traverses that edge.
   Later current A/B values do not replace the selected E record.
2. New or changed committed identities enter PostE; F keeps their latest values.
   Publishing X into B therefore does not restore stale application contents.
3. If E starts after A was cleared, a surviving usable reference must be in the
   supported root/reference contract. Registered host roots and volatile bridges
   are captured; an arbitrary unregistered ObjectId cannot be resurrected.
4. GC calls run at quiescent host boundaries. It does not inspect or rewrite a
   live guest stack between nested transactions. A rooted host handoff across
   guest calls is supported; fully parallel collection inside active frames is
   outside the existing scope.

Relevant existing coverage includes the
[reference-origin model](../../tests/transaction_gc_tla/retained_cut/README.md#reference-origin-component),
which explores held references, updates and root handoffs; the
[host-handoff/root-removal regression](../../crates/wasmtime/src/runtime/transaction/durable_gc_integration_tests/interleaved.rs#L302);
and [retained-array commit/reopen tests](../../crates/wasmtime/src/runtime/transaction/retained_view/image_tests.rs#L203).
These are existing bounded models and previously qualified tests, not new
executions in this recording review.

The immediate GC task is to connect this new example to that explanation and
coverage, which this review does. Add a literal additional regression only if
the implementation audit exposes an uncovered schedule. There is no evidence
here requiring a collector redesign, a second GC log, stack-frame rewriting,
an object-table cache or mid-cycle history retirement.

## Suggested next order

1. Write and review the one-page research/evaluation contract (N1/N2), including
   which choices are build time, initialization time or genuinely dynamic.
2. Write the persistent-module matrix/specification skeleton (N3). Clearly state
   today's single-module/root/type limitations and the intended extension.
3. Resolve one minimal A+B → A+C sharing example (N4), including tables and
   function/type identities, before choosing encodings or adding runtime code.
4. Turn that agreed contract into the paired benchmark/codegen experiment and
   a code walkthrough (N2/N5). Use the existing correctness and GC evidence as
   its foundation; do not label GC tuning trials as a flexibility-cost proof.

The meeting expresses a preference for reuse in Virgil/Wizard and mentions
transaction-extension work there. It also leaves Rust/Wasmtime open if it can
demonstrate the intended contribution. A wholesale port is not an agreed new
requirement. A substantial thesis-scope change needs committee agreement; that
academic decision remains with the researcher, advisor and committee.
