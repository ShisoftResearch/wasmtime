# Batched GC relocation publication and recovery qualification

GC now groups finished-object relocation certificates into main-log records.
In the matched 8,192-object ext4 debug trial, publication fell from **8,193
records to 35**, publication time from **20.759 s to 0.206 s**, and total
exclusive-after-open GC API time from **45.137 s to 24.465 s**. All application
value, alias and inventory assertions passed. This reduces accumulated exclusive
work; the largest individual exclusive GC call remained about three seconds.

Implementation: `26e1782176` adds the test-only copy observer; `5d442cc258`
implements grouped publication, replay stabilization and runtime/model tests.
The baseline already includes the earlier [control-proof packing](2026-11-09-gc-control-packing-results.md).
These measurements are a separate matched comparison, not an extension of its
differently instrumented timing samples.

## Protocol and implementation

Each object still passes source validation, raw destination allocation, copying,
destination readback and durable finish independently. The existing native
raw-copy persistence operations remain intact. The new `GcCopyBatch` retains
finished destinations, validation proofs and expected resident mappings until
publication. Its 64 KiB producer target holds up to 248 fixed 264-byte frames;
this is neither a decoder limit nor a total GC-memory bound.

A group contains one physical region/incarnation/epoch and increasing serials.
Before appending anything, publication checks every expected mapping, source
provenance and destination proof. It appends one complete wrapper and one LP,
then preserves the existing data, LP-entry and visible-count flush/fence pairs.
Only acknowledgment permits installing replacement RAM aliases. ObjectIds stay
unchanged. Both control survivor capture and mixed-chunk cleaning use the helper.

Groups drain at the target, scope changes and end, before reusing control
certificates, before final inventory checks, before releasing cleaner caches,
and before retiring chunks. A finished record may wait while the previous
scope drains. Old sources remain authoritative until the group is acknowledged.
The cleaner drains before obsolete-source cleanup so pending RAM aliases cannot
be mistaken for final mappings. Source-chunk boundaries explain 35 publications
rather than the arithmetic minimum of 34 in the largest trial.

Any failed append, lost acknowledgment or partial RAM installation poisons the
controller. Successful replay must rebuild and apply the whole committed group
before ordinary maintenance continues. Recovery checks the entire wrapper and
every frame; malformed suffixes cannot yield a successful decoded prefix. One
frame naturally forms a singleton group; there is no legacy-format reader.
The full RAM object table and scan-based reconstruction remain the architecture.
The original Wasmtime GC algorithms are unchanged.

## Visible counts require durability before replay

Model iteration exposed a gap that grouping must not preserve: the native log
writes its visible count before the final fence. An error at that fence can
leave a count readable from mapped memory without an acknowledged durability
guarantee. Scanning those bytes alone cannot justify reclaiming the old source.

The backend now stabilizes observed PGC and relocation-log header prefixes under
the storage lock and fences each affected physical region. It rewrites no
payload or count bytes. The gate runs before fresh/recovered GC snapshot capture
when no cycle/capture is active, and after failed-GC allocator refresh before
object replay. A failed stabilization leaves maintenance blocked on retry;
it does not authorize installation or retirement.

The native fault regression commits one certificate, then fails the next
publication before its third data fence. The mapped count exposes that second
certificate despite the error. A further injected stabilization failure cannot
advance recovery authority. A successful retry flushes the headers and fences
the region without writing records; cold reopen preserves the new chain.
This tests the software ordering and actual mapped-file fault hooks, not
hardware power-loss behavior.

## Model and runtime checks

The [relocation-packing model](../../tests/transaction_gc_tla/relocation_packing/README.md)
records **32 expected outcomes**: 11 positive searches with exhausted queues,
seven counterexamples to unsafe alternatives, and 14 witnesses, including two
exact-cost comparisons. In particular, accepting a dirty visible count without
stabilization permits a lost committed fact after replay, retirement and crash.
The chosen protocol requires stabilization first.

The finite model has four objects, groups of one or two, two source chunks,
physical-scope changes, and configurations with up to two power crashes. It
permits at most one total in-process append-error/lost-ack/partial-install event;
focused boundary searches separate those event kinds. Safety runs erase only
observational cost counters. Historical terminated searches remain marked
NONPASS and do not contribute to the current totals. This is not an unbounded
failure proof or a machine-checked refinement of Rust.

Full library results at the final runtime source window:

| Feature set | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| Default | 2,012 | 0 | 16 |
| `transaction-mvcc` | 2,162 | 0 | 18 |

