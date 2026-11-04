Audit PASS (V2_ledger_audit): 267 rows; N=8, array slots=64, restarts=1, reuse rounds=1.

| Case / arm | Mark / batch / recovery exits | Cold opens | Primary calls / batches | Metadata bytes | Peak occupied / PGC entries | Reused block keys |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| chain / uninterrupted | 0 / 0 / 0 | 6 | 526 / 6 | 126470 | 9 / 6 | 11 |
| chain / interrupted | 1 / 1 / 1 | 10 | 540 / 6 | 126470 | 9 / 6 | 15 |
| shared-cycle / uninterrupted | 0 / 0 / 0 | 6 | 526 / 6 | 126470 | 9 / 6 | 11 |
| shared-cycle / interrupted | 1 / 1 / 1 | 10 | 540 / 6 | 126470 | 9 / 6 | 15 |
| largearray / uninterrupted | 0 / 0 / 0 | 6 | 611 / 14 | 327318 | 9 / 14 | 11 |
| largearray / interrupted | 1 / 1 / 1 | 10 | 625 / 14 | 327318 | 9 / 14 | 15 |

Every marking exit has committed batch/sequence growth, increasing committed work, phase Marking and pending work. Committed checkpoints match across cold restarts; all logged value/identity/alias/root checks pass. Four final cold reopens per arm check the exact live set and guest equality.

Primary timing and metadata totals exclude subsequent reuse cycles and the ancillary recovery-cut fixture. Cold-open counts in the table cover the entire arm. Metadata bytes are known successful-call public append payload counters, not occupied bytes; failed-call metadata bytes remain unknown. Occupancy columns are sampled native payload blocks / raw PGC log entries.

chain marking checkpoints: r0: seq=2 (+2 batches), work=8 (+8), pending=3.
shared-cycle marking checkpoints: r0: seq=2 (+2 batches), work=8 (+8), pending=3.
largearray marking checkpoints: r0: seq=2 (+2 batches), work=8 (+8), pending=3.
chain failed batch attempts: r0: checkpoint seq=2, work=8 unchanged; raw PGC extent tail=26954->52764, log entries=2->2.
shared-cycle failed batch attempts: r0: checkpoint seq=2, work=8 unchanged; raw PGC extent tail=26954->52764, log entries=2->2.
largearray failed batch attempts: r0: checkpoint seq=2, work=8 unchanged; raw PGC extent tail=26954->52764, log entries=2->2.

All failed attempts return the intended FenceData After error, preserve the full selected manifest and application state, and cold-resume that same checkpoint.

Read-only ledger audit: process exit status remains evidenced by successful parent driver completion, not independently observed here.
Oracle success is asserted by executed children; raw object payloads are not stored in JSONL for independent re-execution.
Recovery cut is mapping-I/O error return from open followed by process exit; not a mid-syscall kill.
Exact checkpoint dependency-closure/obsolete/staged bytes and replay-work counters remain unavailable.
Process-cold opens allow a warm OS page cache; occupancy is sampled, not an internal instantaneous peak.
