# GC after the October 28 meeting: findings and next work

Date: 2026-10-28. This is a meeting review and proposed next phase. No runtime
code changed and no new runtime tests were run for this review.

The October 27 quiescent collector remains our working reference. The next
question is how to let application transactions run between collection
increments, with an explicit algorithm and recovery contract. Eliot accepts
an offline, crash-resumable collector as a useful baseline; he asks what operating
goal we want. The preference for an autonomous integrated collector is expressed
by the student. The meeting does not establish a correct online algorithm.

## Recording and evidence

One new recording was found after the previously transcribed October 7, 8 and
14 meetings: `2026-10-28 15-29-24.mp4`, duration 1:25:43. GC discussion starts
around 22:29; the final design discussion continues through 1:25:20.

- [Readable, timestamped transcript](../../reports/meeting-transcripts/2026-10-28%2015-29-24.txt)
- [Subtitles](../../reports/meeting-transcripts/2026-10-28%2015-29-24.srt), also saved beside the NAS video
- [ASR configuration and source hash](../../reports/meeting-transcripts/2026-10-28%2015-29-24.metadata.json)
- [Coverage/timestamp validation](../../reports/meeting-transcripts/2026-10-28-validation.json)

Inference ran locally on the RTX 5090 using cached faster-whisper large-v3,
CUDA FP16, beam 5 and batch 8. It produced 149 segments and 693 subtitle cues
in 121.9 seconds. Segment and word timings were checked, the source remained
unchanged, and the last speech ends nine seconds before the media ends.
These are automatic transcripts without speaker diarization or a full manual
audio review. A second automatic decode clarified the optional mark-location
suggestion around 1:08:34; its later repeated type wording is excluded from our
interpretation. The primary raw transcript is unchanged.

Implementation findings refer to GC worktree commit
`8a7e9d98d9b8d046ddf3a1340e5e997795cb132e`. The
[current runtime description](2026-10-27-scan-gc-runtime.md) and
[completed quiescent-plan evidence](gc-evidence/2026-10-27-gc-completion-runtime.json)
are the implementation baseline. The October 21 design document contains
historical directory/cache proposals that later user decisions removed.

## What was new, clarified, or reaffirmed

| Recording time | Meeting point | How to interpret it |
| --- | --- | --- |
| 23:33–26:21 | Each increment should behave like a maintenance transaction; batching must respect write-ahead ordering. | Tracing progress can be checkpointed after harmless work, but destructive reclamation requires prior durable authorization. This reaffirms the existing ordering requirement. |
| 27:32–33:44 | Object contents, publication log records, the RAM object table and recovery are different things. “That's not a rollback. That's a rebuild.” | Explain our append-new-version/committed-publication design. The conversation does not require a durable object-address directory or old-address undo for every object publication. In-place linear-memory undo remains a separate existing mechanism. |
| 35:35–37:03 | A resident mark structure is reasonable when the object table already fits in RAM; managing only a subset adds complexity. | Reaffirms the full-RAM choice. No new cache, radix address directory or default RAM cap is requested. |
| 38:14–40:29 | Retaining all progress history for a long cycle, including repeated crashes, may consume too much storage. Saved mark state plus a shorter change log could help. | Measure cycle time and retained GC history. Eliot permits trying and measuring the simpler design; he does not demand an immediate new storage architecture. |
| 40:29–43:01 | Discovery both marks an object and makes its outgoing edges pending; scanning removes that pending work. | The worklist is a logical set. It need not be a literal list or require one new log record per object. This was also discussed on October 7. |
| 43:56–49:40 | Explore tracing committed versions, retaining new objects/versions and possibly protecting transaction reads. The view is described as a “ragged snapshot.” | The possible need to mark or log reads is a newly sharpened question. Eliot explicitly says he does not know whether it is necessary. Universal read logging is not an agreed requirement. |
| 49:40–57:58 | Freezing the graph is straightforward, but transactions between increments require an argument against missed references. Separate transactional increments do not create one consistent cycle-wide snapshot. | This is the main online correctness gap. Safety, cycle termination and eventual reclamation are three separate obligations. |
| 58:35–1:03:38 | An offline incremental collector is acceptable for crash resilience; the student prefers a system that runs autonomously without rebooting. | Our API already runs in-process without a reboot. The substantive next distinction is whether application transactions may run while a GC cycle remains pending. Object-ID renumbering is optional offline work, not a requested change. |
| 1:04:07–1:08:46 | Consider byte marks and possibly locating mark information near object-table entries; measure locality versus packing costs. | Optional performance advice. Our paged entries already have byte-sized flags. It does not justify a dense allocation up to the highest historical ObjectId. |
| 1:09:26–1:14:34 | Tracing needs persistent type/layout information, array counts and module-to-store type mapping. | Much of this already exists. Document the actual encoding and binding procedure rather than add a second type system. Suggested type-number widths are not new requirements. |
| 1:15:46–1:24:49 | Write down the abstractions, RAM/on-storage structures, log contents, update rules, rationale and pseudocode. | The clearest immediate deliverable. Passing tests and a pile of implementation details do not replace this design document. |

