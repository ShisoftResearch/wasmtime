# Optane comparison: all transaction components

The requested final comparison covers every component, rather than only the
three collectors. Run it after the GC latency work and native PMem qualification
are complete. The existing 360-trial collector run remains baseline evidence;
it is not the final all-component result.

## Inventory and composition

| Component | Choices to account for | Execution scope |
| --- | --- | --- |
| Transaction concurrency | Lock-based, no-wait abort, optimistic validation, strict 2PL, timestamp ordering, wait-die, wound-wait | Native Wasmtime, exactly one build feature |
| Version visibility | Single-version, MVCC | Native Wasmtime build |
| Addressing | Object table, persistent offsets | Native Wasmtime build; standalone offset harness separately |
| Persistent collector | Reference, Retained, Parallel | Native Wasmtime; respect each collector's admission capabilities |
| Logging/recovery | Original native scheme; standalone Zero, Redo, Undo | Redo/Undo are currently standalone policies, not native Wasmtime GC configurations |
| Storage | Volatile, file-backed on local NVMe, file-backed on Optane XFS DAX, native DaxPmem | Volatile has no persistent collector; native DaxPmem currently has internal test setup rather than the checked public component adapter |
| Offset movement | Nonmoving and moving where implemented | Qualify moving builds and root rewriting separately; Reference does not move direct offsets |
| Naming | Monotonic, generation-qualified | Standalone model probes |
| Resolver container | Sparse, dense | Standalone model probes |
| Publication encoding | Whole, delta | Standalone model probes |

Do not multiply standalone probe choices into native Wasmtime configurations.
Report every absent integration explicitly. Removed scan lookup, persistent
directory, object-table caching and backward format readers are not components
to resurrect for a benchmark.

The source-level capability exclusions are explicit:

- Reference requires synchronous collection (`max_slices = None`) and rejects
  interleaved marking. Its matched mutator work runs outside that collection;
  do not count this as transaction progress during GC.
- `transaction-gc-offset-moving` enables offset addressing and Retained. In
  that build `ParallelSnapshot::is_available()` is false, even if its feature
  was also enabled. Record Parallel plus moving offsets as unsupported.
- Reference remains available when compiled in an offset-moving build, but
  `supports_moving_objects()` is false for its offset mode. Retained is the
  moving-offset capability. Object-table relocation is different: all three
  collectors advertise movement through stable names in table builds. Do not
  infer direct-offset movement from that capability.

These rules come from `runtime/transaction/collector.rs`. The 168 candidate
cells below use the ordinary addressing builds without the offset-moving
feature; movement adds separate admitted cases and explicit exclusions.

## Final suites

1. **Native composition and GC:** qualify all 7 concurrency policies × 2
   visibility modes × 2 addressing modes × 3 collectors. Measure each admitted
   configuration on both NVMe and Optane with the checked file backend. This is
   168 candidate component/media cells, not a claim that they have passed yet.
   Use the existing graph sizes, alias/distinct shapes, natural/full scheduling,
   quiescent/mutating workloads and three repetitions. The existing recipe
   expands to 5,040 measured trials before moving-offset extensions. Add the
   14 Retained moving-offset builds across both media with the same ten cases
   and three repetitions: 840 additional trials, for 5,880 native GC trials.
   Preserve
   unsupported configurations and failures in the ledger rather than dropping
   them or substituting a policy. Warmups are separate.
2. **Concurrency behavior:** use the existing transaction CC benchmark for all
   fourteen CC/visibility builds, read-only/disjoint-write/hot-key/write-skew
   workloads, and 1/2/4/8/16 workers. Include volatile and file storage. Record
   actual placement and workload semantics. A single host mutator between GC
   calls cannot establish conflict throughput or many-mutator GC behavior.
3. **Logging policies:** run the standalone Zero/Redo/Undo file engine on NVMe
   and Optane, measuring commit, lookup, abort and recovery with identical
   recipes. Include its crash/recovery qualification. Its small fixed two-object
   fixture is a policy experiment; do not compare its throughput directly with
   the native arbitrary-graph GC engine.
4. **Native PMem:** complete real RequireDaxPmem/X86Clwb mapping, commit, growth,
   zero-capacity, chunk-reuse, recovery and stress tests before final timings.
   Record CLWB/SFENCE execution evidence separately from file writes on DAX.
   Native DaxPmem plus each native GC is an explicit integration gap until a
   checked setup and graph/recovery workload actually exercise that combination.
5. **Addressing/movement and auxiliary choices:** rerun standalone offset/table
   relocation qualification and the eight naming/resolver/encoding probe
   combinations on the server. Add native moving-offset cases only with their
   actual capability and correct live/E-root rewrite oracles. Probe results
   characterize those models, not native Wasmtime policy substitution.

Every planned cell needs one recorded outcome: passed with evidence, failed with
evidence, unsupported with the source-level reason, or not yet run. An entire
suite must not disappear because a native integration is absent. Separate test
qualification from performance measurements.

`python3 component_matrix.py --output /tmp/new-component-plan.json` enumerates
the native cells, their current integration status, exact driver feature sets,
and separate suites without running benchmarks. It refuses an existing output
file and fails if the seven-policy source inventory changes. The baseline
runner is not yet the expanded campaign runner.

## Measurement and report

Freeze the final source, custom wasm-tools revision, lockfiles, features,
compiler, driver hashes and executable hashes. Build policies with defaults
disabled so Cargo feature unification cannot silently retain lock-based CC.
Record the components reported by the linked library in every native result.

Serialize measured jobs and keep consistent affinity within each suite: GC on
CPUs 0–7, every CC worker count on CPUs 0–15, both on memory node 0. Thus the
16-worker cases run on sixteen available CPUs. Record actual placement in each
process; cross-suite workloads are different and do not support direct rankings.
Keep fresh
owned stores, deterministic shuffled order and matched application work.
Report throughput and latency distributions, abort/retry/conflict counts,
maximum GC call and transaction-unavailable window, total matched-work time,
CPU/RSS, logical read/write/sync/flush counters, recovery time and exact graph,
identity and scalar checks. Label unavailable counters rather than filling in
zero. Logical writes are not physical Optane traffic.

The report must include a coverage table, raw results and reproducible commands,
the baseline versus final GC comparison, variation across repetitions, and all
remaining gaps. No cross-build migration or physical power-failure claim follows
from reopening fresh stores or process-exit crash tests.
