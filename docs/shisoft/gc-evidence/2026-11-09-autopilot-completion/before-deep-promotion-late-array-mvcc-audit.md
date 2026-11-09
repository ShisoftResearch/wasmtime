Audit PASS (V4_ledger_audit): 246 rows; N=128, array slots=8192, restarts=4, reuse rounds=1.

| Case / arm | Mark / batch / phase / recovery exits | Cold opens | Primary calls / batches | Metadata bytes | Peak occupied / PGC entries | Reused block keys |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| largearray / uninterrupted | 0 / 0 / 0 / 0 | 6 | 15731 / 1092 | 27392278 | 67 / 1089 | 60 |
| largearray / interrupted | 4 / 4 / 0 / 1 | 16 | 15635 / 1092 | 27392278 | 67 / 1090 | 77 |

| Case / arm | Peak history records / record bytes / payload bytes | Successful open reads / repeated reads / bytes / repeated bytes | Injected failed opens / reads / repeated reads |
| --- | ---: | ---: | ---: |
| largearray / uninterrupted | 17442 / 28132900 / 27365452 | 0 / 0 / 0 / 0 | 0 / 0 / 0 |
| largearray / interrupted | 34951 / 56370052 / 54832208 | 2177 / 2116 / 3449195 / 3398169 | 1 / 0 / 0 |

| Case / arm | Accepted logical work | Unique / repeated work | Failed-batch accepted / revisited later |
| --- | ---: | ---: | ---: |
| largearray / uninterrupted | 8709 | 8709 / 0 | 0 / 0 |
| largearray / interrupted | 8741 | 8709 / 32 | 32 / 32 |

Trace totals add disjoint terminal child samples only. Unique work unions half-open ordinals by full immutable view across primary processes; discarded overlap counts unique failed-batch ordinals accepted again in later successful drives. These measure accepted logical callbacks, excluding errors, yields and decoder CPU.


| Case / arm | Open native retrieved / unique / repeated entries | Peak directly protected / obsolete protected / unknown / reclaimable record bytes | Peak reclaimable extent bytes |
| --- | ---: | ---: | ---: |
| largearray / uninterrupted | 1501 / 280 / 1221 | 550702 / 0 / 28614844 / 0 | 0 |
| largearray / interrupted | 35307 / 8714 / 26593 | 550702 / 0 / 56502586 / 0 | 0 |

Native entry counts cover labeled retrieval sources in explicit observation contexts; uniqueness is within each open, then summed. Failed-open counters remain separate in JSON. Protection peaks are independent sample maxima over active/sealed payload extents; reason totals overlap. Current means resident winner. Conservative dependency/control/recovery/reader coverage keeps protection exact=false.


| Case / arm | Primary retirement event visits | Unique proven-obsolete record bytes | Unique actual retired extent bytes / extents |
| --- | ---: | ---: | ---: |
| largearray / uninterrupted | 397 | 178752 | 36175872 / 69 |
| largearray / interrupted | 401 | 178752 | 36700160 / 70 |
largearray / interrupted: latest marking cut reached 94.06% of 8709 observed unique logical work units in one immutable view.

Operational retirement events cover terminal drive scopes only. Predicate probes may repeat and do not partition storage. Only decision=retired counts actual retired extents; intermediate backend_retired and backend_error_uncertain do not. Physical identity includes incarnation and generation. Primary and all-cycle extracts are separate in JSON.


Exact history category peaks, all recovery counter sums, and sampled graph/root cursor progress are archived in JSON. Each metric peak is independent; category peaks need not occur at the same sample. Repeated reads are calculated within each open and then summed.


Every configured marking exit has committed batch/sequence growth, committed work growth meeting MIN_WORK_PER_EXIT, phase Marking and pending work; RESTARTS=0 has no marking cuts. Committed checkpoints match across cold restarts; all logged value/identity/alias/root checks pass. Four final cold reopens per arm check the exact live set and guest equality.

Primary timing and metadata totals exclude subsequent reuse cycles and the ancillary recovery-cut fixture. Cold-open counts in the table cover the entire arm. Metadata bytes are known successful-call public append payload counters, not occupied bytes; failed-call metadata bytes remain unknown. Occupancy columns are sampled native payload blocks / raw PGC log entries.

largearray marking checkpoints: r0: seq=257 (+257 batches), work=2048 (+2048), pending=1; r1: seq=513 (+256 batches), work=4096 (+2048), pending=1; r2: seq=769 (+256 batches), work=6144 (+2048), pending=1; r3: seq=1025 (+256 batches), work=8192 (+2048), pending=1.
largearray failed batch attempts: r0: checkpoint seq=257, work=2048 unchanged; raw PGC extent tail=6634070->6659880, log entries=257->257; r1: checkpoint seq=513, work=4096 unchanged; raw PGC extent tail=13267604->13293414, log entries=513->513; r2: checkpoint seq=769, work=6144 unchanged; raw PGC extent tail=19901138->19926948, log entries=769->769; r3: checkpoint seq=1025, work=8192 unchanged; raw PGC extent tail=26534644->26560454, log entries=1025->1025.

All failed attempts return the intended FenceData After error, preserve the full selected manifest and application state, and cold-resume that same checkpoint.

Read-only ledger audit: process exit status remains evidenced by successful parent driver completion, not independently observed here.
Oracle success is asserted by executed children; raw object payloads are not stored in JSONL for independent re-execution.
Recovery cut is mapping-I/O error return from open followed by process exit; not a mid-syscall kill.
History partitions describe observed retained records; unreferenced images alone do not establish failed attempts or reclaimability. GC record uniqueness uses full references within each open. Native entry visits are observed recovery operations, not distinct application transactions or total replay CPU. Primary trace unions use full immutable view identity across disjoint terminal child scopes; repeated work counts accepted logical ordinals only. Callback errors, yielding callbacks and partial decoder CPU are excluded. Failed-batch overlaps identify accepted work revisited after an unchanged selected checkpoint, not native CPU or wasted bytes. Physical and history peaks remain sample maxima.
Process-cold opens allow a warm OS page cache; occupancy is sampled, not an internal instantaneous peak.
