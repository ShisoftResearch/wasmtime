# Transactional/persistent GC memory costs

All twelve qualified-v3 profiles passed: default/MVCC × file/two-region multi × 32/128/512 objects, four rounds per process. GC-origin requested peaks were 799,866–2,719,986 B; Recovery-origin peaks were 1,122,509–2,733,695 B. After Store drop, every cell retained **0 B GC-origin and 0 B Resident-origin**; Recovery retained 352 B for file and 656 B for multi. These snapshots precede Engine drop.

The 40-round same-Store runs also passed in both configurations at 32 and 128
objects. Current table/version-map entries and reusable record-cell pools stay
at their population-dependent sizes while global object IDs advance. Exact
requested-byte changes are reported below; this is not a claim of flat RSS.

## Allocation results

All numbers are requested Rust-heap bytes. Origin peaks are allocation-origin
high-water marks over one independent process. Retained columns are current
bytes **after Store drop, before Engine drop**. GC-origin retained bytes can
include buffers moved into resident state; they are not pure workspace.

| Build | Backend | Objects | GC origin peak B | Recovery origin peak B | Resident origin peak B | Retained GC / Resident / Recovery B |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| default | file | 32 | 799,866 | 1,122,509 | 2,402,680 | 0 / 0 / 352 |
| default | file | 128 | 923,514 | 1,169,357 | 2,528,568 | 0 / 0 / 352 |
| default | file | 512 | 2,719,986 | 2,176,285 | 3,030,072 | 0 / 0 / 352 |
| default | multi | 32 | 1,070,442 | 1,673,295 | 2,402,680 | 0 / 0 / 656 |
| default | multi | 128 | 1,100,394 | 1,720,143 | 2,528,568 | 0 / 0 / 656 |
| default | multi | 512 | 2,493,448 | 2,731,031 | 3,030,072 | 0 / 0 / 656 |
| mvcc | file | 32 | 799,866 | 1,126,429 | 2,402,680 | 0 / 0 / 352 |
| mvcc | file | 128 | 923,514 | 1,173,277 | 2,528,568 | 0 / 0 / 352 |
| mvcc | file | 512 | 2,719,986 | 2,180,205 | 3,030,072 | 0 / 0 / 352 |
| mvcc | multi | 32 | 1,070,442 | 1,675,959 | 2,402,680 | 0 / 0 / 656 |
| mvcc | multi | 128 | 1,052,402 | 1,722,807 | 2,528,568 | 0 / 0 / 656 |
| mvcc | multi | 512 | 2,493,448 | 2,733,695 | 3,030,072 | 0 / 0 / 656 |

## Phase windows and whole-run context

A phase-window peak includes all tracked live heap during that GC or Recovery
window, including preexisting state. “Above entry” is net live growth over that
window's entry, not isolated scratch. The total peak below covers the entire
run, including setup/Engine/JIT/harness. Application current is measured at the
same post-Store/pre-Engine checkpoint. Independent origin peaks need not occur
simultaneously and must not be summed.

| Build | Backend | Objects | GC window live peak B | GC above entry B | Recovery window live peak B | Recovery above entry B | Whole-run total peak B | Application current B |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| default | file | 32 | 6,487,505 | 783,418 | 3,956,521 | 1,122,157 | 6,532,054 | 2,429,195 |
| default | file | 128 | 6,690,390 | 854,842 | 3,998,902 | 1,169,005 | 6,690,390 | 2,423,960 |
| default | file | 512 | 8,894,731 | 2,460,186 | 5,022,627 | 2,175,933 | 8,894,731 | 2,437,685 |
| default | multi | 32 | 7,107,558 | 1,069,626 | 4,543,249 | 1,672,639 | 8,021,946 | 2,417,919 |
| default | multi | 128 | 7,288,308 | 1,099,578 | 4,600,215 | 1,719,487 | 8,180,160 | 2,426,669 |
| default | multi | 512 | 9,473,459 | 2,482,144 | 5,586,848 | 2,730,375 | 9,564,545 | 2,399,942 |
| mvcc | file | 32 | 6,476,548 | 684,026 | 3,949,172 | 1,126,077 | 7,099,513 | 2,417,926 |
| mvcc | file | 128 | 6,703,018 | 755,450 | 4,016,298 | 1,172,925 | 7,270,551 | 2,437,436 |
| mvcc | file | 512 | 8,846,418 | 2,360,794 | 4,989,474 | 2,179,853 | 8,846,418 | 2,400,612 |
| mvcc | multi | 32 | 7,099,404 | 862,362 | 4,534,775 | 1,675,303 | 8,012,080 | 2,406,181 |
| mvcc | multi | 128 | 7,302,126 | 818,138 | 4,617,545 | 1,722,151 | 8,193,754 | 2,441,335 |
| mvcc | multi | 512 | 9,482,779 | 2,385,584 | 5,610,352 | 2,733,039 | 9,573,641 | 2,420,182 |

