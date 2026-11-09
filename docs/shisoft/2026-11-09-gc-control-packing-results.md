# Control proof packing and exclusive GC costs

Final control publication now groups complete proofs into main-log records. In
fresh ext4 debug-build trials, the 8,192-object case used **43 control records
instead of 8,199**. Final control publication took **0.994 s instead of 22.566 s**;
total exclusive-after-open GC API time took **45.915 s instead of 69.817 s**.
Implementation commits are `0e0f4a0bff` (measurement) and `af54b6af7a`
(packing, recovery and model checks). All value, alias, inventory and recovery
checks passed. Copy preparation and
mixed-chunk cleaning remain the largest exclusive costs.

## Implementation

`ControlPublicationPlan` concatenates existing self-delimiting `ControlCarrier`
frames into GC record payloads with a 64 KiB grouping target. A frame exceeding
the target remains whole under the existing u32 framing and native checked-space
rules. This target introduces no total working-memory or pause bound.

Individual frames and the canonical envelope digest are unchanged. Envelope
counts still count logical facts; LP transaction IDs count physical groups.
The outer GC sequence identifies the group's first fact ordinal. The planner
validates complete closure, transaction-ID arithmetic and encoding before any
reservation or persistent write.

Recovery authenticates the complete outer GC record, parses every frame, and
checks common batch/scope identity and contiguous ordinals. It checks the outer
sequence, then feeds every frame to the existing accumulator. An invalid later
frame returns no decoded prefix; the scan becomes poisoned. The final envelope
still checks completeness, normalized keys, class counts and digest. A complete
frame boundary alone cannot close an incomplete batch. Singleton payloads use
the same frame loop; no alternate compatibility reader was added.

Each physical group retains the existing order:

1. Write/flush/fence its complete data record.
2. Write/flush/fence its exact LP.
3. Write/flush/fence the count that makes that LP visible.

The final seal still follows all groups. Existing reservation, exact immutable
retry, readback, installation and authority-before-retirement checks are retained.
There is no new authority, persistent directory, cross-cycle object cache or
spill subsystem. The retained E/F algorithm, full RAM object table, scan recovery,
stable object identities and original Wasmtime/WasmGC collector algorithms keep
their existing behavior.

The producer also omits one immediately duplicated linear-capture metadata-stamp
validation: `read_reconciled` already performs the same validation before and
after projection. Both checks remain. Measurements qualify these changes together;
they do not isolate the timing benefit of that omitted scan.

## Design check and runtime verification

The [packing model and assumptions](../../tests/transaction_gc_tla/carrier_packing/README.md)
and [actual TLC results](../../tests/transaction_gc_tla/carrier_packing/RESULTS.md)
record **32 expected outcomes**: nine exhausted safety searches, eight completion
cost witnesses, one recovery witness, and fourteen deliberate unsafe controls.
They cover 4–6 facts, byte-target packing and an oversize singleton, with up to
two crashes. Controls include premature acknowledgement/reclamation, partial
recovery exports and omitted scope/ordinal/closure checks. The checked protocol
keeps all three fence pairs per record. Finite cost witnesses favor packing;
these are component checks, not a Rust refinement, unbounded liveness, or global
cost-optimality proof. Frozen sources, configurations and traces are in the
[compressed model evidence](../../tests/transaction_gc_tla/carrier_packing/evidence/handoff.json).

Final offline library suites:

| Build | Passed | Failed | Ignored opt-in/subprocess entries |
| --- | ---: | ---: | ---: |
| Default | 1,997 | 0 | 16 |
| MVCC | 2,147 | 0 | 18 |

New tests cover grouped LPs recovered out of physical order and after cold reopen;
malformed/truncated later frames with no retained prefix; empty, foreign, gapped,
duplicate and provisional groups; byte-boundary and oversize packing; independent
fact/record counts; and 8,192 encoded facts. The existing **52-case native
write/flush/fence before/after fault matrix** now exercises a multi-frame carrier
LP and its seal, installs the retried authority, releases every original owner
and mapping, and checks both facts after cold reopen. Native persistence code
was not changed.

Full suites retain existing process-exit/recovery, identity, alias, retained-view,
pressure and repeated-cycle coverage. These exits and injected I/O faults do not
simulate device power loss. Two development failures (a missing test import and
an unbootstrapped new fixture) are retained in the ledger and excluded from final
qualification; the corrected fixture preserves all 52 cases.

## Matched finite measurements

