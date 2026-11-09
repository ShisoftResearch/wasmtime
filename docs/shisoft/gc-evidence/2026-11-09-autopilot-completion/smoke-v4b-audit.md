Audit PASS (V4_ledger_audit): 65 rows; N=16, array slots=128, restarts=2, reuse rounds=1.

| Case / arm | Mark / batch / phase / recovery exits | Cold opens | Primary calls / batches | Metadata bytes | Peak occupied / PGC entries | Reused block keys |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| chain / uninterrupted | 0 / 0 / 0 / 0 | 6 | 823 / 12 | 253052 | 10 / 3 | 11 |
| chain / interrupted | 2 / 2 / 0 / 1 | 12 | 817 / 12 | 253052 | 10 / 6 | 19 |

| Case / arm | Peak history records / record bytes / payload bytes | Successful open reads / repeated reads / bytes / repeated bytes | Injected failed opens / reads / repeated reads |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 36 / 52736 / 51152 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| chain / interrupted | 187 / 287098 / 278870 | 399 / 359 / 552827 / 515237 | 1 / 0 / 0 |

| Case / arm | Accepted logical work | Unique / repeated work | Failed-batch accepted / revisited later |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 71 | 71 / 0 | 0 / 0 |
| chain / interrupted | 87 | 71 / 16 | 16 / 16 |

Trace totals add disjoint terminal child samples only. Unique work unions half-open ordinals by full immutable view across primary processes; discarded overlap counts unique failed-batch ordinals accepted again in later successful drives. These measure accepted logical callbacks, excluding errors, yields and decoder CPU.


| Case / arm | Open native retrieved / unique / repeated entries | Peak directly protected / obsolete protected / unknown / reclaimable record bytes | Peak reclaimable extent bytes |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 381 / 56 / 325 | 5488 / 0 / 53536 / 0 | 0 |
| chain / interrupted | 2283 / 281 / 2002 | 35746 / 0 / 302686 / 0 | 0 |

Native entry counts cover labeled retrieval sources in explicit observation contexts; uniqueness is within each open, then summed. Failed-open counters remain separate in JSON. Protection peaks are independent sample maxima over active/sealed payload extents; reason totals overlap. Current means resident winner. Conservative dependency/control/recovery/reader coverage keeps protection exact=false.


| Case / arm | Primary retirement event visits | Unique proven-obsolete record bytes | Unique actual retired extent bytes / extents |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 59 | 1960 | 6291456 / 12 |
| chain / interrupted | 59 | 1960 | 6291456 / 12 |

Operational retirement events cover terminal drive scopes only. Predicate probes may repeat and do not partition storage. Only decision=retired counts actual retired extents; intermediate backend_retired and backend_error_uncertain do not. Physical identity includes incarnation and generation. Primary and all-cycle extracts are separate in JSON.


Exact history category peaks, all recovery counter sums, and sampled graph/root cursor progress are archived in JSON. Each metric peak is independent; category peaks need not occur at the same sample. Repeated reads are calculated within each open and then summed.


Every configured marking exit has committed batch/sequence growth, committed work growth meeting MIN_WORK_PER_EXIT, phase Marking and pending work; RESTARTS=0 has no marking cuts. Committed checkpoints match across cold restarts; all logged value/identity/alias/root checks pass. Four final cold reopens per arm check the exact live set and guest equality.

Primary timing and metadata totals exclude subsequent reuse cycles and the ancillary recovery-cut fixture. Cold-open counts in the table cover the entire arm. Metadata bytes are known successful-call public append payload counters, not occupied bytes; failed-call metadata bytes remain unknown. Occupancy columns are sampled native payload blocks / raw PGC log entries.

chain marking checkpoints: r0: seq=3 (+3 batches), work=16 (+16), pending=3; r1: seq=5 (+2 batches), work=32 (+16), pending=3.
chain failed batch attempts: r0: checkpoint seq=3, work=16 unchanged; raw PGC extent tail=52764->78574, log entries=3->3; r1: checkpoint seq=5, work=32 unchanged; raw PGC extent tail=130194->156004, log entries=5->5.

All failed attempts return the intended FenceData After error, preserve the full selected manifest and application state, and cold-resume that same checkpoint.

Read-only ledger audit: process exit status remains evidenced by successful parent driver completion, not independently observed here.
Oracle success is asserted by executed children; raw object payloads are not stored in JSONL for independent re-execution.
Recovery cut is mapping-I/O error return from open followed by process exit; not a mid-syscall kill.
History partitions describe observed retained records; unreferenced images alone do not establish failed attempts or reclaimability. GC record uniqueness uses full references within each open. Native entry visits are observed recovery operations, not distinct application transactions or total replay CPU. Primary trace unions use full immutable view identity across disjoint terminal child scopes; repeated work counts accepted logical ordinals only. Callback errors, yielding callbacks and partial decoder CPU are excluded. Failed-batch overlaps identify accepted work revisited after an unchanged selected checkpoint, not native CPU or wasted bytes. Physical and history peaks remain sample maxima.
Process-cold opens allow a warm OS page cache; occupancy is sampled, not an internal instantaneous peak.
