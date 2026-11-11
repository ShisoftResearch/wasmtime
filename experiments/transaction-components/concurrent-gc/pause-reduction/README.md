# Transaction admission during persistent GC

This iteration reduces synchronous work and extends admitted application time
for **both RetainedGraph and ParallelSnapshot**. It preserves object-table and
direct-offset addressing, MVCC and single-version operation, and scan-based
recovery. It does not make either collector lock-free or remove every
admission closure. Native control publication and destructive reclamation
still require their existing exclusive capability.

Completed validation: **924 passing test executions across nine builds**, zero
failures; 147 expected TLA+ outcomes matched; 90 final timing trials and three
production library checks passed. Extra concurrency-policy and generation-cell
checks are recorded separately. [Qualification](qualification/README.md) and
[measured results](measurements/RESULTS.md) preserve the full development ledger.

In the 8,192-slot alias fixture, the largest offset GC call's three-trial median
fell from about 111 to 15.5 ms for retained GC and from 109 to 15.7 ms for
parallel GC. This is a debug fixture, not a latency bound. Final closed windows
are still about 47 ms for offsets and 84–89 ms for tables on that small graph;
concurrent native publication/retirement remains unfinished work.

## What changed

1. Store root inventories are reused while an owned capture or fenced closing
   already owns the relevant snapshot. Bounded immutable E tracing needs no
   new root inventory and yields before F. Unbounded calls and a fresh F
   handoff still enumerate roots where required. Single-slice private F
   Gather/Prepare calls also reuse roots; larger calls keep a fresh inventory
   because they can execute handoff immediately. Report counters measure real
   enumerations rather than inferred savings. Within an inventory, exact raw
   handles are memoized only after successful resolution and canonicalization.
   Input order and retries after failed optional lookups are preserved.
2. A fresh exclusive recovery callback builds current E from its already
   selected inventory. Recovering a saved E still validates and reconstructs
   its historical cut. The optimization cannot substitute current state for
   a saved cut.
3. Bounded owned E tracing keeps the MVCC admission barrier but skips a full
   current-object rebase and history clearing. It cannot cross into F or
   cleanup; a subsequent full admission performs that work. A distinct private
   F admission also skips rebase for exactly one Gather/Prepare slice. Handoff,
   larger calls, recovery and exclusive fallback retain full admission.
4. F preparation stages recovered winners and layouts privately. Transactions
   may run between preparation calls. Before installing any winner, handoff
   validates log incarnation/revision, runtime identity, and control authority,
   then refreshes roots under the same exclusive admission. A stale plan is
   discarded while completed E marks survive. Two stale attempts trigger
   exclusive preparation so sustained writes cannot starve completion.
5. Strictly read-only single-version transactions still validate their reads
   and enter terminal commit, but avoid publication bootstrap and binding.
   They therefore do not invalidate F preparation. Writes, allocations,
   staged effects and existing publication bindings retain the full path.
6. Automatic pressure observation advances through at most 1,024 metadata
   entries/region transitions per batch. Rolling observations survive normal
   guest and GC activity; a pressured post-collection refresh starts afresh
   and retains its admission hold. Only a full observation publishes space
   geometry. An initial witness from one actual batch can admit a guest when
   every region has observed sufficient headroom. Native reservations remain
   the capacity authority. Automatic scheduling now requests interleaving by
   default for both collectors and both addressing modes.
7. Volatile transactional GC borrows volatile payloads while tracing and
   sweeps obsolete records without copying survivors. Generation checks,
   aliases, failure accounting and mapped survivors remain valid. A nonempty
   volatile arena keeps reusable capacity and can fragment; an empty one
   releases its backing. This trades survivor-copy work for retained capacity.

Private F preparation adds an owned winner queue and layout copy. Its memory
use scales with the selected keep set; this project intentionally does not
impose a new RAM bound or spill directory.

Root normalization now runs after actual GC admission. In offset builds a
physical root uses the GC's source permit, including closed F handoff; every
authentication failure aborts before collector advancement. An existing pending
cycle stays closed; a fresh pre-capture failure starts no cycle and need not
pause application work. Scalar/extern/unknown nonobjects retain their optional filtering. This
also fixes the earlier best-effort path silently omitting failed mapped roots.
Actual root slots and moving-reference repair retain their complete registry.

