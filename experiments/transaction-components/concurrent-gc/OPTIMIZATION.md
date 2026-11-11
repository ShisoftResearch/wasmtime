# ParallelSnapshot optimization ledger

The starting collector is `55385dd8b2`. Each iteration uses the same Store
interface, admission rules, addressing and visibility combinations, feature
flags, and durable formats.

## Measurement protocol

The ignored native test `parallel_gc_optimization_baseline` measures three
fresh ext4/NVMe stores per workload and addressing mode in the debug test
profile. The alias workload has 32,768 edges mostly to the same object.
The distinct workload adds 1,024 children with edges back to a common root.
Each trial commits eight scalar updates while transactions are admitted.
The collection budget is one host slice and 128 work units per call.

The initial interval is from the first GC call until the first report that
admits transactions. The final interval starts at entry to the first
post-marking GC call that returns with admission closed and ends when
completion reopens it. The intervals include time between back-to-back
host calls. They estimate blocking in this harness. An application that
delays polling may wait longer. Phase counters group calls by the phase at
entry, with the first transition into closing charged to sealing. Mapped
read counts are file-mapping requests. Closing and reclamation run after
workers join, so their counts exclude background marker reads.

Run each addressing profile serially with `TMPDIR` pointing to the
filesystem being measured.

```sh
cargo test -p wasmtime --features transaction-gc-parallel --lib -- \
  parallel_gc_optimization_baseline --ignored --nocapture --test-threads=1
cargo test -p wasmtime --features transaction-gc-parallel,transaction-address-offset --lib -- \
  parallel_gc_optimization_baseline --ignored --nocapture --test-threads=1
```

## Step 0 · Full admission baseline

| Addressing | Workload | Initial pause (ms) | Final pause (ms) | Seal reads | Reclaim reads |
| --- | --- | ---: | ---: | ---: | ---: |
| table | alias | 17.5 | 342.4 | 5,749 | 57,058 |
| table | distinct | 55.8 | 3303.2 | 161,722 | 399,971 |
| offset | alias | 17.9 | 105.5 | 7,054 | 56,700 |
| offset | distinct | 59.1 | 1841.3 | 381,083 | 955,590 |

Values are medians of three trials. The baseline was rerun after correcting
the end timestamp to exclude the first post-reopen guest read. The distinct
workload exposes the cost
of repeatedly reading the same durable mark leaves during exclusive
maintenance. The alias workload controls for changes when liveness is small.
[Raw baseline measurements](optimization-baseline.json)

## Step 1 · Reuse mark leaves during final gathering

The ordered live cursor reuses one validated leaf within an exclusive host slice. It still walks the radix tree when crossing to a new key. On the distinct object-table workload, seal reads fell by 66%. Reclamation reads stayed identical.

| Addressing | Workload | Final pause (ms) | Seal work (ms) | Reclaim work (ms) | Seal reads | Reclaim reads | Seal calls |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| table | alias | 350.2 | 15.9 | 334.5 | 5,329 | 57,058 | 21 |
| table | distinct | 3187.0 | 66.7 | 3113.8 | 54,622 | 399,971 | 1,061 |
| offset | alias | 112.0 | 20.7 | 91.2 | 6,634 | 56,700 | 21 |
| offset | distinct | 1591.9 | 422.5 | 1168.3 | 273,983 | 955,590 | 1,069 |

[Raw step1 measurements](optimization-step1.json)

## Step 2 · Reuse mark leaves for membership checks

Resident cleanup and the whole-dead and mixed-chunk checks borrow the same slice-local reader. Reclamation reads fell by 153,690 on both distinct workloads. Closing reads stayed identical to Step 1.

| Addressing | Workload | Final pause (ms) | Seal work (ms) | Reclaim work (ms) | Seal reads | Reclaim reads | Seal calls |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| table | alias | 328.3 | 14.8 | 313.2 | 5,329 | 55,663 | 21 |
| table | distinct | 2605.4 | 61.0 | 2539.4 | 54,622 | 246,281 | 1,061 |
| offset | alias | 98.5 | 19.5 | 79.3 | 6,634 | 54,465 | 21 |
| offset | distinct | 1181.9 | 422.4 | 746.5 | 273,983 | 801,900 | 1,069 |

[Raw step2 measurements](optimization-step2.json)

## Step 3 · Trial of batching F source reconciliation

This trial grouped records by a validated size hint and kept large or unknown-size records in single-record calls. It reduced seal calls sharply, but the total final pause stayed near Step 2 across both distinct workloads. The production path keeps single-record reconciliation. The trial commit preserves the implementation and measurements for follow-up.

