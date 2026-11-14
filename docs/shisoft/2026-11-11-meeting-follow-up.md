# November 11 meeting discussion

The meeting asks us to explain and validate the chosen designs and demonstrate useful component alternatives. The main technical topics are persistence failure testing, preserving the GC view, parallel tracing, and direct references across object updates.

Recording: `2026-11-11 15-36-49.mp4`, 1:50:36.

- [Timestamped transcript](<../../reports/meeting-transcripts/2026-11-11 15-36-49.txt>)
- [Subtitles](<../../reports/meeting-transcripts/2026-11-11 15-36-49.srt>), also saved beside the NAS video
- [Focused review of a missed passage](<../../reports/meeting-transcripts/2026-11-11 15-36-49.review.txt>)
- [Metadata](<../../reports/meeting-transcripts/2026-11-11 15-36-49.metadata.json>) and [timestamp validation](../../reports/meeting-transcripts/2026-11-11-validation.json)

The primary transcript is automatic, without speaker diarization or full manual audio verification. A separate no-VAD GPU decode recovers wording around 20:25–20:58 that the primary decoder omitted. Raw primary text and segments remain unchanged. Technical homophones such as “Firebase” and “fthink” are interpreted as file-based storage and `fsync` from context.

## Persistence failure testing

**05:31–10:40:** Memory-mapped file updates and a DRAM working copy with explicit writes are different persistence choices. The aim is to demonstrate useful variation; implementing every possible mechanism is not required.

**10:40–23:58; 1:20:40–1:24:25:** Process exit and reopening do not establish what happens when unsynced file writes or dirty PMem cache lines are lost. The discussion proposes LazyFS, selected restoration of old values to create mixed old/new contents, the older Gem5/AutoClean environment, and possibly a smaller non-timing emulator or shim. QEMU's suitability remains a question in the conversation.

The next design question is the fault model: which writes may survive at each interruption, and which flush/fence or filesystem operations constrain those choices? Existing flush-instruction and process-reopen tests provide evidence with their narrower scope.

## First old versions and GC termination

**42:48–1:02:27:** A proposed map keeps the first superseded version of each object during the cycle. Later updates leave that entry unchanged. Once its contents have been scanned, the object no longer needs an old-version entry for that trace. Objects allocated after the cut are retained; excluding their expanding graph from the tracing obligation helps termination.

Discovery and completed scanning must be distinct states. An object that has only been marked and queued can still need its old outgoing edges.

Our current immutable E inventory and source-retirement protection preserve the old view differently. The proposed sparse map is an alternative to compare for capture cost, barrier cost, retained storage and recovery complexity.

## Parallel work and the publication race

**1:03:54–1:14:39:** Suggestions include batches of work, local queues, sharing excess work, and an atomic first-mark operation that identifies the worker responsible for queuing an object.

The harder race involves committing transactions: a scanner could observe no old-version entry and then read a newly published current version. The proposed in-progress/ready bits are tentative. Their ordering with map insertion, current-version publication and scanning needs precise pseudocode and model checking.

The current parallel tracer uses a shared queue, mutex-protected discovery state and active-worker accounting; publication stays with the Store/coordinator. Batch/local queues are a possible alternative, not a requirement established by the meeting.

## Direct offsets and object version changes

**1:35:59–1:49:44:** An ordinary transaction that creates a new object version can change its address, just as GC relocation can. The key question is how the other references find the appropriate version.

The discussion considers forwarding/version chains, fixing references while copying, copying contents back to a stable head, and a hybrid DRAM working heap with a different persistent representation. Forwarding metadata needs crash-safe publication, and concurrent transactions add further races.

A read-only source check at `19e61eb2c9` explains our existing baseline: direct-offset graph publication closes the publication graph, reserves destinations, re-encodes edges, and installs registered RAM-root fixups under relocation admission. It uses eager rewriting rather than lazy forwarding chains. Relocation currently requires exactly one attached Store. This preserves aliases but can impose substantial copying and serialization work.

The next walkthrough should follow two aliases through an ordinary update, GC relocation and recovery, including an older MVCC reader. Then measure the chosen strategy with the alias/heap-size workloads.

Relevant paths are [publication closure](../../crates/wasmtime/src/runtime/transaction/state/direct_refs.rs), [destination encoding](../../crates/wasmtime/src/runtime/transaction/persist/direct_graph.rs), [root fixups](../../crates/wasmtime/src/runtime/store/transaction_stack_roots.rs), and [moving collection](../../crates/wasmtime/src/runtime/store/transaction_direct_gc.rs).

## Understanding and maintaining the design

**03:05–05:04; 1:15:22–1:35:28:** The researcher needs to understand the important structures, invariants and trade-offs well enough to explain and revise them. The dissertation should explain concepts with useful data-structure diagrams; it need not reproduce a code manual.

For each critical invariant, connect model variables/actions to source functions and publication points, assumptions, native regressions, and changes that require the model to be revisited. Validation scripts and usage instructions belong in the reusable project package.

## Suggested discussion order

1. Define the power-loss fault model and choose small feasibility tests for the file-backed and PMem paths.
2. Walk through current direct-offset publication, then compare forwarding and hybrid alternatives.
3. Explain E/F and compare it with the first-old-version map, including discovery versus scanning and the publication race.
4. Turn those explanations into thesis diagrams and model-to-code walkthroughs.

The frozen component comparison can continue while these ideas are discussed. These notes do not change the GC or storage architecture.
