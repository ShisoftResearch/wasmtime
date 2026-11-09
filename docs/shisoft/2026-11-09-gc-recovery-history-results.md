# Recovery workloads and GC history observations

The next planned batch adds broader real-file interruption workloads and exact
PGC metadata/recovery-read observations. All three final matrices complete,
including new transactions after cold recovery during retained-E marking.
Final library suites pass **2,019 default / 2,169 MVCC tests**, with zero failures
and 16/18 ignored tests respectively. Measurement drivers are invoked separately.

This changes test-only observation and fixtures, not the persistent GC protocol,
publication fences, admission/retirement rules, scan recovery or full RAM object
table. The original Wasmtime GC algorithms are unchanged. No new protocol choice
requires a new TLA+ model: the earlier [relocation model](../../tests/transaction_gc_tla/relocation_packing/README.md)
and its frozen qualification remain separate evidence, not new results here.

Implementation commit: `06dca32323` (test-only counters, fixtures and ledger audit).

## Workloads and outcomes

Every matrix runs chain, shared-cycle and reference-array graphs with separate
uninterrupted/interrupted files and an independent value/edge/identity oracle.
The exclusive default and MVCC matrices have 128 graph nodes and an 8,192-slot
array. The interleaved MVCC matrix has 256 nodes and a 16,384-slot array. Each
graph also has its rooted array; the interleaved case retains four new nodes.
Arrays exceed the 64 KiB metadata-page bound; object bodies keep their existing
supported raw-record representation.

Each interrupted case exits after eight committed marking batches and after
eight failed checkpoint attempts. It also runs a separate pending-publication
exit, an injected error inside the next open, and successful recovery. Across
the three matrices this is **72 marking exits, 72 failed-attempt exits, nine
pending-publication exits and nine failed-open recovery exits**. There are
**288 successful cold opens and 72 final cold verification records**. These are
controlled process exits and mapped-file I/O errors, not hardware power cuts
or kills inside a syscall.

During open E marking, the interleaved case performs four committed rewrites and
allocations, each followed by a trapping abort. The first rewrite moves array
slot zero from head to tail; later rounds retain that target and update the
head value and extra-node chain. The interrupted arm performs rounds 2–4 after
fresh-process recovery under the same E epoch. Across three graphs and both
arms, **24 committed transactions and 24 abort attempts** check latest values,
new numeric identities, aliases, roots and abort rollback. The fixture reuses
one lazily created module instance per child Store.

Two later completed cycles and final cold opens verify exact live inventories
and physical block-generation reuse. Every final arm has **zero PGC log entries
and zero validated PGC record bytes**. One empty append extent retains its
28-byte header and native block allocation for later writes. This establishes
eventual history-record reclamation/reuse for these fixtures, not finite space
under endless interruption or filesystem deallocation.

## What the counters mean

The test-only history census parses CRC-validated physical PGC records in owned
active/sealed extents, joins publication metadata, and walks the selected
manifest's transitive metadata dependencies. It includes the PGC mark tree and
RGC6 runtime-context trees, including the optional final descriptor. Shared
physical records count once. Missing selected dependencies are errors; retired
historical dependencies are counted as missing rather than fabricated.

Four disjoint classes partition validated record bytes: selected metadata
closure, other published manifests, other published dependencies, and images
unreferenced by those resident published closures. Unknown residual/padding
bytes stay separate. Record bytes plus extent headers plus residual reconcile
with native PGC data-tail bytes. This is exact accounting of observed records,
not a complete object-body/control/reader protection closure. Unreferenced does
not mean failed, obsolete or reclaimable.

A default-off thread-scoped observer surrounds only `open_transaction_storage`,
including failed opens. It counts successful raw addressed PGC-record retrievals
before CRC decoding, repeated reads, successful manifest-scan steps/work, and
committed certificate-capture observations. Uniqueness uses the complete
80-byte reference within each open. Counts and bytes each partition into unique
plus repeated. The observer finishes before census/oracle reads begin. It
excludes other worker-thread/application replay and repeated graph tracing.
Repeated reads can be validation/selection work, not graph replay or disk reads.
Failed-open samples stay separate; zero does not mean zero native recovery work.

Sample maxima across all observations of each arm, including reuse cycles and
the ancillary recovery fixture: U/I means uninterrupted/interrupted. Separate
column maxima need not occur together. Reads/repeats sum within-open observations
across successful opens of the interrupted arm. U/I maxima include the extra
failed-open recovery fixture in the interrupted arm and cannot be attributed
solely to its eight early marking exits.

