# GC first-batch results: retained-view design and interruption measurements

Date: 2026-11-04. Branch: `gc/interleaving-2026-11-04`; base: `70142b8eda`.

The first batch of the [next-phase plan](2026-11-02-persistent-gc-next-phase-plan.md) is verified: an [algorithm contract](2026-11-04-gc-interleaving-design.md), bounded model/oracle checks, and an opt-in real-file interruption harness. The production collector remains quiescent. Historical graph reads, transactions between incomplete GC increments, and automatic scheduling are still future work.

## Design decision

Trace one retained committed graph at start cut E. Protect every object with a committed publication after E, including updates and first persistence of older volatile identities. At an exclusive final cut F, preserve the latest application values. Retain and recover the E versions and their commit/layout evidence. Do not remove the admission check until these protections are implemented.

Defer mid-cycle GC-history trimming for now. Both configurations completed the finite interrupted workloads within a 128-block (64 MiB mapped) initial log envelope and subsequently reused physical generations. This supports proceeding to retained-view implementation; it does not establish a space bound for larger heaps or indefinitely repeated crashes.

## Bounded logical checks

All **10/10 TLC outcomes and 10/10 executable graph-oracle outcomes matched**. Safe, fair-progress and logical whole-process recovery configurations passed. Five deliberately unsafe controls produced the expected invariant violations; two negated reachability witnesses produced the expected traces. Parser errors, timeouts and arbitrary failures do not count as successful controls.

The controls expose ragged latest-version reads losing a moved reference, birth-only protection losing a promoted identity, stale E-copy installation overwriting F data, cursor publication without child discovery, and loss of post-E protection on restart. The whole-process check clears volatile roots and abandons the old writer continuation while retaining committed persistent state.

Scope: five identities, three finite application histories and bounded crashes. Retained E storage, registered roots/bridges, closed safe-reference provenance, and atomic durable application/batch selection are assumptions. This is a logical design check, not a runtime refinement or physical crash proof. Fresh above-frontier allocation and new writers after process restart are not represented. See the [model README](../../tests/transaction_gc_tla/interleaved_view/README.md) and [captured report](gc-evidence/2026-11-04-interleaved-view-model.json).

## Real-file runs

Both default and `transaction-mvcc` ran all three cases with 64 live nodes, a 4,096-slot large array, eight committed marking exits, eight failed checkpoint attempts followed by exit, and two subsequent reuse cycles. Each arm used separate fresh files and an independent expected graph. The large array has an encoded record larger than 64 KiB. Budgets deliberately make marking long: one 256-byte/work-unit slice per call and eight slices per batch.

Every interrupted case additionally ran a separate pending-publication fixture with an I/O error during recovery and a later successful recovery. Across both builds: **48 committed-mark exits, 48 failed-attempt exits, six pending-publication exits and six recovery-interruption exits**. Both builds recorded 96 cold opens and 24 final verification records. Final values, IDs, edges, array aliases, root sets and exact live sets passed the harness checks.

The table describes the primary comparison only. U/I means uninterrupted/interrupted. It excludes later reuse cycles and the separate recovery fixture. Occupied payload blocks are sampled; each block is 512 KiB. Successful calls are counted separately from the eight failed calls in each interrupted arm.

| Build / graph | Successful calls U/I | Committed batches U/I | Reported metadata bytes U/I | Peak occupied payload blocks U/I | Max successful API call ms U/I |
| --- | ---: | ---: | ---: | ---: | ---: |
| default / chain | 1646 / 1712 | 34 / 34 | 823486 / 823486 | 9 / 9 | 12.29 / 12.19 |
| default / shared-cycle | 1646 / 1712 | 34 / 34 | 823486 / 823486 | 9 / 9 | 11.79 / 12.52 |
| default / largearray | 7262 / 7328 | 546 / 546 | 13591742 / 13591742 | 32 / 33 | 14.02 / 14.73 |
| mvcc / chain | 1646 / 1712 | 34 / 34 | 823486 / 823486 | 9 / 9 | 12.26 / 12.11 |
| mvcc / shared-cycle | 1646 / 1712 | 34 / 34 | 823486 / 823486 | 9 / 9 | 12.07 / 12.27 |
| mvcc / largearray | 7262 / 7328 | 546 / 546 | 13591742 / 13591742 | 32 / 33 | 19.48 / 14.89 |