| Addressing | Workload | Final pause (ms) | Seal work (ms) | Reclaim work (ms) | Seal reads | Reclaim reads | Seal calls |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| table | alias | 342.0 | 15.3 | 327.3 | 5,329 | 55,663 | 19 |
| table | distinct | 2643.9 | 49.8 | 2589.8 | 54,622 | 246,281 | 59 |
| offset | alias | 101.6 | 20.2 | 82.5 | 6,634 | 54,465 | 19 |
| offset | distinct | 1183.2 | 430.1 | 751.7 | 273,983 | 801,900 | 67 |

[Raw step3 measurements](optimization-step3.json)

## Step 4 · Trial of batching read-only control preparation

ParallelSnapshot grouped up to sixteen transitions within one read-only validation, readback, or inventory-check phase. Allocation, copying, fencing, and publication still used separate steps. This lowered the number of reclaim calls, but it did not consistently lower the end-to-end final pause. The production path keeps one preparation transition per step.

| Addressing | Workload | Final pause (ms) | Seal work (ms) | Reclaim work (ms) | Seal reads | Reclaim reads | Seal calls |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| table | alias | 335.5 | 14.6 | 320.0 | 5,329 | 55,667 | 21 |
| table | distinct | 2644.9 | 63.3 | 2576.7 | 54,622 | 243,261 | 1,061 |
| offset | alias | 107.3 | 20.1 | 84.7 | 6,634 | 54,464 | 21 |
| offset | distinct | 1132.3 | 422.0 | 718.4 | 273,983 | 799,908 | 1,069 |

[Raw step4 measurements](optimization-step4.json)

## Retained result and next interface experiment

The production path keeps Steps 1 and 2. On the distinct workload the
measured final pause went from 3,303 ms to 2,605 ms with the object table,
and from 1,841 ms to 1,182 ms with in-place offsets. The alias workload
showed smaller gains. Seal and reclaim reads provide a deterministic check
alongside timing, which varies across runs.

The next design moves read-only preparation across admitted transactions.
A disposable plan would bind its immutable cut to the store incarnation,
accepted publication frontier, and control authority. The shared
coordinator would validate all three and recheck current runtime roots under
exclusive admission before installing anything. RetainedGraph can prepare and apply in one exclusive
interval. ParallelSnapshot can prepare earlier and discard a stale plan.
The abstract model passed. Native snapshot construction, source pinning,
and measurement of stale-plan frequency remain integration work.
[Prepared-maintenance design and model](prepared-maintenance/README.md)

The cache and reconciliation trials used Astra's model before runtime
changes. The final archive records 37 expected results across safety,
fault, and execution-witness checks.
[Cache and reconciliation evidence](optimization-model/RESULTS.md)

The control-preparation trial matched all 40 TLC expectations, including
copy publication, a lost acknowledgment, and a partially installed copy
batch. [Control-batch evidence](optimization-model/control-batch/RESULTS.md)

| Step | Measured revision | Outcome |
| --- | --- | --- |
| Corrected baseline | `315d0fa03f` | Full blocking intervals recorded |
| Gather cache | `de667aef4d` | Kept |
| Membership cache | `49e122040c` | Kept |
| F reconciliation batch | `126ee989d0` | Trial reverted in `c1b4fc73e6` |
| Control preparation batch | `bcd2c28625` | Trial reverted in `d5c546a266` |

## Compatibility verification

| Profile | Selected tests passed |
| --- | ---: |
| Retained only, object table | 25 |
| Retained, moving offsets | 35 |
| Retained, moving offsets with MVCC | 27 |
| Both collectors, object table | 28 |
| Both collectors, object table with MVCC | 28 |
| Both collectors, in-place offsets | 28 |
| Both collectors, in-place offsets with MVCC | 28 |
| Parallel-only build | 5 |


The paged storage suite separately passed 27 tests. Production checks passed
for a transactional build without a persistent collector and a parallel-only
direct-offset build. The retained changes use the existing public interface,
manifest and mark formats, admission rules, and feature combinations.

## Step 5 · Fresh comparison baseline

The retained Step 2 code was remeasured on the same ext4 fixtures before testing the completed-E handoff.

| Addressing | Workload | Final pause (ms) | Seal work (ms) | Reclaim work (ms) | Seal reads | Reclaim reads | Seal calls |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| table | alias | 336.5 | 15.1 | 321.6 | 5,329 | 55,663 | 21 |
| table | distinct | 2675.4 | 68.6 | 2602.7 | 54,622 | 246,281 | 1,061 |
| offset | alias | 105.2 | 20.8 | 83.4 | 6,634 | 54,465 | 21 |
| offset | distinct | 1191.9 | 438.4 | 749.9 | 273,983 | 801,900 | 1,069 |

