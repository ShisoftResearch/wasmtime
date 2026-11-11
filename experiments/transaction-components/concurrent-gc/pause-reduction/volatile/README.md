# Nonmoving transactional volatile collection

2026-11-10, logging-addressing research worktree. Scope: native transactional
`ObjectHeap` / `ObjectTable` volatile collection. Ordinary Wasmtime GC, durable
storage, shared runtime admission, and MVCC synchronization are unchanged.

## Investigation and decision

The parent reported about 18.6 ms for the volatile part of a benchmark with
4,096 reachable records. That path copied all 4,100 survivors to reclaim 4,100
obsolete records. `ObjectTable::collect_volatile_objects` already runs after
transaction/workspace exclusion and the existing MVCC current-state rebase.
Its old `compact_records` path invalidated every old record handle and rebuilt
the heap, including mappings for persistent records.

`discard_unreferenced_record` already implements the required ownership rule:
it validates the generation cell and releases a volatile arena allocation before
removing its cell. The arena completes fallible planning before mutating a free.
A rejected free therefore leaves the body, payload Vec, encoded-byte charge, and
record cell intact. Successful removal increments the cell generation or disables
an exhausted cell permanently. Mapped-cell removal drops its resident metadata
and source Arc without retiring or mutating any native storage.

The durable-cleaner `discard_obsolete_records_step` also uses current-handle
comparison, but requires exclusive durable-cleaner admission and source-lease
validation. It is not the volatile collector's protocol and was not repurposed.
The new collector reuses its lower-level candidate and generation-checked discard
primitives under the existing volatile collector fence. The old moving collector
also discarded all obsolete resident cells at this fence; no new permission to
retire physical storage or discard a live reader's record is introduced.

## Implementation

1. `ObjectHeap::trace_object_ids` borrows the authoritative volatile payload
   through its existing shared `&self` borrow. It reserves worst-case child-ID
   vector scratch and preserves field/element order, null filtering, and duplicate
   edges. The mapped path retains its existing payload decode and combined
   decoded-value / child-ID scratch reservation.
2. The object table traces and validates the graph before removing anything.
   It clears unreachable nonpersistent slots and their aliases, rebuilds slot
   hole metadata, and retires unused reserved transaction handles before the
   fallible record sweep. Persistent objects and live bridge objects remain roots.
3. The sweep inspects every record-cell index once, including holes. A record is
   retained exactly when its owning object's live slot has the same generation-
   checked current handle. Every other mapped or volatile cell is discarded in
   place. Surviving handles, encoded bodies, locations, payloads, and mappings
   are unchanged. No survivor set, handle remap, or replacement heap is built.
4. If all volatile records are gone, a private fresh arena with the same policy
   replaces the empty arena. Record cells and mapped records remain intact, so
   arena replacement cannot reset handle generations or evade exhausted cells.
   If arena construction fails, the old empty arena remains valid.

A free failure can now follow successful slot retirement and earlier record
reclamation. The function returns an error with a consistent partially cleaned
heap: surviving current handles still work; failed body records remain occupied
and fully charged; cleared aliases stay retired. Retrying starts another scan
and can reclaim remaining obsolete records if its allocation policy permits.
There is no rollback that resurrects a cleared object.

The obsolete `compact_records` method was removed rather than retained as a
legacy/test-only moving mode. Its existing explicit-compaction test and one
exhaustion assertion were narrowly updated in `object_heap/cells/heap_tests.rs`
to test nonmoving reclamation and generation preservation across an empty arena
reset. Other existing tests and allocator modules were not edited.

## Memory and latency limits

This removes survivor serialization/copying and volatile payload clones from the
collection path. The collection still traces the complete reachable graph and
scans the full record-cell inventory synchronously. It is not an incremental or
concurrent collector and imposes no wall-clock bound.

When any volatile record remains, backing chunks, arena free pools, cell capacity,
and some allocator metadata remain available for reuse. Collection no longer
compacts away fragmentation or shrinks a partially occupied arena. A fragmented
arena can therefore reject an allocation under a finite backing cap even when
the aggregate free bytes would suffice after relocation. The existing raw-byte,
metadata, arena-work, admission-byte, payload, cell, generation, and scratch
limits are still enforced. This is an intentional memory/latency tradeoff, not
a promise of lower RSS or universal allocation success.

Successful obsolete frees release all owned payload Vecs and encoded arena spans;
retained free backing is accounted allocator capacity rather than unreachable
record ownership. Once no volatile records remain, volatile backing capacity,
encoded bytes, and owned payload bytes reach zero, even with mapped survivors.
Ordinary direct discards keep their previous free-pool behavior; only the
collector explicitly releases the all-empty arena.

## Model checking before production edits