The interrupted arm issued 66 additional successful calls and eight failed calls per case. The reported committed batch/metadata totals matched the uninterrupted arm. Failed calls have no metadata-byte report, so these equal totals do not prove equal total writes. Primary cold-open sums ranged from 32.08–72.38 ms uninterrupted and 131.70–305.77 ms interrupted; those arms include three versus 19 opens. They are aggregate open times, not per-open latency. OS page cache may remain warm.

Later cycles observed physical generation advances on 16/17 distinct block keys for chain and shared-cycle uninterrupted/interrupted arms, and 41/42 for largearray. Primary reported control retirement was 4,718,592/5,242,880 bytes for the small graphs and 17,825,792/18,350,080 for largearray. Each failed checkpoint attempt increased the observed raw extent tail by 25,642 bytes while retaining the selected checkpoint. After the subsequent cycles and recovery fixture, all final samples had zero PGC log entries and nine occupied payload blocks. Retirement reports, filesystem allocation, raw PGC occupancy and physical reuse have different meanings and are retained separately in the ledger.

Both existing `durable_gc_public` regression selections passed: **17 passed, zero failed, one ignored** per build. The new ignored interruption driver was exercised separately with its exact test selector; the existing ignored regression remains ignored. This batch did not rerun or relabel the baseline full-library qualification.

## What the interruptions establish

A committed marking exit requires a newer durable checkpoint in Marking with pending work, then exits without Store Drop. A failed-attempt child arms the existing native FenceData/After hook, checks that the full selected checkpoint and application state remain unchanged after the error, and exits without Store Drop. The next cold process must select that same checkpoint. The first matching fence may initialize an extent before dependency flushing; this does not prove that all staged pages were flushed.

The recovery fixture injects a lost acknowledgement for an actual pending-publication fence, then injects a fence error inside `open_transaction_storage` in the next process. The next open completes and verifies the graph. Cleanup internal to the failed open may run. These are controlled process exits and real I/O error returns, not power cuts or kills inside syscalls.

**Unavailable counters:** exact selected-checkpoint dependency bytes, obsolete GC-history bytes, staged/abandoned-page bytes, replayed-record counts and repeated trace work. These remain null. Occupancy, raw validated PGC entries, checkpoint/frontier state, public GC reports and timings are actual observations. No subtraction is used to invent those unavailable quantities, and no hard pause or constant-space guarantee is claimed.

## Reproduction and preserved evidence

The [harness instructions](../../tests/transaction_gc_measurements/interruption.md) describe the exact test, settings, oracles and cut semantics. [runs.json](gc-evidence/2026-11-04-interruption/runs.json) records all four commands, environments, exit codes, log/ledger hashes and binary bindings. It also identifies the saved local dep-info input hashes (398 default / 404 MVCC). These inputs and both binary hashes were rechecked after all runs. They are not a digest of every transitive compiler dependency.

Preserved in [gc-evidence/2026-11-04-interruption/](gc-evidence/2026-11-04-interruption/): compressed complete raw ledgers and logs, per-build source manifests, and V2-only audit summaries. Compression is only archival; each decompressed ledger hash matches the executed run. Original execution directory:

`/home/shisoft/.cache/wasmtime-gc-measurements/interleaving-first-batch-2026-11-04`

Model execution directory:

`/home/shisoft/.cache/wasmtime-gc-tlc/interleaving-first-batch-2026-11-04`

For an independent ledger audit, decompress the archived ledger to a fresh file and run:

```sh
gzip -dc docs/shisoft/gc-evidence/2026-11-04-interruption/default-v2.jsonl.gz > /tmp/gc-default-v2.jsonl
python3 tests/transaction_gc_measurements/audit_interruption.py /tmp/gc-default-v2.jsonl --require-cuts
```

The audit validates ledger ordering, checkpoint continuity, cut counts, oracle result records, summary arithmetic and observed reuse. Child execution and exit codes are established by the successful driver; the ledger does not contain every raw object field for independent re-execution of its graph oracle.

## Next implementation step

Implement stage 3: make graph reads honor E, retain its logical versions and physical commit/layout evidence, and reconstruct that state during storage scanning. Keep admission exclusive while validating later commits/aborts/restart against the same view. Then enable the explicitly selected one-Store MVCC interleaving mode and measure its final exclusive interval. Existing native Wasmtime/WasmGC algorithms are unchanged.
