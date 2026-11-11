# Three persistent collectors: comparison protocol

This is the collector baseline protocol. The final requested scope is the
[all-component comparison](ALL-COMPONENTS.md), including concurrency policies,
logging experiments and storage qualification; this baseline alone does not
fulfill that request.

The baseline is Reference: one synchronous single-threaded full trace. Retained
is the single-threaded retained-graph incremental collector; Parallel uses the
same durable coordinator with parallel immutable-snapshot tracing. This compares
collectors in the actual storage engine; common durability checks, liveness
publication and storage maintenance remain enabled in all variants.

Use the remote Optane machine 192.168.89.253, build optimized source there, and
bind all runs to the same physical cores and DRAM node local to the filesystem.
Verify effective STATX_ATTR_DAX on files in the benchmark directory, not only an
ndctl fsdax namespace setting. Record mount, namespace, compiler, flags, source
revision, run order and raw outputs. The backend is the current file-backed
storage engine on XFS DAX Optane; this is not a raw PMem backend comparison.

Workloads must have identical logical graphs and transaction counts across the
three collectors. Alias-heavy graphs distinguish edge enumeration from object
count. Distinct-object graphs increase actual tracing/source-validation work.
Retain cyclic/alias identity and scalar-value oracles before and after collection
and after reopening. Build both table and direct-offset addressing, and qualify
MVCC separately. Moving offsets are outside this comparison so all three remain
available under the same build policy.

Natural scheduling lets Retained/Parallel yield and admit transactions between
GC API calls; Reference requires one full call. Full scheduling requests one
exclusive unbounded call from every collector to separate scheduling costs from
tracing costs. Neither scheduling setting adds artificial waits. Mutating runs
perform the same fixed number of application commits: interleaved when admitted,
otherwise after GC. Compare GC-plus-application end-to-end time, not only GC time
when different amounts of application work overlap a cycle.

Report total GC wall time, summed GC API time, maximum API latency, longest
closed admission window, transaction latency, commits completed before the cycle
ends, recovery/reopen time, CPU deltas and memory observations. A closed admission
window spans consecutive GC calls until the API reports admission open; the
Reference call itself is one closed window. Open admission is host-boundary
progress, not proof a single Store executes Wasm concurrently with its GC API.

Separate process RSS/high-water measurements from GC-only peak memory; engine
compilation/setup occurs in the same process but outside GC timing. Report native
logical write/metadata/copy counters by their exact meaning. Do not infer physical
Optane traffic or endurance from logical bytes, file size or proc IO counters.

Use fresh owned temporary stores per trial, deterministic shuffled collector
order, warmup plus repeated measured trials and disclose variability. No global
cache drops, CPU-governor changes, namespace changes or unrelated-workload edits.
Cold reopen means a fresh Store/recovery object, not cold hardware caches or a
power-loss test. Debug correctness/model results complement optimized timing;
they do not prove hardware failure durability or production latency guarantees.

## Calibration choices

The initial 128-MiB log failed at 65,536 alias slots with offset interleaving:
publication required more contiguous chunks while E sources remained retained.
The same workload passed with a 2-GiB log. Retain the failed run and successful
capacity calibration separately; neither enters repeated timing summaries.
All final measured groups use 4,096 log blocks (2 GiB), including small cases.
Final alias scales are 4,096 and 32,768 slots; distinct scales are 128 and 4,096
nodes. The 65,536-slot offset graph spends substantial time in untimed graph
verification; 32,768 keeps the repeated matrix practical while still exposing
the large-alias traversal cost. Both sizes are part of the retained experiment
history, and no 65,536-slot measurement is silently relabeled as 32,768.

The comparison uses the default compiled lock-based concurrency control and
original logging path; it does not compare logging or CC policies. Visibility
is tested as single-version and MVCC. The parallel tracer currently selects
available_parallelism clamped to two through four workers; the eight-core affinity
is shared across every collector, without claiming all workers stay busy.
Application work is one host mutator interleaved at admitted boundaries, not a
many-mutator contention benchmark. Background snapshot tracing may continue
while that application runs; shared publication and maintenance still require
host-boundary work.