The same existing retained-view harness uses an array and nodes, four intervening
commits, 64 slices per manual GC invocation, 64 KiB slice bytes, 1,024 slice work,
and 4,096 metadata work. Every populated head, the tail and aliases are verified.
Each logical inventory follows N → N+1 → N, including the E-only survivor and its
collection in the next cycle. The 8,192-object pair copies 8,193 objects and commits
703 mark batches in both runs.

| Objects | Control records before → after | Final control seconds before → after | Exclusive API seconds before → after | All GC API seconds before → after |
| ---: | ---: | ---: | ---: | ---: |
| 128 | 135 → 2 | 0.442 → 0.075 | 1.251 → 0.863 | 1.683 → 1.292 |
| 1,024 | 1,031 → 7 | 2.894 → 0.184 | 8.677 → 5.835 | 12.396 → 9.443 |
| 8,192 | 8,199 → 43 | 22.566 → 0.994 | 69.817 → 45.915 | 101.681 → 76.315 |

At 8,192 objects, final-control time fell 95.6%, exclusive API time fell 34.2%,
and all GC API time fell 24.9% in these trials. The largest single exclusive API
call still took 3.027 s, compared with 3.228 s before. Exclusive sums cover final
sealing and physical maintenance over multiple calls; they exclude host gaps
and are neither isolated F latency nor one contiguous wall-clock pause.

GC-call-only application I/O counters at 8,192 objects:

| Counter | Before | After |
| --- | ---: | ---: |
| Successful data fences | 76,132 | 51,664 |
| Encoded final-control bytes | 3,016,832 | 2,690,592 |
| Successful requested write bytes | 27,990,250 | 27,011,530 |

Across all three sizes, actual savings exactly match the eliminated physical
control records: three fences, 40 encoded wrapper bytes and 120 requested write
bytes each. Here the latter includes the wrapper, 32-byte LP, 28-byte data-tail
header and 20-byte visible-count header. This relation holds for these actual
extent geometries; allocator/chunk costs can differ on other workloads. These
are primitive request counters, not SSD traffic or write-amplification measures.

All four measurement invocations disable allocation profiling and use fresh
mapped files on ext4. Both 8,192-object trials use identical 49 Hz user CPU
sampling; the smaller trials do not. OS caches may be warm. These are individual
debug-build observations, without a latency distribution, release-build throughput
claim or TB-scale qualification. The earlier allocation-profiled E measurements
remain separate evidence.

## Remaining work and evidence

The new 8,192-object phase observations spend about 20.19 s in survivor preparation,
18.27 s in mixed cleaning, 3.47 s in resident cleanup and 2.07 s in retained closing.
Final control is now about 0.99 s. Timers describe successful internal steps;
they do not establish hard slice/pause bounds or pure phase-owned memory peaks.

Next, split raw-copy finishing, source/readback validation and relocation-certificate
publication costs within the copy paths. Any proposal to group relocation decisions
must first preserve the existing source/destination proofs, uncertain-publication
replay, resident alias refresh and retirement ordering in a model, then pass the
fault/restart tests. Current measurements do not justify adding a transaction-ID
issuer cache: the normal existing lookup reads the current tail.

Broader retained-history/recovery workloads and exact obsolete/staged/replayed-work
counters remain open. The [meeting checklist](2026-11-02-persistent-gc-next-phase-plan.md)
continues to track them; Eliot-facing design polishing remains deferred.

The [runtime evidence ledger](gc-evidence/2026-11-09-exclusive-finalization/runs.json)
contains all 12 runs, including development failures, four complete measurement
invocations and compiled-source bindings. Final MVCC tests and both packed
measurement invocations use the identical binary; all 424 Wasmtime lib-test depfile inputs match
the final source window. Default tests independently bind 415 such inputs.
These bindings cover the library test compilation, not a hermetic rebuild of
every workspace/dependency crate. The
[index](gc-evidence/2026-11-09-exclusive-finalization/index.json), raw compressed
logs/ledgers, phase auditor, counter comparison and negative audit controls permit
checking the reported counts. Raw CPU samples stay in the external cache with
hashes recorded in the ledger; readable diagnostic reports are archived here.

The follow-up [relocation-packing report](2026-11-09-gc-relocation-packing-results.md)
now records that primitive breakdown, the selected batched-publication protocol,
visible-count recovery stabilization and separate matched measurements. The
observations above retain their original instrumentation and source bindings.