## Admission sequence

```
exclusive fresh E capture
    -> admitted immutable E tracing, bounded calls
    -> full F snapshot admission
    -> admitted private F preparation
    -> exclusive stamp check + fresh roots
         stale: retry private preparation, or exclusive fallback
         current: install F + trace roots + seal
    -> exclusive native maintenance/publication/retirement
    -> admitted application
```

An admitted return permits another transaction at the host boundary. The
same Store does not execute Wasm simultaneously with its GC API call. Active
snapshots and incomplete transactions still prevent destructive admission.
Background parallel marking and transactions can overlap against owned E;
private F preparation is cooperative between calls.

## Model evidence

Models were checked before the corresponding synchronization/lifetime edits.
The suites include safe configurations, deliberately unsafe controls and
execution witnesses. An expected counterexample is not a safe-model failure.

| Suite | Purpose | Evidence |
| --- | --- | --- |
| Root inventory | Frozen ownership, fresh handoff, bounded E-only return | [Initial results](root-inventory/evidence/report.json), [trace refinement](root-inventory/trace/evidence/report.json) |
| Private F admission | Single-slice root reuse and history-preserving preparation, full handoff | [12 root outcomes](root-inventory/preparation/RESULTS.md), [19 admission outcomes](root-inventory/preparation/mvcc/RESULTS.md) |
| Root resolution | Exact-success memoization; typed mapped roots fail closed under GC admission | [12 memoization outcomes](root-inventory/dedup/RESULTS.md), [14 admission outcomes](root-inventory/admission/RESULTS.md) |
| Coordination | F stamp/retry/fallback, roots, trace admission, fresh versus saved inventory | [38 outcomes](coordination/RESULTS.md), [native source audit](coordination/ASTRA-REVIEW.md) |
| Pressure | Advisory rolling scans, native authority, holds, initial witness, progress during maintenance | [Design and outcomes](pressure/README.md), [maintenance refinement](pressure/maintenance/evidence/report.json) |
| Read-only commit | Certification, terminal gate, no dropped effects | [Five outcomes](read-only/evidence/report.json) |
| Volatile sweep | Survivor stability, generation safety, partial failure | [Design and eight outcomes](volatile/README.md) |

These are bounded abstract checks with explicit assumptions. Native recovery,
ABI, allocator and source validation still require the implementation tests.
Timing is qualified separately in [the measurement record](measurements/README.md).

## Remaining sources of delay

| Source | Result of this iteration | Remaining limitation |
| --- | --- | --- |
| Repeated root enumeration/normalization | Removed on owned bounded E/capture/fenced-tail increments | A genuinely fresh root inventory still scales with root slots |
| Repeated historical reconstruction | Fresh E uses current selection directly | Saved E and crash recovery must reconstruct durable authority |
| Repeated MVCC rebase during E | Removed from the owned E-only route | Full F/destructive admission still rebases and excludes active snapshots |
| F materialization | Moved into private preparation with admitted boundaries | Snapshot scan/encoding and fenced installation/root traversal remain synchronous |
| Automatic pressure scan | Bounded rolling metadata batches | Reader setup, region vector construction and storage I/O have no wall-clock bound |
| Volatile survivor copying | Removed; stable records are swept | Marking and sweep are still quiescent and proportional to reachable/candidate records |
| Native control preparation/publication | Existing bounded transitions preserved | `PreparationExclusion` excludes ordinary writers for the prepared authority; reopening requires a different accepted-suffix publication protocol |
| Physical retirement | Existing durable proofs and exclusive capability preserved | Application writes cannot invalidate reclamation's source proof |
| Optional moving-offset compaction | Kept qualified, no ABI shortcuts | Synchronous full-graph copy and reference repair remain outside slice bounds |
| Recovery scan | Correct scan-based reconstruction retained | Startup cost grows with retained storage; no directory/cache was added |
| Flush/fence latency | Durability ordering preserved | Individual device/OS calls have no hard latency bound |

The last five rows remain research work, rather than resolved pauses. In
particular, a small four-object benchmark cannot establish that full-graph
moving compaction is insignificant. Further control concurrency or staged
movement must first model live-source protection, late commits, handoff,
crash/recovery and root repair; simply reopening the current gate is unsafe.