## Same-Store retention

Each configuration completed 40 rounds per population, replacing four nodes
per round, with one Store and Instance throughout the loop. Every post-GC
checkpoint preserved all values/self references/root aliases. Directory and
object-version entries remain equal to the live population; reservations stay
zero. Object-granule keys stay one and other granule keys two.
The recorded field `directory_entries` names the existing shared Runtime RAM
inventory of persistent objects; it is not an additional durable lookup directory.

| Build | Objects | Directory / version entries | Cell pool / free | Final next object ID | Final requested-live change from initial B | Final online GC-origin current B | Final online Resident current B |
| --- | ---: | --- | --- | ---: | ---: | ---: | ---: |
| default | 32 | 32 / 32 | 96 / 64 | 192 | 46,048 | 258,928 | 2,392,440 |
| default | 128 | 128 / 128 | 384 / 256 | 288 | 139,344 | 384,960 | 2,487,608 |
| mvcc | 32 | 32 / 32 | 96 / 64 | 192 | 46,048 | 258,928 | 2,392,440 |
| mvcc | 128 | 128 / 128 | 384 / 256 | 288 | 139,344 | 384,960 | 2,487,608 |

Global IDs are never reused: the frontier advances by 160 per 40-round loop
without retaining a map key per dead ID. Both builds observe 789 physical
generation advances at population 32 and 669 at 128. The final online-run
post-Store snapshots have GC/Resident current zero and Recovery current 544 B.
The requested-live changes above include other collector/application/harness
state and are not assigned wholly to a particular map.

The initial online regression grew four table entries and 44 record cells per
round. Cleanup now reuses cells and removes exact mark-dead metadata under
exclusive GC admission. A remaining dead-ID version-map history was separately
measured and removed only on the proven GC-dead paths; generic removal still
preserves version floors. Allocation frontiers and live/reserved floors remain.

## Main resident component

The volatile object arena normally admits four 512 KiB blocks at a time:
**2,097,152 B (2 MiB) raw backing**, plus per-line nodes/history and other
metadata. Admission is lazy; smaller explicit capacity can constrain it and
large records can need larger spans. Freed arena capacity remains reusable
while the heap lives. This fixed component explains much of the small-heap
Resident peak; it is not two MiB per object or per GC step.

Resident tags cover record cells, volatile arena/body ownership, cloned/decoded
payloads, sparse table slots, bridge/handle maps, selected runtime
object/root/version/layout inserts and recovery merges. Coverage is partial:
moved-in allocations keep their original origin, and Resident-tagged staging
can later be discarded. Encoding and returned temporary collections retain
their enclosing phase. The object table remains fully resident.

## Method and evidence

Each allocation cell uses a separate process with `PROFILE=1`, four rounds,
256 log blocks per region and unlimited slices (`max_slices=null`). The online
runs use 40 rounds at 32/128 objects. Profiles start before Engine creation;
JSON construction is outside GC/Recovery windows. All twelve final profiles
are VALID; all 48 profiled rounds passed the value, identity, alias and reopen
checks, including both actual source regions for multi. The compact summary
preserves exact counter paths, source/binary bindings and raw ledger hashes:
[gc-memory-costs.json](gc-evidence/2026-10-27-gc-memory-costs.json).

Raw ledgers are under
`/home/shisoft/.cache/wasmtime-gc-measurements/completion-2026-10-27/qualified-v3/`,
with names `memory-{default|mvcc}-{file|multi}-{32|128|512}.jsonl` and
`online-{default|mvcc}.jsonl`.

The opt-in Linux test allocator passes System pointers/layouts through unchanged.
Requested current is tracked live capacity; cumulative bytes count allocation
traffic including the full new realloc size. Usable-size accounting is disabled.
These are hook-lifetime peaks, not RSS, mmap capacity or allocator metadata;
realloc overlap can conservatively exceed physical overlap. The static observer
uses 12,587,312 B in these runs, reported separately from heap requests; it is
not a production GC cost or cap. Process-wide GC/Recovery phases include
worker allocations; Resident is a TLS origin tag.
Instrumented timings include serialized bookkeeping: use unprofiled runs for
latency comparisons. Original Wasmtime/WasmGC collectors are unchanged.

A real 64-block exhaustion regression also passes: after successful replacement
commits and an actual out-of-contiguous-chunks error, cold reopen verifies the
entire committed prefix, self references and root aliases. The larger churn
matrix uses 1,024 blocks after exhausting its former 256-block storage; that
fixed storage capacity is distinct from Rust-heap cost.
