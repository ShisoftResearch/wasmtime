# Default large-array projection phase comparison

All three fresh-process cells passed: nine measurement rows, three scenario summaries, semantic/reopen checks and schema-5 ledger validation. Timed runs began only after parent confirmed full MVCC/cycle workloads terminated and TLC was held. Parent was notified immediately after completion so TLC could resume. No source changes or Cargo commands in this execution lane.

Pinned baseline: `70aa05637fcd20f3c019bd5ef41ab0cb4f8993cc126421ce3403577db2561238`. Pinned candidate: `80a9f9600181c0b4eac17fbceaae6781a610d8c0e4853cf2f98f984a2607599e`. Candidate source hashes are preserved in `transaction-gc-combined-final-sources.json`, base 6adba plus tested patches; no claim it was built at execution-time HEAD.

Compiled relevant features match: `std, runtime, cranelift, wat, gc, gc-copying, gc-drc, gc-null, transaction, transaction-cc-lockbased`. Full compiled feature enumeration is null. Settings, guest-check counts, mutation schedules and semantics match: large_array, sizes 32/128/512, factor 16, seed 1, three rounds, 256 log blocks, same GC config. Baseline harness supports six cases, candidate adds cycle_graph; selected large_array behavior/checks match.

| Nodes | Slots | Guest calls (11 passes) | Baseline validation s | Candidate validation s | Validation speedup | Baseline process s | Candidate process s | Candidate process HWM MiB |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 32 | 512 | 11297 | 0.631692 | 0.217664 | 2.90x | 0.779 | 0.364 | 76.01 |
| 128 | 2048 | 45089 | 7.440074 | 0.882872 | 8.43x | 7.827 | 1.269 | 76.23 |
| 512 | 8192 | 180257 | 106.395796 | 3.601620 | 29.54x | 110.500 | 7.697 | 77.71 |

| Nodes transition | Slot growth | Baseline validation growth | Candidate validation growth |
|---|---:|---:|---:|
| 32 -> 128 | 4.00x | 11.78x | 4.06x |
| 128 -> 512 | 4.00x | 14.30x | 4.08x |

Candidate validation cost per successful guest call: 32: 19.27 us, 128: 19.58 us, 512: 19.98 us. Validation timers encompass lookup, guest entry/exit, transactional reads and checks; they do not isolate clone/decode CPU time. The observed validation reduction is consistent with the implemented projection path and focused operation-counter tests.

GC flush stabilization changed too. Measured GC API totals (three rounds) baseline -> candidate: 32: 0.059643 -> 0.059356 s, 128: 0.183787 -> 0.182750 s, 512: 2.739671 -> 2.741663 s. Process/GC differences are descriptive and are not attributed solely to projections. No claim of isolated GC throughput gain.

Actual workload clone/decode counts are **null** for both sides: these harness versions do not emit the counters. GC report copied_bytes describes relocation and is not a payload-clone/decode counter. Separate focused tests instrument actual ObjectPayload/heap clones and full-decode allocations/values/capacities. Their positive controls and mapped-slot assertions establish the tested scalar paths avoid full payload Vec clone/decode: three mapped element reads request 60 bytes plus a four-byte length read; an explicit full read decodes 8192 values into a Vec. These are focused-test facts, not observations of the benchmark workloads. The parent full-default log contains all eight projection tests passing and is preserved separately.

The measurements use /tmp tmpfs. File-backed application request counters and file allocation are separate from physical device bytes. HWM is maximum sampled whole-process cumulative HWM, including setup, all rounds, validation and reopen; it is not a GC component/allocator peak. Device bytes, GC component peak, live/free bytes and missing workload counters remain null. Retirement/control history is unbounded; no storage bound or steady-state extrapolation is claimed.

Phase details, residuals and nested timing exclusions are in `comparison.json` and `phase-comparison.csv`; sum disjoint sibling phases only. Source/provenance, full logs, per-cell argv/env records, frozen validators and binary hashes are retained. Historical baseline artifacts/validator remain unchanged in `/tmp/transaction-gc-schema5-large-array-phase`. This report explicitly compares verified selected workload timing; strict generic harness-hash equivalence is not claimed.