[Raw step5baseline measurements](optimization-step5baseline.json)

## Step 5 · Hand off the acknowledged E live set

ParallelSnapshot imports through an ordered cursor and hands the joined set to F closing only when its full manifest reference matches the acknowledged completed E. Both collectors walk the ordered union of E and the current F delta, keeping them separate through root checks. This removes nine seal calls and 1,052 reads on each distinct workload. The worker set stays allocated through import and moves into closing without a second copy. Stale and recovered plans use the durable-reader path. [Model and evidence](prepared-maintenance/native-plan/README.md)

| Addressing | Workload | Final pause (ms) | Seal work (ms) | Reclaim work (ms) | Seal reads | Reclaim reads | Seal calls |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| table | alias | 339.5 | 15.0 | 324.1 | 5,125 | 55,663 | 20 |
| table | distinct | 2647.9 | 60.4 | 2582.4 | 53,570 | 246,281 | 1,052 |
| offset | alias | 100.1 | 19.5 | 80.8 | 6,430 | 54,465 | 20 |
| offset | distinct | 1130.9 | 419.1 | 705.4 | 272,931 | 801,900 | 1,060 |

[Raw step5 measurements](optimization-step5.json)

## Step 6 · Reuse the first scan for a fresh E capture

Both collectors now prepare the fresh retained graph from the scan that checks
for a resumable manifest. The coordinator consumes that owned data within the
same exclusive interval. It preserves the recovery scan when resuming a cycle
and the independent scan for provisional GC epochs. Astra ran the finite TLA+
model before the runtime edit. All 23 expected outcomes matched, including
the pending-reset and error ordering. [Model and evidence](prepared-maintenance/capture-scan/README.md)

The table compares medians against Step 5 with the same benchmark fixtures.
Each profile issued fewer mapped reads during capture. On the distinct
workload, the initial pause fell by about 15 ms for the object table and
about 13 ms for in-place offsets. The offset alias workload showed similar
initial pauses. Final-pause timings varied in both directions. Sealing and
reclamation had identical call and read counts in all twelve paired trials.

| Addressing | Workload | Initial pause (ms) | Capture reads | Final pause (ms) |
| --- | --- | ---: | ---: | ---: |
| table | alias | 17.4 → 15.4 | 13,965 → 12,785 | 339.5 → 338.0 |
| table | distinct | 58.6 → 43.6 | 65,141 → 50,653 | 2647.9 → 2619.5 |
| offset | alias | 17.6 → 17.3 | 14,080 → 12,891 | 100.1 → 100.7 |
| offset | distinct | 60.8 → 47.9 | 65,256 → 50,759 | 1130.9 → 1178.2 |

[Raw Step 6 measurements](optimization-step6.json)

### Step 6 native verification

The object-table build with both collectors also ran the full
`durable_gc_public` filter, including large-root and mixed-chunk recovery.
The other profiles ran selected admission, scheduler, component, epoch,
prepublication, repeated-crash, and direct-addressing tests. Ignored entries
include subprocess helpers and benchmarks.

| Profile | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| Both collectors, object table | 49 | 0 | 5 |
| Both collectors, object table with MVCC | 32 | 0 | 4 |
| Both collectors, in-place offsets | 34 | 0 | 4 |
| Both collectors, in-place offsets with MVCC | 34 | 0 | 4 |
| RetainedGraph only, object table | 28 | 0 | 2 |
| RetainedGraph only, moving offsets | 40 | 0 | 5 |
| RetainedGraph only, moving offsets with MVCC | 40 | 0 | 5 |
| ParallelSnapshot only, object table | 27 | 5 | 3 |
| ParallelSnapshot only, in-place offsets | 28 | 6 | 4 |

Every top-level failure in the two ParallelSnapshot-only profiles also
failed at the pre-optimization commit `c94e3f8005`. Five scheduler tests in each
profile assumed synchronous progress or observed no checkpoint in the
expected phase. The offset profile also failed its direct crash test when
a collection exhausted its poll budget. One additional direct-offset test
exhausted its poll budget on the baseline and passed in the optimized run.
The exact-manifest handoff tests and the parallel partial-import and
repeated-crash recovery tests passed in both profiles.

## Step 7 · Attribute the final pause

The benchmark now collects the existing runtime phase timings and test-only
copy primitive counters. The table reports medians across three runs on the
same fixtures as Step 6. Phase times measure work inside the named runtime
operations. The full pause also includes admission, scheduling, and time
between calls. Fences are successful allocator, copy, and finish requests.