Focused coverage includes whole-group codec rejection, native publish/readback
faults, lost acknowledgment, partial alias installation followed by whole-group
replay, end/reuse/scope drains, two physical regions, old-source retention,
retirement and cold latest-value recovery. Existing process-exit, scheduling,
identity and lifetime regressions also run in the full suites. Ignored
measurement cases were invoked separately for the trials below.

## Matched observations

All trials use fresh ext4 mapped files, the same four intervening application
commits, complete head/tail/alias assertions and inventory transitions
N → N+1 → N. The copy observer is enabled; allocation profiling and CPU sampling
are disabled. Both implementations use the same configured work/byte slices.
The observer confirms that raw allocation, copy and finish counts and their
successful write/flush/fence requests are identical before and after grouping.

| Objects | Publication records, before → after | Publication seconds | Exclusive API seconds | All GC API seconds |
| --- | ---: | ---: | ---: | ---: |
| 128 | 129 → 1 | 0.362 → 0.013 | 0.868 → 0.507 | 1.305 → 0.941 |
| 1,024 | 1,025 → 5 | 2.754 → 0.037 | 5.857 → 3.103 | 9.417 → 6.652 |
| 8,192 | 8,193 → 35 | 20.759 → 0.206 | 45.137 → 24.465 | 75.223 → 55.046 |

At 8,192 objects, total successful GC-call data fences fall **51,664 → 27,190**.
The 24,474 saved fences equal three times the 8,158 eliminated publications.
Requested write bytes fall **27,011,530 → 26,032,570**, exactly 120 bytes per
eliminated record in these actual extents: wrapper, LP, data-tail header and
visible-count header. These are application primitive requests, not device
traffic or SSD write amplification. Allocator costs can differ with geometry.

The copy observer attributes about 6.973 s to copying, 6.642 s to raw finishing,
1.592 s to allocation and 0.206 s to publication after grouping. Readback and
source validation together account for about 0.175 s. Those scopes overlap the
higher-level phase timers and must not be added to them. The measurements do
not justify weakening validation or removing raw-copy fences.

The largest single exclusive GC API call was **2.991 s before / 3.025 s after**.
Exclusive sums span multiple maintenance calls and exclude host gaps; they are
not one continuous pause or isolated F latency. Timings include active observer
overhead, with primitive I/O snapshots outside the primitive timers. These are
individual debug-build observations with potentially warm OS caches, not a
latency distribution, release throughput, hard resource bound or TB-scale test.

## Evidence and next work

The [runtime ledger](gc-evidence/2026-11-09-relocation-packing/runs.json) contains
all 16 invocations, including failed development runs, four complete measurement
invocations, exact commands and compiled-source bindings. The final MVCC suite
and both grouped measurement invocations use the same recorded test binary;
all 426 Wasmtime lib-test depfile inputs match the final runtime source window.
The default suite independently binds 417 inputs. These are source-window
bindings, not a hermetic rebuild proof for all workspace dependencies.

The final allocation-order diagnostic expected a failed discovery before native
allocator repair. None of its selected 24 write-fault cases reproduced that
condition, so its reachability assertion failed. That unaccepted temporary probe
was removed, the previously qualified Rust bytes restored exactly, and no
production ordering change made. Its [qualification](gc-evidence/2026-11-09-relocation-packing/allocation-order-diagnostic.json)
and raw log remain in the ledger, excluded from final pass totals. Earlier
compile/fixture failures are also retained rather than counted as passes.

The [index](gc-evidence/2026-11-09-relocation-packing/index.json), compressed raw
logs/measurement ledgers, comparison, auditors and audit negative controls permit
checking the reported values. The model directory separately preserves original
TLC inputs, raw results and historical nonpasses with hashes.

Remaining meeting work is broader retained-history/recovery workload coverage,
exact obsolete/staged/replayed-work counters and eventual explanation of the
stable protocol. The [continuous checklist](2026-11-02-persistent-gc-next-phase-plan.md)
keeps those open. Copying and finishing now dominate the measured primitive
costs; any proposal to change their persistence boundaries needs a separate
model and crash/replay qualification. No further boundary change is made here.

The next [recovery/history qualification](2026-11-09-gc-recovery-history-results.md)
now records broader interrupted interleaving, selected metadata/history byte
accounting, within-open GC read observations and eventual physical reuse. Its
instrumentation and workload settings are separate from these copy-path trials.
