Audit PASS (V3_ledger_audit): 840 rows; N=256, array slots=16384, restarts=8, reuse rounds=2.

| Case / arm | Mark / batch / recovery exits | Cold opens | Primary calls / batches | Metadata bytes | Peak occupied / PGC entries | Reused block keys |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| chain / uninterrupted | 0 / 0 / 0 | 7 | 7769 / 132 | 3290518 | 20 / 129 | 24 |
| chain / interrupted | 8 / 8 / 1 | 25 | 7599 / 132 | 3290518 | 19 / 106 | 27 |
| shared-cycle / uninterrupted | 0 / 0 / 0 | 7 | 7769 / 132 | 3290518 | 20 / 129 | 24 |
| shared-cycle / interrupted | 8 / 8 / 1 | 25 | 7599 / 132 | 3290518 | 19 / 106 | 27 |
| largearray / uninterrupted | 0 / 0 / 0 | 7 | 30241 / 2180 | 54707606 | 121 / 2177 | 125 |
| largearray / interrupted | 8 / 8 / 1 | 25 | 30071 / 2180 | 54707606 | 120 / 2154 | 130 |

| Case / arm | Peak history records / record bytes / payload bytes | Successful open reads / repeated reads / bytes / repeated bytes | Injected failed opens / reads / repeated reads |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 2067 / 3330070 / 3239122 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| chain / interrupted | 4216 / 6789622 / 6604118 | 4233 / 4132 / 6718451 / 6645433 | 1 / 0 / 0 |
| shared-cycle / uninterrupted | 2067 / 3330070 / 3239122 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| shared-cycle / interrupted | 4216 / 6789622 / 6604118 | 4233 / 4132 / 6718451 / 6645433 | 1 / 0 / 0 |
| largearray / uninterrupted | 34850 / 56214180 / 54680780 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| largearray / interrupted | 69767 / 112532612 / 109462864 | 4233 / 4132 / 6718451 / 6645433 | 1 / 0 / 0 |

Exact history category peaks, all recovery counter sums, and sampled graph/root cursor progress are archived in JSON. Each metric peak is independent; category peaks need not occur at the same sample. Repeated reads are calculated within each open and then summed.


Every marking exit has committed batch/sequence growth, increasing committed work, phase Marking and pending work. Committed checkpoints match across cold restarts; all logged value/identity/alias/root checks pass. Four final cold reopens per arm check the exact live set and guest equality.

Primary timing and metadata totals exclude subsequent reuse cycles and the ancillary recovery-cut fixture. Cold-open counts in the table cover the entire arm. Metadata bytes are known successful-call public append payload counters, not occupied bytes; failed-call metadata bytes remain unknown. Occupancy columns are sampled native payload blocks / raw PGC log entries.

