Audit PASS (V4_ledger_audit): 174 rows; N=128, array slots=8192, restarts=4, reuse rounds=1.

| Case / arm | Mark / batch / phase / recovery exits | Cold opens | Primary calls / batches | Metadata bytes | Peak occupied / PGC entries | Reused block keys |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| chain / uninterrupted | 0 / 0 / 0 / 0 | 6 | 4497 / 68 | 1683734 | 17 / 65 | 11 |
| chain / interrupted | 4 / 4 / 0 / 1 | 16 | 4399 / 68 | 1683734 | 17 / 62 | 24 |
| shared-cycle / uninterrupted | 0 / 0 / 0 / 0 | 6 | 4497 / 68 | 1683734 | 17 / 65 | 11 |
| shared-cycle / interrupted | 4 / 4 / 0 / 1 | 16 | 4399 / 68 | 1683734 | 17 / 62 | 24 |

| Case / arm | Peak history records / record bytes / payload bytes | Successful open reads / repeated reads / bytes / repeated bytes | Injected failed opens / reads / repeated reads |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 1043 / 1678230 / 1632338 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| chain / interrupted | 2168 / 3485942 / 3390550 | 2177 / 2116 / 3449195 / 3398169 | 1 / 0 / 0 |
| shared-cycle / uninterrupted | 1043 / 1678230 / 1632338 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| shared-cycle / interrupted | 2168 / 3485942 / 3390550 | 2177 / 2116 / 3449195 / 3398169 | 1 / 0 / 0 |

| Case / arm | Accepted logical work | Unique / repeated work | Failed-batch accepted / revisited later |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 519 | 519 / 0 | 0 / 0 |
| chain / interrupted | 551 | 519 / 32 | 32 / 32 |
| shared-cycle / uninterrupted | 519 | 519 / 0 | 0 / 0 |
| shared-cycle / interrupted | 551 | 519 / 32 | 32 / 32 |

Trace totals add disjoint terminal child samples only. Unique work unions half-open ordinals by full immutable view across primary processes; discarded overlap counts unique failed-batch ordinals accepted again in later successful drives. These measure accepted logical callbacks, excluding errors, yields and decoder CPU.


| Case / arm | Open native retrieved / unique / repeated entries | Peak directly protected / obsolete protected / unknown / reclaimable record bytes | Peak reclaimable extent bytes |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 1501 / 280 / 1221 | 59302 / 0 / 1697252 / 0 | 0 |
| chain / interrupted | 22295 / 2870 / 19425 | 59302 / 0 / 3552940 / 0 | 0 |
| shared-cycle / uninterrupted | 1501 / 280 / 1221 | 59302 / 0 / 1697252 / 0 | 0 |
| shared-cycle / interrupted | 22295 / 2870 / 19425 | 59302 / 0 / 3552940 / 0 | 0 |

Native entry counts cover labeled retrieval sources in explicit observation contexts; uniqueness is within each open, then summed. Failed-open counters remain separate in JSON. Protection peaks are independent sample maxima over active/sealed payload extents; reason totals overlap. Current means resident winner. Conservative dependency/control/recovery/reader coverage keeps protection exact=false.


| Case / arm | Primary retirement event visits | Unique proven-obsolete record bytes | Unique actual retired extent bytes / extents |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 197 | 14952 | 9961472 / 19 |
| chain / interrupted | 197 | 14952 | 9961472 / 19 |
| shared-cycle / uninterrupted | 197 | 14952 | 9961472 / 19 |
| shared-cycle / interrupted | 197 | 14952 | 9961472 / 19 |
chain / interrupted: latest marking cut reached 92.49% of 519 observed unique logical work units in one immutable view.
shared-cycle / interrupted: latest marking cut reached 92.49% of 519 observed unique logical work units in one immutable view.

Operational retirement events cover terminal drive scopes only. Predicate probes may repeat and do not partition storage. Only decision=retired counts actual retired extents; intermediate backend_retired and backend_error_uncertain do not. Physical identity includes incarnation and generation. Primary and all-cycle extracts are separate in JSON.


Exact history category peaks, all recovery counter sums, and sampled graph/root cursor progress are archived in JSON. Each metric peak is independent; category peaks need not occur at the same sample. Repeated reads are calculated within each open and then summed.


Every configured marking exit has committed batch/sequence growth, committed work growth meeting MIN_WORK_PER_EXIT, phase Marking and pending work; RESTARTS=0 has no marking cuts. Committed checkpoints match across cold restarts; all logged value/identity/alias/root checks pass. Four final cold reopens per arm check the exact live set and guest equality.

Primary timing and metadata totals exclude subsequent reuse cycles and the ancillary recovery-cut fixture. Cold-open counts in the table cover the entire arm. Metadata bytes are known successful-call public append payload counters, not occupied bytes; failed-call metadata bytes remain unknown. Occupancy columns are sampled native payload blocks / raw PGC log entries.

chain marking checkpoints: r0: seq=16 (+16 batches), work=120 (+120), pending=3; r1: seq=31 (+15 batches), work=240 (+120), pending=3; r2: seq=46 (+15 batches), work=360 (+120), pending=3; r3: seq=61 (+15 batches), work=480 (+120), pending=3.
shared-cycle marking checkpoints: r0: seq=16 (+16 batches), work=120 (+120), pending=3; r1: seq=31 (+15 batches), work=240 (+120), pending=3; r2: seq=46 (+15 batches), work=360 (+120), pending=3; r3: seq=61 (+15 batches), work=480 (+120), pending=3.
chain failed batch attempts: r0: checkpoint seq=16, work=120 unchanged; raw PGC extent tail=413524->439334, log entries=16->16; r1: checkpoint seq=31, work=240 unchanged; raw PGC extent tail=826512->852322, log entries=31->31; r2: checkpoint seq=46, work=360 unchanged; raw PGC extent tail=1239500->1265310, log entries=46->46; r3: checkpoint seq=61, work=480 unchanged; raw PGC extent tail=1652488->1678298, log entries=61->61.
shared-cycle failed batch attempts: r0: checkpoint seq=16, work=120 unchanged; raw PGC extent tail=413524->439334, log entries=16->16; r1: checkpoint seq=31, work=240 unchanged; raw PGC extent tail=826512->852322, log entries=31->31; r2: checkpoint seq=46, work=360 unchanged; raw PGC extent tail=1239500->1265310, log entries=46->46; r3: checkpoint seq=61, work=480 unchanged; raw PGC extent tail=1652488->1678298, log entries=61->61.

All failed attempts return the intended FenceData After error, preserve the full selected manifest and application state, and cold-resume that same checkpoint.

Read-only ledger audit: process exit status remains evidenced by successful parent driver completion, not independently observed here.
Oracle success is asserted by executed children; raw object payloads are not stored in JSONL for independent re-execution.
Recovery cut is mapping-I/O error return from open followed by process exit; not a mid-syscall kill.
History partitions describe observed retained records; unreferenced images alone do not establish failed attempts or reclaimability. GC record uniqueness uses full references within each open. Native entry visits are observed recovery operations, not distinct application transactions or total replay CPU. Primary trace unions use full immutable view identity across disjoint terminal child scopes; repeated work counts accepted logical ordinals only. Callback errors, yielding callbacks and partial decoder CPU are excluded. Failed-batch overlaps identify accepted work revisited after an unchanged selected checkpoint, not native CPU or wasted bytes. Physical and history peaks remain sample maxima.
Process-cold opens allow a warm OS page cache; occupancy is sampled, not an internal instantaneous peak.
