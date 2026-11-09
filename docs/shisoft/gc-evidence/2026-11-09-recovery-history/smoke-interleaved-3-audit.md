Audit PASS (V3_ledger_audit): 150 rows; N=16, array slots=128, restarts=2, reuse rounds=2.

| Case / arm | Mark / batch / recovery exits | Cold opens | Primary calls / batches | Metadata bytes | Peak occupied / PGC entries | Reused block keys |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| chain / uninterrupted | 0 / 0 / 0 | 7 | 823 / 12 | 253052 | 10 / 12 | 18 |
| chain / interrupted | 2 / 2 / 1 | 13 | 817 / 12 | 253052 | 10 / 12 | 18 |

| Case / arm | Peak history records / record bytes / payload bytes | Successful open reads / repeated reads / bytes / repeated bytes | Injected failed opens / reads / repeated reads |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 168 / 260788 / 253396 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| chain / interrupted | 351 / 546750 / 531306 | 399 / 359 / 552827 / 515237 | 1 / 0 / 0 |

Exact history category peaks, all recovery counter sums, and sampled graph/root cursor progress are archived in JSON. Each metric peak is independent; category peaks need not occur at the same sample. Repeated reads are calculated within each open and then summed.


Every marking exit has committed batch/sequence growth, increasing committed work, phase Marking and pending work. Committed checkpoints match across cold restarts; all logged value/identity/alias/root checks pass. Four final cold reopens per arm check the exact live set and guest equality.

Primary timing and metadata totals exclude subsequent reuse cycles and the ancillary recovery-cut fixture. Cold-open counts in the table cover the entire arm. Metadata bytes are known successful-call public append payload counters, not occupied bytes; failed-call metadata bytes remain unknown. Occupancy columns are sampled native payload blocks / raw PGC log entries.

chain marking checkpoints: r0: seq=2 (+2 batches), work=8 (+8), pending=3; r1: seq=3 (+1 batches), work=16 (+8), pending=3.
chain failed batch attempts: r0: checkpoint seq=2, work=8 unchanged; raw PGC extent tail=26954->52764, log entries=2->2; r1: checkpoint seq=3, work=16 unchanged; raw PGC extent tail=78574->104384, log entries=3->3.

All failed attempts return the intended FenceData After error, preserve the full selected manifest and application state, and cold-resume that same checkpoint.

Read-only ledger audit: process exit status remains evidenced by successful parent driver completion, not independently observed here.
Oracle success is asserted by executed children; raw object payloads are not stored in JSONL for independent re-execution.
Recovery cut is mapping-I/O error return from open followed by process exit; not a mid-syscall kill.
History partitions describe observed retained records; unreferenced images are not inferred failed attempts. Recovery counters cover actual observed GC reads only, not total application replay. Repeated bytes are arithmetic read-minus-unique accounting, not independent byte replay proof. Historical published dependencies may be absent; selected closure presence is enforced by the producer. Read counts cover current-thread complete raw addressed-record retrieval after physical validation and before envelope CRC; uniqueness uses the full 80-byte reference within each open, without cross-restart deduplication. Manifest steps count successful whole-step returns; certificate groups/frames count committed capture observations and may repeat across passes. No application/worker-thread replay or repeated graph-trace work claim. Per-object cursor details remain unavailable.
Process-cold opens allow a warm OS page cache; occupancy is sampled, not an internal instantaneous peak.