Resumable increments, mark/worklist checkpoints, retaining new allocations and
block evacuation were already discussed on October 7/14. October 28 sharpens
scope, read protection, progress arguments and the requested design artifact.

## What we have and where the gaps are

| Requirement | Current implementation | Remaining work |
| --- | --- | --- |
| Durable tracing progress | Paged mark state, per-object scan cursors, pending summaries and committed manifests. | Explain the abstract operations and their atomic publication boundary. |
| Write-ahead safety for reclamation | Dependency pages are flushed before manifest publication; replacement/capture authority precedes covered history retirement. | Keep this order in the next protocol. “Batched” must never mean freeing persistent storage before its proof is durable. |
| Persistent mark/work state | Already present as appended pages and a manifest, with unchanged pages shared across checkpoints. | Measure physical history retained during an unfinished cycle. A saved mark representation alone does not prove old storage is being reclaimed during that cycle. |
| Mid-cycle GC-history reclamation | Page reachability checks for retirement require a complete, clean, published mark. The normal control path retires PGC history after final capture. | There is no mid-mark physical consolidation/reclamation path. A long or repeatedly interrupted mark can retain obsolete/abandoned page images. This is a source-code finding, not a new measured exhaustion result. |
| Transactions between increments | `max_slices` yields the GC invocation, while `durable_gc_pending` keeps transaction admission closed for the entire cycle. | A new graph-view, root/version protection and recovery protocol are needed before opening admission. Smaller slices alone do not provide online collection. |
| Historical MVCC tracing | GC takes an exclusive barrier and rebases history. The graph adapter traces refreshed current records and ignores its view argument. | Actual retained-view reads and version lifetime protection are absent. Existing physical source leases do not by themselves provide historical graph versions. |
| Recovery after interleaved application commits | Recovery of unfinished marking requires the captured application frontier to match. | Online recovery needs an explicit durable view/event contract. Simply removing the admission check would violate the present contract. |
| Persistent type information | Object headers carry a 32-bit layout ID; the layout registry describes references/scalars and array elements; reopen rebinds runtime type indices. | Put the layout and module/store binding rules in the design. No new type width is justified by the meeting alone. |
| Automatic maintenance | Durable GC is exposed through `Store::transaction_persistent_gc`. | Choose triggering, scheduling and free-space policy after the operating mode and interleaving protocol are defined. |
| Repeated crash qualification | The existing subprocess test exits after an incomplete GC call, repeats three times on the same store, then finishes and checks values/aliases; both modes passed. Separate fault/image tests cover other boundaries. | Extend a long single-cycle workload to measure retained GC history and recovery work across interruptions. The 556 earlier qualification rounds are not 556 crashes. |

The history concern is different from the rejected persistent ObjectId-to-address
directory. We already have durable GC state. The question is when superseded
physical records can safely be retired while tracing is still unfinished.

Relevant source locations:

