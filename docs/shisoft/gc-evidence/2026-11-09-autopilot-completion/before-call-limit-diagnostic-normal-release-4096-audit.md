Audit PASS (V4_ledger_audit): 143 rows; N=4096, array slots=32768, restarts=0, reuse rounds=2.

| Case / arm | Mark / batch / phase / recovery exits | Cold opens | Primary calls / batches | Metadata bytes | Peak occupied / PGC entries | Reused block keys |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| chain / uninterrupted | 0 / 0 / 0 / 0 | 7 | 58155 / 3 | 444272 | 11 / 1 | 19 |
| chain / interrupted | 0 / 0 / 0 / 0 | 7 | 58155 / 3 | 444272 | 11 / 1 | 19 |
| shared-cycle / uninterrupted | 0 / 0 / 0 / 0 | 7 | 58155 / 3 | 444272 | 11 / 1 | 19 |
| shared-cycle / interrupted | 0 / 0 / 0 / 0 | 7 | 58155 / 3 | 444272 | 11 / 1 | 19 |
| largearray / uninterrupted | 0 / 0 / 0 / 0 | 7 | 91446 / 5 | 494484 | 13 / 1 | 19 |
| largearray / interrupted | 0 / 0 / 0 / 0 | 7 | 91446 / 5 | 494484 | 13 / 1 | 19 |

| Case / arm | Peak history records / record bytes / payload bytes | Successful open reads / repeated reads / bytes / repeated bytes | Injected failed opens / reads / repeated reads |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 4 / 1116 / 940 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| chain / interrupted | 4 / 1116 / 940 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| shared-cycle / uninterrupted | 4 / 1116 / 940 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| shared-cycle / interrupted | 4 / 1116 / 940 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| largearray / uninterrupted | 4 / 1116 / 940 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| largearray / interrupted | 4 / 1116 / 940 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |

| Case / arm | Accepted logical work | Unique / repeated work | Failed-batch accepted / revisited later |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 16391 | 16391 / 0 | 0 / 0 |
| chain / interrupted | 16391 | 16391 / 0 | 0 / 0 |
| shared-cycle / uninterrupted | 16391 | 16391 / 0 | 0 / 0 |
| shared-cycle / interrupted | 16391 | 16391 / 0 | 0 / 0 |
| largearray / uninterrupted | 49157 | 49157 / 0 | 0 / 0 |
| largearray / interrupted | 49157 | 49157 / 0 | 0 / 0 |

Trace totals add disjoint terminal child samples only. Unique work unions half-open ordinals by full immutable view across primary processes; discarded overlap counts unique failed-batch ordinals accepted again in later successful drives. These measure accepted logical callbacks, excluding errors, yields and decoder CPU.


| Case / arm | Open native retrieved / unique / repeated entries | Peak directly protected / obsolete protected / unknown / reclaimable record bytes | Peak reclaimable extent bytes |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 43170 / 8356 / 34814 | 951596 / 0 / 2693732 / 0 | 0 |
| chain / interrupted | 43170 / 8356 / 34814 | 951596 / 0 / 2693732 / 0 | 0 |
| shared-cycle / uninterrupted | 43170 / 8356 / 34814 | 951596 / 0 / 2693732 / 0 | 0 |
| shared-cycle / interrupted | 43170 / 8356 / 34814 | 951596 / 0 / 2693732 / 0 | 0 |
| largearray / uninterrupted | 42972 / 8334 / 34638 | 2262236 / 0 / 1393024 / 0 | 0 |
| largearray / interrupted | 42972 / 8334 / 34638 | 2262236 / 0 / 1393024 / 0 | 0 |

Native entry counts cover labeled retrieval sources in explicit observation contexts; uniqueness is within each open, then summed. Failed-open counters remain separate in JSON. Protection peaks are independent sample maxima over active/sealed payload extents; reason totals overlap. Current means resident winner. Conservative dependency/control/recovery/reader coverage keeps protection exact=false.


| Case / arm | Primary retirement event visits | Unique proven-obsolete record bytes | Unique actual retired extent bytes / extents |
| --- | ---: | ---: | ---: |
| chain / uninterrupted | 4131 | 475240 | 5242880 / 10 |
| chain / interrupted | 4131 | 475240 | 5242880 / 10 |
| shared-cycle / uninterrupted | 4131 | 475240 | 5242880 / 10 |
| shared-cycle / interrupted | 4131 | 475240 | 5242880 / 10 |
| largearray / uninterrupted | 4135 | 1130560 | 6815744 / 11 |
| largearray / interrupted | 4135 | 1130560 | 6815744 / 11 |

Operational retirement events cover terminal drive scopes only. Predicate probes may repeat and do not partition storage. Only decision=retired counts actual retired extents; intermediate backend_retired and backend_error_uncertain do not. Physical identity includes incarnation and generation. Primary and all-cycle extracts are separate in JSON.


Exact history category peaks, all recovery counter sums, and sampled graph/root cursor progress are archived in JSON. Each metric peak is independent; category peaks need not occur at the same sample. Repeated reads are calculated within each open and then summed.


Every configured marking exit has committed batch/sequence growth, committed work growth meeting MIN_WORK_PER_EXIT, phase Marking and pending work; RESTARTS=0 has no marking cuts. Committed checkpoints match across cold restarts; all logged value/identity/alias/root checks pass. Four final cold reopens per arm check the exact live set and guest equality.

Primary timing and metadata totals exclude subsequent reuse cycles and the ancillary recovery-cut fixture. Cold-open counts in the table cover the entire arm. Metadata bytes are known successful-call public append payload counters, not occupied bytes; failed-call metadata bytes remain unknown. Occupancy columns are sampled native payload blocks / raw PGC log entries.

chain marking checkpoints: .
shared-cycle marking checkpoints: .
largearray marking checkpoints: .

MARK_BATCH_CUT disabled: no abandoned checkpoint-attempt coverage.

Read-only ledger audit: process exit status remains evidenced by successful parent driver completion, not independently observed here.
Oracle success is asserted by executed children; raw object payloads are not stored in JSONL for independent re-execution.
Recovery cut is mapping-I/O error return from open followed by process exit; not a mid-syscall kill.
History partitions describe observed retained records; unreferenced images alone do not establish failed attempts or reclaimability. GC record uniqueness uses full references within each open. Native entry visits are observed recovery operations, not distinct application transactions or total replay CPU. Primary trace unions use full immutable view identity across disjoint terminal child scopes; repeated work counts accepted logical ordinals only. Callback errors, yielding callbacks and partial decoder CPU are excluded. Failed-batch overlaps identify accepted work revisited after an unchanged selected checkpoint, not native CPU or wasted bytes. Physical and history peaks remain sample maxima.
Process-cold opens allow a warm OS page cache; occupancy is sampled, not an internal instantaneous peak.
