# Exclusive copy increment fences: Step 8 handoff

**GO for Linux FileBackedMemory only:** omit the explicit per-increment
`sync_data` in raw GC copying, while retaining the successful bounded body
`MS_SYNC`, every allocation/reservation fence, destination readback, final
tail flush/fence, and existing certificate publication. DAX keeps its
per-increment CLWB/SFENCE pairing. No claim of end-to-end speedup follows.

Design baseline: `e835cc015d3497d74ea9277fc4dbf9926f84df01`, inspected on
2026-11-10, Linux x86_64. The parent subsequently advanced HEAD to `2ed0c13d2a`;
the investigated runtime files were unchanged at that point. The parent now
owns the native experiment. This task changed only this model directory and
made no runtime changes or commits. Baseline source hashes and environment
are in [native-baseline.json](native-baseline.json).

## Native contract and scope

`block_region/gc_copy.rs::gc_write_copy_extent` validates the private claim,
incarnation, chunk generation, terminal stream tail, sequential offset and
touched physical spans, writes at most 4096 bytes, then flushes that range.
On Linux FileBackedMemory the flush calls `msync(MS_SYNC)`; the proposed
optimization omits only the subsequent file `sync_data`. The acknowledged
copy cursor still advances only after successful synchronous range flush.
The Linux [msync manual](https://man7.org/linux/man-pages/man2/msync.2.html)
specifies completion before return for MS_SYNC. This is stronger than
issuing a deferred writeback and relying on a later fence.

`finish_in_region` requires complete ranged destination validation and a
matching private reservation. `gc_finish_copy_extent` writes/flushed the
new tail and retains its final fence before releasing `RawCopySlot` to
`Idle`. Only successful finish changes `GcValidatedObject.unpublished` to
false. File-backed `fence_data` uses `File::sync_data`; its file scope does
not depend on which host thread issued earlier MS_SYNC calls. The
[fdatasync contract](https://man7.org/linux/man-pages/man2/fsync.2.html)
also retains required data-retrieval metadata synchronization.

The shared `raw_copy_methods!` macro also implements DaxPmemBlockRegion.
An unconditional fence deletion there is **not authorized by this model**.
DAX flush is CLWB and fence is SFENCE; a later Store call may execute on a
different thread/CPU. Only Linux FileBackedMemory receives the conditional
omission. Other platforms and DAX retain their original behavior.

The existing-tail reservation flush/fence and fresh allocation's
header-before-Active ordering remain intact. No raw finish fence is moved
to the certificate LP. Dropping or failing an active reservation still
poisons the raw slot; successful image refresh is required before reuse.

`GcCopyBatch` accepts only closed, verified destinations. It preserves old
resident sources until the bounded group LP succeeds, then installs exact
same-version replacements. A failed or uncertain append/install requires
maintenance replay, including committed LPs whose acknowledgements were
lost. Scratch bytes and a raw tail never substitute for committed authority.

Both table control capture and the mixed cleaner use these same low-level
copy functions. Retained and parallel collectors share this postmark path;
no collector policy, source-retirement authority, MVCC barrier, logical
version, or byte/work accounting changes. Offset control capture uses
in-place witnesses and measured zero raw copy calls. Explicit offset-moving
publication has a different direct-record batch path and is outside this
change. These are native call-path findings, not a full feature-matrix proof.

Provenance was not selected as the first optimization: control capture
creates its `GcCopyContext` once; `prepare_source` performs no backend reads.
The publisher rechecks fixed proof metadata, and `gc_next_relocation_txid`
checks the relocation log tail. MetadataSnapshot still performs whole
metadata observations, but the measured copy/finish costs are much larger.

## Real TLC evidence

**[evidence-final/report.json](evidence-final/report.json) is authoritative.**
All 25 expectations matched with real TLC 2.19, including exhaustive safe
graphs with empty queues and exact expected invariant violations. The two
superseded draft evidence directories were removed: the earliest assumed a
generic final drain and must not be used as backend evidence. Final logs,
frozen inputs, runner, Java/JAR hashes, and commands are retained. Disposable
TLC state/scratch directories were removed after completion.

| Exhaustive configuration | Distinct states | Result |
|---|---:|---|
| SafeFileB1 | 3,070 | All candidate invariants hold |
| SafeFileB2 | 6,642 | All candidate invariants hold |
| SafeFileSingleton | 3,022 | One-certificate groups also safe |
| SafeFileBaseline | 3,070 | Existing file path safe |
| SafeDaxBaseline | 3,126 | Original local increment fences safe |
| SafeDeferredFileWeakerContract | 4,672 | Only the explicitly weaker contract |

The last configuration intentionally omits `TailBodyOrdered` and skips
body MS_SYNC. Final file sync can still make closed/committed destinations
durable, but an earlier crash can expose a tail beyond incomplete bytes.
`FaultSkipFlush` violates `TailBodyOrdered`, and
`WitnessDeferredFileScratchTail` reaches that exact crash state. It is not
GO evidence for deferred MS_SYNC.

Nine negative controls fail exactly as required: skipped body flush,
skipped final-fence acknowledgement, skipped readback, early source
retirement, reuse before refresh, stale-token write, certificate commitment
without the retained finish-fence contract, DAX cross-thread finish, and
DAX cross-thread commitment. The final-fence controls enforce the existing
native acknowledgement contract; they do not claim that successful body
and tail MS_SYNC alone lose data.

Ten negated existential witnesses produce counterexample traces showing:
fewer fences with successful retirement; lost LP acknowledgement; recovery
replay; safe post-refresh reuse; partial resident installation; safe file
thread handoff; a pending group crash preserving sources; the unsafe DAX
scratch tail; the deferred-file scratch tail; and complete file body/tail
durability **before** the final fence. Fault and witness runs exit 12;
safe runs exit 0. The runner checks invariant names and nontrivial traces,
not just exit codes.

The finite model covers two records, two persistence atoms per record,
two issuing threads, byte budgets one/two, and group sizes one/two. It
separates write, successful flush, readback, tail, fence, closed proof, LP,
acknowledgement, per-object install, failure, crash, refresh, and reuse.
Crash may retain any subset of unfenced writes and any valid advanced tail.
Source identity/version, allocator framing, full CRC algorithms, arbitrary
storage corruption, torn-header decoding, full MVCC semantics, and completed
liveness are existing native obligations, not proved by this bounded model.
Reuse is a fresh-token boundary, not an unbounded second GC cycle.

To reproduce from the repository root, choose a new output directory:

```sh
python3 experiments/transaction-components/concurrent-gc/exclusive-copy-fences/check.py \
  --output-dir experiments/transaction-components/concurrent-gc/exclusive-copy-fences/evidence-rerun \
  --jar /home/shisoft/.cache/wasmtime-component-policies/2026-11-10-final/tla2tools.jar
```

## Measurements and handoff

[measurements.json](measurements.json) preserves all six parsed observations
per mode/step, original log paths, SHA-256 hashes, and completion flags.
These are three-trial medians from the parent's runs, inspected here; this
task did not launch the native benchmarks.

| Workload | Baseline pause ms | Step 8 pause ms | Baseline copy ms | Step 8 copy ms | Copy fences before/after |
|---|---:|---:|---:|---:|---:|
| Table alias | 331.30 | 319.15 | 185.05 | 163.85 | 164 / 0 |
| Table distinct | 2670.16 | 2693.13 | 907.48 | 846.01 | 1033 / 0 |
| Offset alias | 100.59 | 116.34 | 0 | 0 | 0 / 0 |
| Offset distinct | 1139.71 | 1280.21 | 0 | 0 | 0 / 0 |

The user reports 25 focused native tests passed and 1,033 fences removed.
This design task independently inspected the benchmark rows, but did not
rerun those tests. The unchanged offset path also moved in wall time;
three samples do not isolate causal timing. Table distinct's final pause
did not improve despite fewer copy fences. MS_SYNC remains per increment,
and finish retains 1,028 flush/fence calls. There is no evidence to claim
the removed fences accounted for the whole copy timer.

The next separate design is bounded small-record destination batching to
amortize body and tail MS_SYNC, with a new owned window and explicit
close-before-proof protocol. That work belongs in a new model directory;
it is not part of this Step 8 GO or the frozen evidence here.