`VolatileSweep.tla` models three record cells and two objects, arbitrary volatile
versus mapped cells, generations at ordinary/exhaustion boundaries, arbitrary
survivor sets, slot/alias retirement, successful free prefixes, rejected frees,
retry, an empty-arena reset, and cell reuse. It abstracts the completed trace and
MVCC exclusion rather than proving the runtime's quiescence implementation.

All eight checks matched before production edits. Source/JAR hashes and exact
TLC commands are in `evidence/report.json`:

| Check | Outcome | Distinct states |
| --- | --- | ---: |
| Safe | exhausted; current handles, accounting, aliases and generations hold | 2,128 |
| StableSurvivors | exhausted; kept handles stay unchanged | 1,176 |
| FreeCurrent | expected current-cell violation | 514 |
| RemoveBeforeFree | expected uncharged-body violation | 517 |
| ReuseABA | expected stale-generation alias violation | 1,521 |
| ResetLiveArena | expected live-body/empty-capacity violation | 1,286 |
| MoveCurrent | expected survivor-handle violation | 854 |
| FailedPrefixWitness | reached a rejected free after successful earlier reclamation | 777 |

The five unsafe configurations must fail their named invariant. The last check
uses an expected invariant counterexample as a positive reachability witness.
The model makes no claim that arbitrary stale handles become current aliases,
that native retirement is authorized, or that rejection is recoverable under
an unchanged insufficient work limit.

Reproduce without Cargo:

```sh
python3 experiments/transaction-components/concurrent-gc/pause-reduction/volatile/check.py
```

## Native validation

Seven new `volatile_gc_` tests cover borrowed struct/array trace order and scratch
limits; duplicate aliases and cycles; unreachable alias retirement and record
reuse; retained/reused partial arena capacity without survivor copying; empty
arena release with mapped current cells; obsolete mapped and volatile versions
without obsolete-source reads; and rejected frees after a successful sweep prefix.
The two narrowly updated heap tests retain finite limits and generation-exhaustion
coverage, including empty-arena reset.

The parent runs Cargo serially with other worktree tasks. `handoff.json` records
source/model hashes and qualification status. No Cargo command was run by the
volatile worker. The initial benchmark number is parent-supplied baseline
context; no improvement figure is claimed until the parent measures this patch.


### Mapped fixture ABI correction

Parent review identified that `encode_object_record_for_test` emits a draft
header with flags zero. The mapped scalar fixture now conditionally decodes that
header with `TxObjectHeader::read_from_prefix`, sets `DIRECT_OBJECT_RECORD_FLAG`
for `transaction-address-offset`, and writes it with `as_bytes` before adding the
native data-record frame. This matches the production direct-graph header path.
The scalar payload uses the existing fixed object-value ABI and is unchanged;
no alternate serializer or durable legacy format is introduced. Table addressing
keeps its original header. Both production source hashes remain unchanged;
`handoff.json` records the revised fixture hash. Native execution remains with
the parent.


## Archived four-profile core qualification

The parent's completed core runs passed table 68, table+MVCC 70, offset 67,
and offset+MVCC 69 tests, each with zero failures and two ignored subprocess
helpers. All four include the seven new volatile tests and eight pressure-module
tests, including the parent's maintenance-tick progress regression. The native
fixtures use the corrected direct-record header ABI in offset profiles.

`core-qualification/report.json` records each exact test name/outcome, duration,
raw and compressed log SHA-256, and relevant source snapshot hashes. Compressed
logs and source snapshots are retained in `core-qualification/logs/` and
`core-qualification/sources/`. The relevant snapshots were captured immediately
before the requested dead-helper cleanup below; the parent identifies these as
the qualified revision. Raw logs contain no complete command lines or compile-time
source hashes, and the manifest explicitly records that limit. These are filtered
core tests, not the still-running final qualification or new performance results.

### Dead compactor helper cleanup after qualification

A repository-wide `rg` check found `next_generation_floor` had no production
caller after removing the compactor: only its old tests called it.
`highest_generation` existed solely to calculate that floor. Both the helper and
its bookkeeping were removed, as was the unreferenced heap block-count constant.
The old moving-floor test now checks a nonmoving survivor and reused-hole
generation; the exhausted-cell test retains real no-wrap/no-growth checks and
loses only its removed-helper assertion. The constructor's seeded generation
helper remains in use by normal construction and the max-generation fixture.

`dead-helper-cleanup.json` distinguishes before/after hashes and links the
qualified pre-cleanup source snapshots. Per-cell generations, exhaustion guards,
arena policy, tracing, sweep semantics, and current-handle checks are unchanged.
Formatting and diff checks pass. Native reruns after this narrow cleanup remain
with the parent; no Cargo command was run by this worker.