| Addressing | Workload | Final pause (ms) | F closing (ms) | Control preparation (ms) | Finalization (ms) | Control retirement (ms) | Copy-related fences |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| table | alias | 331.3 | 9.6 | 203.8 | 49.3 | 23.6 | 174 |
| table | distinct | 2670.2 | 45.1 | 2143.1 | 154.8 | 81.5 | 3,090 |
| offset | alias | 100.6 | 15.1 | 3.2 | 43.2 | 28.1 | 0 |
| offset | distinct | 1139.7 | 397.8 | 108.7 | 392.8 | 155.3 | 0 |

[Raw phase measurements](optimization-step7baseline.json)

## Step 8 · Remove the redundant Linux copy-increment fence

Linux file-backed copies keep the successful synchronous range flush for
each increment. The kernel completes that shared file range with
`vfs_fsync_range`. The allocator and finish barriers still run. The DAX
path fences each increment on the thread that issued the cache-line
flush. Astra checked the file and DAX paths, cross-thread handoff, and
failure cases before the runtime edit.
[Linux implementation](https://raw.githubusercontent.com/torvalds/linux/master/mm/msync.c)
[Model and evidence](exclusive-copy-fences/README.md)

In an auxiliary traced baseline, `msync` accounted for 9.12 s of aggregate
syscall wall time and `fdatasync` for 3.15 s across all six object-table
trials, including application transactions. The untraced timings below
show a reduction in copy time on both table workloads. End-to-end timing
varied, including in the in-place-offset control profiles. The deterministic
change is the eliminated fence count.

| Addressing | Workload | Final pause (ms) | Copy primitive time (ms) | Copy primitive fences |
| --- | --- | ---: | ---: | ---: |
| table | alias | 331.3 → 319.2 | 185.1 → 163.9 | 164 → 0 |
| table | distinct | 2670.2 → 2693.1 | 907.5 → 846.0 | 1,033 → 0 |
| offset | alias | 100.6 → 116.3 | 0.0 → 0.0 | 0 → 0 |
| offset | distinct | 1139.7 → 1280.2 | 0.0 → 0.0 | 0 → 0 |

[Raw Step 8 measurements](optimization-step8.json)

Both addressing profiles passed all seven focused GC and recovery tests.
The file-backed object-table suite passed 25 copy and recovery tests,
including failures before and after the copy flush, a partial large copy,
an uncertain group install, and source retirement followed by reopen.

## Step 9 · Verify the reserved seal in one semantic readback

The control reservation compares its exact LP and full envelope against the
seal retained by the semantic readback. This removes the preliminary
publisher inventory and attempt scan. The semantic reader still validates
all mapped inventories. The coordinator still checks the current append
receipt or requires stabilization after an uncertain acknowledgement.
Astra matched all 28 TLC expectations before editing Rust.
[Model and evidence](exclusive-finalization-model/README.md)

Every trial issued fewer reclaim reads. The two distinct workloads spent
less time in control finalization. Full-pause timings varied.
A malformed store can surface a different error first because semantic
validation runs before the reserved-seal comparison.

| Addressing | Workload | Final pause (ms) | Control finalization (ms) | Reclaim reads |
| --- | --- | ---: | ---: | ---: |
| table | alias | 319.2 → 347.3 | 52.4 → 58.6 | 55,663 → 54,496 |
| table | distinct | 2693.1 → 2946.2 | 172.0 → 162.0 | 246,281 → 245,092 |
| offset | alias | 116.3 → 132.3 | 50.4 → 53.9 | 54,465 → 53,289 |
| offset | distinct | 1280.2 → 1234.1 | 428.9 → 410.9 | 801,900 → 800,726 |

[Raw Step 9 measurements](optimization-step9.json)

Both addressing profiles passed seven focused GC tests. Sixteen additional
offset tests covered exact readback, lost acknowledgements, rejected
receipts, retirement, interleaving, and repeated crash recovery.

## Step 10 · Pack small object-table copies into one raw reservation

Control preparation buffers at most 32 validated small records and 4 KiB
of bytes in one storage scope. One raw reservation covers their contiguous
destination range. Writes and per-record readback honor the current slice
byte budget, including a budget reduction during an active copy. The
aggregate tail becomes durable after every record passes readback. Each
certificate then enters the existing group publisher. The coordinator drains
an existing certificate group first if the complete aggregate would exceed
its capacity or differ in scope. The original ranged path handles larger
records and mixed-chunk evacuation. Offset builds compile their existing
in-place path.

The aggregate close rechecks the fixed metadata of up to 32 proofs under
preparation exclusion. This is separate from the payload work budget. Scope
routing and storage incarnation checks bind the shared native reservation
to one region. Astra matched all 38 TLC expectations before the Rust edit.
[Model and evidence](exclusive-small-copy-batch/README.md)

| Object-table workload | Final pause (ms) | Control preparation (ms) | Raw allocations | Raw writes | Raw finishes |
| --- | ---: | ---: | ---: | ---: | ---: |
| alias | 347.3 → 312.4 | 197.1 → 185.2 | 4 → 4 | 164 → 164 | 4 → 4 |
| distinct | 2946.2 → 678.9 | 2405.2 → 216.8 | 1,028 → 34 | 1,033 → 39 | 1,028 → 34 |

Seven focused tests passed. Eighteen additional tests covered aggregate
readback corruption, a reduced byte budget, mixed and ordinary control-copy
replay, source revalidation, capacity refusal, and two-region recovery.
The aggregate corruption test preserves the original objects through refresh,
retry and reopen.

[Raw Step 10 measurements](optimization-step10.json)

## Step 11 · Flush large Linux copies in 32 KiB windows

Large raw reservations buffer dirty bytes in the existing shared mapping.
They synchronize one 32 KiB prefix window as it fills. Finish synchronizes
the remaining suffix before changing the durable tail. The write step still
copies at most 4 KiB of object data. A step can request a 32 KiB
synchronization when it crosses the window boundary, and Linux may round
the range to page boundaries. The DAX and small-record paths use their
existing synchronization. Astra matched all 36 TLC expectations before
the runtime edit. [Model and evidence](exclusive-large-copy-window/README.md)

| Object-table workload | Final pause (ms) | Control preparation (ms) | Copy and finish flush requests |
| --- | ---: | ---: | ---: |
| alias | 312.4 → 184.5 | 185.2 → 54.2 | 168 → 28 |
| distinct | 678.9 → 697.1 | 216.8 → 217.9 | 73 → 73 |

Seven focused tests and 16 additional copy and recovery tests passed.
The native window tests inject errors before and after the full-window
and final-suffix flushes. In each case the old tail remains visible, and
a fresh reservation can reuse the range after refresh.

[Raw Step 11 measurements](optimization-step11.json)

## Step 12 · Reuse the selected inventory during retirement preparation

The synchronous preparation borrows the complete physical inventory already
authenticated by its selected control bundle. It keeps fresh scope and log
checks, uncovered dependency protection, resident-source protection, and
every later per-poll semantic validation. Astra matched 56 expected TLC
outcomes before the runtime edit. Seven specifically cover the write-free
same-call inventory substitution.
[Adapter and evidence](exclusive-retirement-authority-model/SAME-CALL-INVENTORY.md)

Mapped reads decreased in all trials. Timings varied, so this step is kept
for the removed duplicate metadata traversal.

| Addressing | Workload | Final pause (ms) | Reclaim reads |
| --- | --- | ---: | ---: |
| table | alias | 178.3 → 180.7 | 54,504 → 53,383 |
| table | distinct | 661.2 → 669.7 | 226,470 → 225,352 |
| offset | alias | 99.7 → 103.9 | 53,289 → 52,159 |
| offset | distinct | 1124.4 → 1166.2 | 800,726 → 799,623 |

Both profiles passed seven focused GC and recovery tests.

[Raw Step 12 measurements](optimization-step12.json)

## Prepared materialization and retirement decisions

Astra checked a sealed-source E receipt with 54 expected TLC outcomes. The
candidate would reuse complete materialization evidence after exact fresh-F
matching. Its current design excludes writable tails. The benchmark now
separately times F materialization, shared-directory reconciliation, and heap
installation. On the distinct workload, materialization costs about 9 ms for
both addressing modes, far below the full F closing interval. The runtime
receipt remains an unimplemented design experiment.
[Receipt design and evidence](prepared-maintenance/trace-preparation/README.md)

Cross-poll retirement reuse remains a conditional design. The current
preparation capability lets its bound primary perform generic native writes.
Reusing a cached proof across those calls requires an enforced retirement-only
capability. The implementation keeps the full per-poll validation.
[Retirement model and decision](exclusive-retirement-authority-model/README.md)

[Raw reconciliation profile](optimization-reconciliation-profile.json)

## Step 13 · Profile current-F capture

Test-only subphase timers split the synchronous capture from per-object
reconciliation. On the distinct in-place-offset workload, medians were
104 ms for recovery before the callback, 29 ms for the current inventory,
and 41 ms for retained-cut capture. Materialization took 9.4 ms, directory
reconciliation 1.6 ms, and heap installation 3.1 ms. The remaining closing
work includes roots, the mark union, and F metadata publication.

This directs the next model toward deriving the exact suffix boundary during
the existing recovery pass. The general retained-cut validator must still
replay saved boundaries during recovery.

The final file-backed storage suite passed 50 tests on ext4, including raw
copy ownership, ranged readback, partial-copy recovery, control-copy capture,
uncertain finish, and exact seal readback. A production build without a
persistent collector also passed `cargo check`.

[Raw F capture profile](optimization-f-capture-profile.json)

## Step 14 · Derive F suffix boundaries during existing recovery

The already-running nonobject metadata cursor now observes every committed
transaction's exact exclusive end position, including object-only commits.
The regional observations carry incarnation, region, and selected baseline
identity and digest. Empty suffixes are explicit. Conflicting regional
observations disable reuse. The callback consumes an observation only during
fresh F capture, with normal authority, physical inventory and plan checks.
Missing observations replay their stream, including real data-only streams.
Saved-cut validation still proves the saved boundary by replay.

This removes a repeated suffix traversal rather than introducing a new
worker receipt pool. The producer adds one regional/stream metadata map
to the existing recovery result. The design matched 53 TLC outcomes before
the runtime edit. Repeated commits, regional-merge behavior and additional
faults expanded the verified evidence to 67 outcomes. Astra then reviewed the
native implementation. [Design, derivation and evidence](prepared-maintenance/same-call-suffix/README.md)

The table profile compares Step 12. The offset profile compares the more
detailed F capture run recorded in Step 13.

| Addressing | Workload | Final pause (ms) | F cut capture (ms) | Seal reads |
| --- | --- | ---: | ---: | ---: |
| table | alias | 180.7 → 185.2 | — | 5,125 → 4,978 |
| table | distinct | 669.7 → 676.9 | — | 53,570 → 45,231 |
| offset | alias | 182.3 → 105.3 | 2.34 → 1.12 | 6,430 → 5,899 |
| offset | distinct | 1156.1 → 1117.8 | 41.31 → 1.16 | 272,931 → 198,672 |

Fresh-cut native checks compare the optimized and replay-derived cuts across
multiple commits, pending tails, data-only streams, merged regions, carried
baselines, and newly born streams. A conflicting-regional-observation test
preserves ordinary recovery facts while disabling reuse.

The final storage run caught a fixture error in that conflict test. Its raw
root word 42 decodes to object ID 41 under the nullable table encoding. The
fixture now encodes its named object ID as `id + 1` and checks both the latest
version and object ID. The conflict assertion already passed. The complete
76-test storage and recovery selection passed after the correction.

[Raw Step 14 measurements](optimization-step14.json)

## Code cleanup

Small-copy eligibility now follows the existing 4 KiB copy bound. The separate
1 KiB heuristic lacked a correctness requirement and was removed. The owned
batch becomes consumed after success or failure, with a fresh owner required
for retry. The implementation has one raw-reservation path, one group publisher,
and the existing general replay validator. The rejected worker-receipt and
cross-poll-retirement variants live in the research evidence.

## Step 15 · Qualify asynchronous completion and crash observation

The parallel-only matrix exposed tests that expected completion after one
bounded host call or a fixed number of polls. Parallel marking can still be
running at either point. The automatic crash observer also rejected the
parallel collector's genuine completed-E checkpoint at the `seal` phase.
Astra modeled completion, returned roots, pressure, pins, nested calls and
durable checkpoint observation before the test edits. All 42 expected TLC
outcomes matched, including counterexamples for premature completion and the
old crash observer. [Diagnosis, model and implementation](collector-aware-test-waits/README.md)

Two shared test helpers now wait for each test's semantic boundary, retain
bounded collection calls, yield on pending zero-slice work, and fail with
diagnostics after 60 seconds. Returned references remain rooted across
completed cycles. Pressure still refuses guest entry. Pinned physical sources
remain protected until release. Crash targets require the exact epoch,
committed manifest, page readback and unfinished cycle. Direct-offset crash
tests preserve all first/reused before/after-seal predicates.

### Final native verification

The matrix uses filtered transactional GC tests, four test threads, locked
offline dependencies and fresh ext4/NVMe temporary stores. Existing ignored
benchmarks and subprocess entry points keep their annotations. Parent crash
tests explicitly launch their children.

| Build profile | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| Both collectors, table | 47 | 0 | 4 |
| Both collectors, offsets | 46 | 0 | 4 |
| Both collectors, table, MVCC | 47 | 0 | 4 |
| Both collectors, offsets, MVCC | 46 | 0 | 4 |
| Retained, table | 43 | 0 | 2 |
| Retained, moving offsets | 52 | 0 | 5 |
| Retained, moving offsets, MVCC | 52 | 0 | 5 |
| Parallel-only, table | 47 | 0 | 3 |
| Parallel-only, offsets | 46 | 0 | 4 |

These are 426 passing test executions across nine builds. A further 76-test
storage and recovery selection passed after correcting the root fixture
described in Step 14. It covers full raw-copy, small-batch, control-capture,
retained-cut and nonobject-metadata test families. Production `cargo check`
passed with both collectors plus offsets/MVCC, parallel-only offsets, and
transactions without a persistent collector. Formatting and diff checks
passed. [Exact commands, source hashes and compressed logs](optimization-verification/RESULTS.json)

## Research conclusion for this optimization pass

The strongest measured implementation retains the existing shared component
contracts. The trace closes over the captured E graph and fresh F graph, then
publishes durable liveness before reclaiming authorized storage. The retained
collector and parallel collector share the validated publication and
reclamation machinery.

| Debug benchmark | Initial final pause (ms) | Current final pause (ms) |
| --- | ---: | ---: |
| Table, alias | 342.4 | 185.2 |
| Table, distinct | 3303.2 | 676.9 |
| Offsets, alias | 105.5 | 105.3 |
| Offsets, distinct | 1841.3 | 1117.8 |

These are three-trial medians on one ext4/NVMe host. The distinct table result
is about 4.9 times faster than the initial measured collector. Deterministic
reductions in reads, reservations and synchronization requests support the
timing results. The offset alias workload shows essentially unchanged timing.
The Step 13 offset-alias sample was higher than the surrounding trials while
builds were active. That sample provides subphase attribution and is excluded
from the end-to-end speedup comparison.

Each retained optimization follows a measured source of repeated work. Cached
mark leaves and completed-E handoff remove durable mark rereads. Semantic
readback, same-call inventory borrowing and fresh suffix observations remove
duplicate scans under their exact authority. Small-copy reservations and
Linux range windows reduce durable synchronization requests. The model suite
checks invalid authority, stale evidence, damaged copies and interrupted
publication before the corresponding runtime changes.

Read-only control-transition batching was measured and removed because it
failed to improve end-to-end pauses consistently. The sealed-source worker
receipt remains a modeled experiment because F materialization accounts for
about 9 ms in the distinct fixture. Cross-poll retirement caching requires
an enforced mutation restriction before its evidence can remain valid.
Those outcomes explain the current stopping point.

Finalization still holds exclusive transaction admission. Parallel offsets
currently reclaim in place. Moving offsets use the retained collector's
separately selected strategy. Small-batch close can validate up to 32 proof
descriptors synchronously, and a large-copy step can synchronize a 32 KiB
window. The measurements establish neither a hard maximum pause nor physical
power-loss behavior. Process-exit recovery, injected I/O failures and finite
TLA+ models provide the recorded correctness evidence.

## Step 16 · Model transactions during finalization

The next feasibility question concerns removing the cycle-wide admission
closure. Astra audited the native admission, F reconciliation, root traversal,
commit binding, control capture, source leases and relocation paths. The
proposed protocol fixes the checkpoint and physical retirement candidates,
protects later publication dependencies, orders durable decisions with commits,
and delays reuse until readers release their sources.

The finite protocol model checks table relocation and offsets with in-place
survivors. After the initial 17-case review, reader acquisition was extended
to the old retirement candidate and three explicit offset negative controls
were added. All 20 expected TLC outcomes matched. The safe configurations
exhausted 856 table states and 125 offset states. Witnesses reach application
commit during closing, recovered completion, retirement, and a pinned old table
source while its replacement is installed. Negative controls identify missing
protection, premature reuse, unsafe publication and loss of recovery suffixes.

This establishes a scoped design direction under explicit native refinement
obligations. Implementation needs immutable F state separated from current
state, complete root coverage, suffix preservation across authority changes,
reader/retirement interlocks, and snapshot retention for MVCC. One Store can
first alternate transactions and finalization increments. Simultaneous Store
execution also requires registration of roots and workspaces across Stores.
Concurrent moving offsets need a further forwarding or safe-point protocol.
Native latency and general progress remain to be established.
[Protocol, source analysis and model evidence](concurrent-finalization/README.md)

## Step 17 · Extend admitted preparation for both collectors

The [pause-reduction record](pause-reduction/README.md) applies to both
RetainedGraph and ParallelSnapshot. Root inventories are reused under owned
capture/trace or fenced closing state. A fresh E uses the current inventory
from the same exclusive recovery callback; a recovered saved E retains its
historical reconstruction. Bounded E-only MVCC admission retains the barrier
without repeatedly rebasing the current object state.

Private F preparation now stages source winners and layouts while transactions
can run between calls. A checked observation of publication attempts, runtime
identity and exact control authority authenticates handoff. Stale work retries;
after two stale attempts the coordinator prepares exclusively. Handoff takes
fresh roots and keeps admission closed through installation, sealing and native
maintenance. Read-only single-version commits retain certification and terminal
admission while avoiding unnecessary publication binding. The revision observes
attempts conservatively: aborted or volatile-only attempts can still cause a
retry.

A further checked refinement removes root inventories and full MVCC rebases
from exactly one private Gather/Prepare step. Handoff, multi-slice/unbounded
calls, recovery and closed fallback keep full admission. This avoids replacing
one repeated per-object cost with another in the new preparation phase.

Automatic pressure probes use bounded rolling metadata batches, with current-
batch initial headroom and pressured-refresh rules. Normal clear-pressure
observations continue across GC ticks. Both collectors and addressing policies
now request interleaved tracing by default through automatic scheduling.
Volatile GC borrows volatile payloads and sweeps dead records without copying
survivors. It keeps reusable capacity when nonempty, so fragmentation and
retained backing are explicit tradeoffs.

The new finite suites matched **114 expected outcomes** across safe cases,
negative controls and execution witnesses. They were checked before the
corresponding semantic edits, with independent design/source review. Exact
sources, commands, assumptions and raw evidence are indexed in
[pause-reduction/model-index.json](pause-reduction/model-index.json).

These changes do not implement the complete Step 16 publication protocol.
Native control preparation/publication/retirement still excludes application
writers. Optional moving-offset compaction, quiescent volatile mark/sweep,
scan-based recovery and individual durable I/O calls remain synchronous.

## Step 18 · Memoize successful root resolution and fail closed under GC admission

The schema-2 root-stress case exposed repeated physical resolution after the
three remaining fresh root inventories: about 111 ms in the largest retained
offset call, despite less than 0.4 ms spent enumerating slots. Unconditional
sort/dedup was rejected because optional lookup can fail before a later alias
succeeds. A call-local full-word set now skips only handles whose lookup and
canonical conversion already succeeded. It preserves input order and retries
failed optional lookups. The 12-case model includes failure-then-success,
truncation, changed identity, allocated aliases and distinct roots. Actual root
registrations and pointer-repair slots remain complete.

[Two-profile measurements](pause-reduction/measurements/alias-schema2-manifest.json)
completed 36 trials. The retained offset largest-call median fell from 111.07
to 6.87 ms; parallel offsets fell from 108.95 to 15.76 ms. Both collectors keep
three inventories. These are exploratory debug measurements with identical
alias fixtures, not a hard latency bound or a claim about mostly distinct roots.

The source audit also exposed the GC path's best-effort omission of errors from
mapped roots. Normalization now occurs inside actual GC admission. Physical
references use the existing GC source permit and propagate authentication errors
before collector advancement. This permits valid roots at closed F, where user
admission is unavailable, and prevents failed physical roots being mistaken for
nonobjects. Table/volatile/nonobject filtering remains unchanged. The separate
14-case model checks typed producers, real admission, failed source/canonical
conversion and absence of collector advancement after errors.

A native test initially required even a pre-capture error to block application
entry. The runtime deliberately creates no pending cycle in that case: nothing
has advanced or reclaimed, so the extra pause is unnecessary. Existing pending
cycles still latch closed. The refined test checks both cases, unchanged durable
proof, retry after removing an invalid root, and a host-only persistent root and
its child surviving closed handoff. No artificial fresh-error latch was added.
[Root-admission contract and refinement](pause-reduction/root-inventory/admission/README.md)


## Completed validation and remaining scope

The final native version is `494cc3ee4d`. The nine-profile matrix passed
**924 test executions, zero failures**; 147 expected TLA+ outcomes matched.
All 90 completed-schema2 benchmark trials and three production library checks
passed. Six alternative transaction policies contributed 30 additional passing
executions, and six generation-cell tests passed using the final table binary.
Exact stages, failed development assumptions, source hashes and measurements
are linked from the [completed record](pause-reduction/README.md).

After fail-closed GC-admitted root authentication, the completed offset
root-stress largest-call medians are 15.50 ms retained and 15.68 ms parallel,
versus 111.07/108.95 ms before alias memoization. Cycle medians are 80.76/78.24 ms,
versus about 318 ms. The earlier cache-only 6.87 ms sample is a separate
milestone, not the final timing to quote. All are three-trial debug observations.

Preparation admission and repeated-work reductions are implemented for both
collectors, table/offset addressing and MVCC/single-version builds. Native
control publication/reclamation, active-snapshot admission, full moving-offset
compaction, quiescent volatile marking/sweep and scan recovery remain sources
of delay. Even the small completed alias fixture retains closed windows around
47 ms for offsets and 84–89 ms for tables. Further concurrency requires the
Step 16 late-publication/suffix and reader/retirement protocol, rather than
opening an existing exclusion flag. No fully nonblocking or hard-latency claim
is made.
