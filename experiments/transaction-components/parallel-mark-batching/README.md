# Parallel marker batching measurement

[Measured results](../../../docs/shisoft/2026-11-14-parallel-mark-batching-results.md):
128 accepted paired runs; marker gains do not imply a general full-GC speedup.

This experiment compares the existing per-discovery publication algorithm with
64-ID worker buffers, local sorting/deduplication, publication after 256 scanned
edge items, and atomic final publication plus worker completion. It evaluates
batching with the existing shared queue. It does not implement a full Toggle Tree.

The optional `transaction-gc-batching-experiment` Wasmtime feature enables an A/B
selector and coarse measurements. `WASMTIME_GC_MARK_BATCHING=baseline|batched`
selects separately monomorphized worker loops in the same executable, before
worker creation. Baseline retains the original per-ID discovery, separate finish,
consecutive-target shortcut, root seeding, and wake-one behavior. Batching retains
that shortcut, deduplicates each buffer outside the lock, and wakes waiting
workers after batch publication. Both variants have the same measurements:
two coordinator clock samples and integer counters under existing queue locks.
No per-edge clock, observer thread, or atomic measurement counter is added.
Counter-enabled measurements include that instrumentation's cost.

`mark_ns` starts in the coordinator before root seeding and ends after every
worker joins, before taking the completed mark set. It includes source preparation,
edge scanning, queue coordination, scheduling, and worker startup/join; it excludes
E capture, durable mark import, closing, and cleanup. `gc_ns` is the complete public
GC call, including those phases. These are wall times, not summed worker durations.
Publication-lock counts include discovery and final worker publication, but
exclude claims, condition-variable reacquisitions, result collection, and cancel.

## Workloads and oracle

Each graph contains N ID-bearing nodes, each with a separately allocated reference
array: exactly 2N reachable objects. A temporary construction catalogue is removed
from persistent globals before GC. Shapes:

* `chain`: one outgoing link per node, forming a cycle. This exposes low-parallelism
  costs where buffering cannot improve work sharing.
* `broad`: eight outgoing links per node, target `(8*i+j+1) % N`. Every nonroot
  node has a lower-index parent in the corresponding heap tree, so all N nodes
  are reachable; the modulo links also introduce cycles and shared targets.
* `duplicate`: 64 outgoing links per node repeating eight targets in alternating
  order. It has the same unique graph as broad while defeating the existing
  consecutive-target shortcut and exercising local batch deduplication.
* `star`: the root links to every other node; other nodes have empty arrays.
  It tests one broad producer followed by many small jobs.

The Wasm oracle reconstructs a scratch catalogue from the root, checking each
node's ID, array length, every edge's expected target and alias identity. It
checks all N nodes and an independent numeric checksum before GC, after GC and
through a fresh Store/recovery. The reported mark count must equal exactly 2N.
The scratch verification catalogue is not a persistent root; it creates additional
unreachable setup garbage. Compilation, seeding and all oracles are outside GC
and marker timers. Fresh storage and a fresh process are used for every trial;
OS and device caches are not evicted. This is not a power-loss experiment.

## Run

From the repository root, using its absolute sibling wasm-tools Cargo patches:

```sh
cargo build --offline --locked --release \
  --manifest-path experiments/transaction-components/parallel-mark-batching/Cargo.toml \
  --target-dir target/parallel-mark-batching
mkdir -p target/parallel-mark-batching/data
python3 -B experiments/transaction-components/parallel-mark-batching/run.py \
  --binary target/parallel-mark-batching/release/wasmtime-parallel-mark-batching \
  --data-dir target/parallel-mark-batching/data \
  --output target/parallel-mark-batching/evidence/new-matrix \
  --cpus 8-11 --nodes 256,1024 --pairs 8
```

The output directory must be new. The data directory must already exist; trials
use their own automatically removed subdirectory. The checked-in standalone
lockfile pins dependencies. No system governor, affinity of another process,
filesystem mount, or other workload is changed. The four selected logical CPUs
should be separate physical cores. The runner expects four available workers.

Eight warmups are recorded separately. Every workload has eight paired trials
with exactly counterbalanced A/B order and a deterministic shuffled workload
order. No failed or pilot attempt is promoted to an accepted measurement.
The predeclared primary endpoints are marker wall time and total GC wall time.
Per-arm geometric means and the geometric mean of paired batched/baseline ratios
are reported, with a 10,000-resample paired bootstrap 95% interval using seed
20261114. Positive percent reduction means less time. All rows, raw stdout/stderr,
placement command, binary hash, CPU/load samples, filesystem and host metadata
are retained. The binary hash is rechecked before every run.

These are single-version, object-table, lock-based, quiescent FileBacked results.
They do not qualify every collector/policy, mutating GC performance, offset-moving
builds, NUMA placement, raw PMem storage or cold-media behavior. Native regression
checks separately cover commit overlap, cancellation, worker joining and recovery.