- [State and pending-work representation](../../crates/wasmtime/src/runtime/transaction/durable_gc/paged.rs#L104), [child discovery and cursor advancement](../../crates/wasmtime/src/runtime/transaction/durable_gc/paged.rs#L740)
- [Progress publication order](../../crates/wasmtime/src/runtime/transaction/persist/gc_pages.rs#L391)
- [Completed-mark requirement for retirement membership](../../crates/wasmtime/src/runtime/transaction/durable_gc/paged.rs#L933), [post-capture retirement](../../crates/wasmtime/src/runtime/transaction/state.rs#L5930)
- [Current-record graph reads](../../crates/wasmtime/src/runtime/transaction/state.rs#L284), [unfinished recovery frontier check](../../crates/wasmtime/src/runtime/transaction/state.rs#L5148)
- [MVCC rebase](../../crates/wasmtime/src/runtime/transaction/mvcc/gc.rs#L153), [GC invocation barrier](../../crates/wasmtime/src/runtime/transaction/state.rs#L6257)
- [Persistent object header](../../crates/wasmtime/src/runtime/transaction/object_heap.rs#L62), [type/layout registry](../../crates/wasmtime/src/runtime/transaction/type_layout.rs#L20), [reference-slot tracing](../../crates/wasmtime/src/runtime/transaction/object_heap.rs#L1060)
- [Repeated process-exit test](../../crates/wasmtime/src/runtime/transaction/durable_gc_integration_tests.rs#L387)

## The ordinary reference move the next algorithm must handle

Start with two objects reachable from the roots:

```text
A.next = X
B.next = null
```

1. GC scans B and sees no child.
2. One application transaction commits `B.next = X; A.next = null`.
3. GC later scans the latest committed A and sees no child.

X remains reachable through B, but this traversal missed it. Each application
transaction can be perfectly atomic and each GC increment internally consistent;
the whole trace can still be wrong. Keeping old bytes somewhere is insufficient
if the tracer always chooses the newest version. Keeping a new version of B
without examining or otherwise protecting its outgoing reference is also
insufficient.

A retained cycle-wide view would trace A's earlier reference. A different
algorithm could protect the relevant edge through commit/read/root barriers or
rescanning. The meeting leaves that choice and its proof open.

## The design document to write first

Start from the existing collector and state the desired extension explicitly.
Use abstract names rather than begin with Rust structs or storage constants.

| Abstract state | Meaning | Existing realization / design question |
| --- | --- | --- |
| `Roots(E)` | Roots protected by cycle E | Captured roots and bridges today; define new root admission before allowing interleaving. |
| `Marked` | Objects discovered by tracing | Paged `SEEN` state. |
| `Scanned` | Objects whose outgoing references have been fully handled | Paged `DONE` state. |
| `Pending = Marked - Scanned` | Objects that still require scanning | Pending summaries and per-object cursors; no literal queue required. |
| `View(E)` | Which committed contents GC reads | Exclusion provides a fixed graph today; historical reads/pins need a new definition. |
| `Working` / `Committed` | Current changes versus published progress | Dirty pages versus the last committed manifest. |
| `RecoveryAuthority` | Evidence sufficient to reconstruct accepted state after older history is gone | Committed manifests, relocation evidence and complete sealed captures. |
| `ProtectedStorage` | Records/pages still needed by tracing, recovery, readers or an unresolved publication | Preserve the complete dependency closure before retirement. |

The first pseudocode should describe these operations:

```text
discover(id):
    if id is already Marked: return
    add id to Marked
    make id Pending

scan_increment(budget):
    choose Pending work
    read references using the cycle's graph-view contract
    discover each child handled within the budget
    advance that object's scan cursor
    when its references are finished: add it to Scanned
    stage discoveries and cursor/completion changes together
    at a batch boundary or required phase transition: publish_batch()

publish_batch():
    persist all changed pages and required dependencies
    publish and persist the manifest identifying the complete batch

recover():
    select committed authority and validate its dependencies
    restore Marked, Scanned, cursors and the protected graph view
    repeat work after the last committed batch as needed

reclaim(storage):
    require durable liveness/replacement authority and cleared dependencies
    persist retirement before allowing reuse
```

These are logical operations; our binary format publishes pages/manifests rather
than a separate `discover` or `remove-from-worklist` record for every object.
Several tracing slices can share one batch. Returning from a sliced API call
does not imply that every working change has already become durable.
Partial array scans need their cursor too. A parent cannot durably advance past
an edge while omitting the corresponding child's discovery.

The document must also distinguish object contents from commit/publication
records, RAM-table changes from durable state, and recovery reconstruction from
transaction abort/undo. It should state three arguments: no live object is
reclaimed, a cycle finishes, and objects that remain garbage are eventually
reclaimed when maintenance runs and their protections end.

## Recommended next sequence

1. **Write and review the design above.** Make the target application transactions
   between GC increments, initially at existing host boundaries. Keep the
   current quiescent path as the reference behavior. This does not require a
   parallel marker or collection inside a live Wasm frame.
2. **Measure unfinished-cycle history.** Use a long trace, interrupt around
   progress publication, reopen repeatedly, then allow completion. Record live
   checkpoint bytes, retained obsolete/abandoned GC bytes, free space, recovery
   time and final reclamation. Existing restart and steady-state results do not
   answer this particular measurement question.
3. **Choose the graph-view protocol before opening admission.** My recommended
   candidate to evaluate first is a retained MVCC cycle view: define its root
   cut, historical reads, durable version retention, protection for new
   objects/versions and root handoffs, and the final publication cut. Compare it
   with the meeting's latest-committed/ragged proposal. Determine whether read
   protection is needed from that argument rather than automatically logging
   every read. Account for recovery while application commits continue.
4. **Check the small algorithm, then implement one interleaving mode.** Use the
   reference move above, root handoff, allocation with old targets and an
   interrupted progress batch in a small model/test oracle. Start with
   transactions between increments, with exclusive copying/finalization if that
   simplifies the first version. Preserve logical versions when moving records
   and never install an older GC copy over a newer application update.
5. **Use measurements to select later work.** If unfinished history is material,
   add mid-cycle checkpoint retirement while preserving inherited/shared pages,
   context, recovery and unresolved-publication dependencies. Existing main-log
   pages can serve as durable mark state; a second address directory is not
   implied. Byte-mark locality experiments and automatic triggering come after
   the algorithm and its progress policy are clear.

The meeting does not ask us to reinstate object-table caching, radix address
directories, hard RAM limits, ID renumbering, universal read logging or PMOS
trains. Stable identity still avoids relocation-driven stack-frame rewriting.
Allowing GC inside running guest frames would introduce a separate root-finding
problem; that is outside the first proposed interleaving step.
No changes to the original Wasmtime/WasmGC collectors are proposed here.