| Mode / graph | PGC records MiB U / I | Selected closure KiB I | Unreferenced KiB I | Reads / repeats I |
| --- | ---: | ---: | ---: | ---: |
| Default / exclusive / chain | 1.60 / 3.27 | 28.04 | 223.97 | 2,250 / 2,150 |
| Default / exclusive / shared-cycle | 1.60 / 3.27 | 28.04 | 223.97 | 2,250 / 2,150 |
| Default / exclusive / largearray | 26.81 / 53.68 | 28.04 | 223.97 | 2,250 / 2,150 |
| MVCC / exclusive / chain | 1.60 / 3.27 | 28.04 | 223.97 | 2,250 / 2,150 |
| MVCC / exclusive / shared-cycle | 1.60 / 3.27 | 28.04 | 223.97 | 2,250 / 2,150 |
| MVCC / exclusive / largearray | 26.81 / 53.68 | 28.04 | 223.97 | 2,250 / 2,150 |
| MVCC / interleaved / chain | 3.18 / 6.48 | 28.35 | 223.97 | 4,233 / 4,132 |
| MVCC / interleaved / shared-cycle | 3.18 / 6.48 | 28.35 | 223.97 | 4,233 / 4,132 |
| MVCC / interleaved / largearray | 53.61 / 107.32 | 28.35 | 223.97 | 4,233 / 4,132 |

The [audited ledger](gc-evidence/2026-11-09-recovery-history/runs.json) includes
category counts/payload bytes, native occupancy, graph/cursor progress,
read-byte sums, open durations and generation reuse. Object-level scan cursors,
total native/application replay entries, discarded graph-trace work and exact
obsolete/reclaimable storage bytes remain unmeasured. The scheduled marking
cuts advance by one eight-work batch per restart (through work 64). Large
arrays are fully traversed before completion, but these open-read samples do
not qualify recovery late in a large retained history; that remains a follow-up.

## Observation cost and qualification

The initial large pilot took a full retained-history census after every batch.
That diagnostic cost grows quadratically as immutable history accumulates, so
it was deliberately stopped and retained as NONPASS. Final runs take a census
after the first batch and then every 32 committed batches during ordinary
driving. Every interruption, recovery, churn and completion point still has a
mandatory snapshot. Public call/batch/byte/time totals cover every actual GC
call. Census frequency changes observation only; configured GC slices and
persistence operations are unchanged.

The fixture uses a 256-byte/one-work-unit slice, eight slices per batch and one
slice per call to keep marking incomplete for repeated cuts. This amplifies
metadata history and is not a suggested production setting. Peaks are sampled,
not hard instantaneous bounds. GC/open API timers exclude census/oracle scans
and ledger syncing; open times include the read observer and deduplication
allocations. Whole-driver wall time includes instrumentation and startup.
These are finite debug ext4 trials with potentially warm OS caches, not release
throughput, device traffic, TB-scale or hard latency/RAM/storage qualification.

Seven new tests check shared/transitive closure deduplication, staged
images, malformed checksums/unknown schemas, actual addressed reads, failed
range validation, observer scope/reset and counter overflow. The v3 ledger
auditor verifies framing/tail/read partitions, exact child schedules,
checkpoint identity/progress, latest-value/identity/root oracles, physical
reuse and primary report totals. Its 16 controls use a real complete ledger
and reject deliberate corruption. The current auditor has no v2 reader.

Development evidence retains the early initialization/second-instance fixture
failures, superseded smoke runs and deliberately stopped census pilot. They
are excluded from final qualification. Raw ledgers/logs are compressed;
[indexed hashes](gc-evidence/2026-11-09-recovery-history/index.json), commands,
settings and final compiled-source bindings accompany them. Both final MVCC
matrices and the final MVCC suite use the same recorded test binary; the default
matrix and suite likewise match. Bindings cover Wasmtime lib-test depfile
inputs (428 MVCC / 419 default), not a hermetic rebuild of every workspace
dependency.

Run the archived verifier to check bytes and reproduce all three final audits:

```sh
python3 docs/shisoft/gc-evidence/2026-11-09-recovery-history/verify_evidence.py
```

The [continuous checklist](2026-11-02-persistent-gc-next-phase-plan.md) records this
finite qualification and keeps narrower counter/scale gaps open. Completion
reclaims history and subsequent cycles reuse blocks in these fixtures; this
batch adds no mid-cycle retirement protocol. A future storage decision should
use broader workloads and complete protection/replay measurements. Eliot-facing
design polishing remains deferred.
