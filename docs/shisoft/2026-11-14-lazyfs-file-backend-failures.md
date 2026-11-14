# File backend failure campaign using LazyFS

The real FileBacked transactional object store passed 80 recovery cases: 40
with object-table addressing and 40 with direct-offset addressing. Primitive
LazyFS qualification passed 13 cases. TLA+ checks passed both safe protocols
and found all four required counterexamples to unsafe protocols.

No production recovery bug was found in this campaign. The runtime change is
limited to an ignored integration fixture: an optional GO gate for external
fault installation and an assertion that the file backend actually reached its
file-backed cleanup path. Persistence and GC algorithms are unchanged.

## What ran

Base: `8b6aef9e6315cd143d4213f7606a211eab37a913`. Isolated branch:
`research/lazyfs-failures-2026-11-14`. The existing `transaction` checkout and
its unrelated dirty files were left alone.
The tested harness and fixture are committed as `9a919171a4`.

The tests use upstream LazyFS
[`3edad01aa936b81fed9bd64e47e725fc5ef6c977`](https://github.com/dsrhaslab/lazyfs/tree/3edad01aa936b81fed9bd64e47e725fc5ef6c977),
built without changes to its fault or persistence semantics. Dependencies and
executables are hash-checked. This is a real Linux FUSE mount, not a substitute
storage model. The current kernel's shared-mmap/MS_SYNC/fsync path is observed
in actual LazyFS callback traces.

Both Wasmtime builds use the retained persistent collector, lock-based
transactions and single-version visibility. The fixture uses the checked public
FileBacked storage configuration and real compiled Wasm with persistent roots.
It seeds a node with 41, allocates and disconnects garbage, updates the node to
42, and runs persistent GC. The acknowledged GC control reclaims three chunks
with offsets and five with the object table.

| Cases per addressing mode | Count | Required result |
| --- | ---: | --- |
| Controller crash after acknowledged seed, update or GC | 3 | Recover 41 after seed; 42 after update/GC |
| Dynamic crashes before/after write and fsync, for update and GC | 8 | Unacknowledged update: 41 or 42; GC: 42 |
| Selected early/middle/late fsync callbacks, before/after | 18 | Valid commit value; GC resumes |
| Selected early/middle writes, persist first or second half | 8 | Valid commit value; GC resumes |
| Successive crashes from the preceding GC crash image | 3 | Preserve 42 through repeated recovery |
| **Total** | **40** | **All passed in both modes** |

The update profiles contain 33 fsync callbacks for offsets and 29 for the
object table; GC profiles contain 86 and 135 respectively. These counts describe
this fixture, not a performance comparison. The selected ordinal is verified
against the actual fault-run trace. Static before/after numbering is adjusted
for LazyFS's implementation; the first before-fsync cut is covered dynamically.
Six injected cases in each addressing mode fire during storage opening before
the GO gate. Their callback counts include opening/recovery I/O; they are not
all cuts within the guest's update or explicit GC call.

Every injected crash requires the expected operation/timing and LazyFS's
own PID-specific kill log, followed by exit through SIGKILL. Torn-write cases
also require the successful persisted-fragment log to match the exact observed
write offset and length. Half-write boundaries are 512-byte aligned. The
primitive qualification independently verifies complete byte masks for both
halves of an 8192-byte write.

## Why the recovery oracle is credible

Before a controller cut, all workload threads are stopped. The actual LazyFS
daemon is killed and reaped before workload teardown. Then the workload is
killed and reaped, the dead FUSE mount is detached, and the raw backing image
is preserved and hashed. Recovery uses a new daemon, FUSE connection and
workload process. GC recovery must complete, then survive another fresh read.

The final workload log is read after reaping. Any acknowledged update requires
42; an unacknowledged update may recover 41 or 42. GC always preserves 42.
An unavailable fault, recovery error, hang, different value, or incomplete GC
is a failure. A live mapping or a completed cache-clear command is never used
as a recovery oracle.

The 13 primitive cases cover unsynced pwrite/mmap loss; fsync, fdatasync and
MS_SYNC survival; repeated/partial sync; completion-FIFO cache clear; an armed
before-fsync fault; the stale-mmap trap; a deliberately wrong-path fault that
remains untriggered; and both exact torn-write masks. The stale-mmap case reads
B through its old mapping after cache clear while raw backing and fresh recovery
read A, demonstrating why remounting is necessary.

The TLA+ models cover the external cut and fault-installation protocol, not
the whole collector or Linux. Safe cut ordering and serialized FIFO arming
pass. Reusing stale pages, clearing while writers remain live, treating workload
death as the sealing boundary, and releasing GO on the pre-installation VALID
message each produce the intended counterexample.

## Research iterations and excluded attempts

Harness-development failures were retained and excluded from the accepted
counts. They exposed several upstream interface details:

* The config argument parser rejects paths containing `-o`. A short relative
  config filename with a private case working directory avoids fallback.
* Static injection type is `clear-cache`, and its path is exact. Dynamic
  crash paths are regular expressions. Unsupported or unmatched rules cannot
  count as successful crash tests.
* Static before hooks compare the old fetch-add counter; after hooks compare
  the incremented counter. Actual callback counts now check the requested cut.
* The VALID log precedes insertion. A separate serialized FIFO command provides
  the installation barrier. Commands are limited to the worker's 255-byte read.
* A dying thread can vanish while `/proc` task status is read during quiescence.
  The harness retries that snapshot instead of treating it as a backend failure.

An earlier 37-case campaign also passed in each addressing mode. The accepted
80-case result uses the strengthened final harness and includes repeated cuts.
Raw development logs remain available; earlier runs are not added to the total.

## Limits and next coverage

LazyFS models loss of its content cache. Its cached sync path writes to the
backing filesystem without necessarily syncing that filesystem. Namespace
operations are eager and fsyncdir is absent. This campaign therefore does not
establish real host-power-loss or directory-durability guarantees. The raw
backing filesystem remains alive throughout.

MS_SYNC and LazyFS whole-owner synchronization can co-persist writes, so the
campaign does not enumerate all persistence orders. Aligned torn fragments do
not establish a universal filesystem sector-atomicity guarantee. The logical
oracle is deliberately narrow: one persistent value plus GC completion and
real reclamation. Other collectors, transaction policies, MVCC, independent
logging variants, arbitrary graph invariants, ENOSPC and arbitrary-byte
corruption are not covered by these counts.

## Reproduce and inspect

See [the runnable harness instructions](../../tests/transaction_lazyfs/README.md)
and [the pinned semantics/model review](../../tests/transaction_lazyfs/model/README.md).
The companion [accepted ledger](2026-11-14-lazyfs-file-backend-results.json)
contains every accepted case, values, image hashes and evidence paths.

All raw evidence is under
`/home/shisoft/.cache/wasmtime-lazyfs-failures/`. The ledger records the exact
accepted campaign directories, qualification output and TLC evidence; generated
mounts, binaries, raw storage and verbose logs are kept outside Git.