chain marking checkpoints: r0: seq=2 (+2 batches), work=8 (+8), pending=3; r1: seq=3 (+1 batches), work=16 (+8), pending=3; r2: seq=4 (+1 batches), work=24 (+8), pending=3; r3: seq=5 (+1 batches), work=32 (+8), pending=3; r4: seq=6 (+1 batches), work=40 (+8), pending=3; r5: seq=7 (+1 batches), work=48 (+8), pending=3; r6: seq=8 (+1 batches), work=56 (+8), pending=3; r7: seq=9 (+1 batches), work=64 (+8), pending=3.
shared-cycle marking checkpoints: r0: seq=2 (+2 batches), work=8 (+8), pending=3; r1: seq=3 (+1 batches), work=16 (+8), pending=3; r2: seq=4 (+1 batches), work=24 (+8), pending=3; r3: seq=5 (+1 batches), work=32 (+8), pending=3; r4: seq=6 (+1 batches), work=40 (+8), pending=3; r5: seq=7 (+1 batches), work=48 (+8), pending=3; r6: seq=8 (+1 batches), work=56 (+8), pending=3; r7: seq=9 (+1 batches), work=64 (+8), pending=3.
largearray marking checkpoints: r0: seq=2 (+2 batches), work=8 (+8), pending=3; r1: seq=3 (+1 batches), work=16 (+8), pending=3; r2: seq=4 (+1 batches), work=24 (+8), pending=3; r3: seq=5 (+1 batches), work=32 (+8), pending=3; r4: seq=6 (+1 batches), work=40 (+8), pending=3; r5: seq=7 (+1 batches), work=48 (+8), pending=3; r6: seq=8 (+1 batches), work=56 (+8), pending=3; r7: seq=9 (+1 batches), work=64 (+8), pending=3.
chain failed batch attempts: r0: checkpoint seq=2, work=8 unchanged; raw PGC extent tail=52184->77994, log entries=2->2; r1: checkpoint seq=3, work=16 unchanged; raw PGC extent tail=103804->129614, log entries=3->3; r2: checkpoint seq=4, work=24 unchanged; raw PGC extent tail=155424->181234, log entries=4->4; r3: checkpoint seq=5, work=32 unchanged; raw PGC extent tail=207044->232854, log entries=5->5; r4: checkpoint seq=6, work=40 unchanged; raw PGC extent tail=258664->284474, log entries=6->6; r5: checkpoint seq=7, work=48 unchanged; raw PGC extent tail=310284->336094, log entries=7->7; r6: checkpoint seq=8, work=56 unchanged; raw PGC extent tail=361904->387714, log entries=8->8; r7: checkpoint seq=9, work=64 unchanged; raw PGC extent tail=413524->439334, log entries=9->9.
shared-cycle failed batch attempts: r0: checkpoint seq=2, work=8 unchanged; raw PGC extent tail=52184->77994, log entries=2->2; r1: checkpoint seq=3, work=16 unchanged; raw PGC extent tail=103804->129614, log entries=3->3; r2: checkpoint seq=4, work=24 unchanged; raw PGC extent tail=155424->181234, log entries=4->4; r3: checkpoint seq=5, work=32 unchanged; raw PGC extent tail=207044->232854, log entries=5->5; r4: checkpoint seq=6, work=40 unchanged; raw PGC extent tail=258664->284474, log entries=6->6; r5: checkpoint seq=7, work=48 unchanged; raw PGC extent tail=310284->336094, log entries=7->7; r6: checkpoint seq=8, work=56 unchanged; raw PGC extent tail=361904->387714, log entries=8->8; r7: checkpoint seq=9, work=64 unchanged; raw PGC extent tail=413524->439334, log entries=9->9.
largearray failed batch attempts: r0: checkpoint seq=2, work=8 unchanged; raw PGC extent tail=52184->77994, log entries=2->2; r1: checkpoint seq=3, work=16 unchanged; raw PGC extent tail=103804->129614, log entries=3->3; r2: checkpoint seq=4, work=24 unchanged; raw PGC extent tail=155424->181234, log entries=4->4; r3: checkpoint seq=5, work=32 unchanged; raw PGC extent tail=207044->232854, log entries=5->5; r4: checkpoint seq=6, work=40 unchanged; raw PGC extent tail=258664->284474, log entries=6->6; r5: checkpoint seq=7, work=48 unchanged; raw PGC extent tail=310284->336094, log entries=7->7; r6: checkpoint seq=8, work=56 unchanged; raw PGC extent tail=361904->387714, log entries=8->8; r7: checkpoint seq=9, work=64 unchanged; raw PGC extent tail=413524->439334, log entries=9->9.

All failed attempts return the intended FenceData After error, preserve the full selected manifest and application state, and cold-resume that same checkpoint.

Read-only ledger audit: process exit status remains evidenced by successful parent driver completion, not independently observed here.
Oracle success is asserted by executed children; raw object payloads are not stored in JSONL for independent re-execution.
Recovery cut is mapping-I/O error return from open followed by process exit; not a mid-syscall kill.
History partitions describe observed retained records; unreferenced images are not inferred failed attempts. Recovery counters cover actual observed GC reads only, not total application replay. Repeated bytes are arithmetic read-minus-unique accounting, not independent byte replay proof. Historical published dependencies may be absent; selected closure presence is enforced by the producer. Read counts cover current-thread complete raw addressed-record retrieval after physical validation and before envelope CRC; uniqueness uses the full 80-byte reference within each open, without cross-restart deduplication. Manifest steps count successful whole-step returns; certificate groups/frames count committed capture observations and may repeat across passes. No application/worker-thread replay or repeated graph-trace work claim. Per-object cursor details remain unavailable.
Process-cold opens allow a warm OS page cache; occupancy is sampled, not an internal instantaneous peak.
