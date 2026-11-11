# Measured results and remaining pauses

All measurements here are three-trial debug observations on the recorded
ext4/NVMe host. They are not tail percentiles, cold-storage observations or
hard pause bounds. Exact commands, source/binary hashes and machine/filesystem
metadata accompany the raw results. Old closing spans must not be interpreted
as uninterrupted admission closures after private F preparation was introduced.

## Completed implementation

[Final manifest](completed-schema2-manifest.json): **90 successful trials**
across six builds, zero failures. [Final summary](completed-schema2-summary.json)
contains all 30 collector/workload groups. This version includes GC-admitted,
fail-closed physical-root resolution and the successful-handle memo. The
[completed nine-build matrix](../qualification/README.md) has 924 passing test
executions. The independent proof index now has 147 matched expected outcomes.

Root-stress observations for the completed version:

| Build and collector | Cycle median (ms) | Largest closed-window median (ms) | Largest public-call median (ms) |
| --- | ---: | ---: | ---: |
| Table, retained | 113.64 | 89.13 | 12.50 |
| Table, parallel | 105.18 | 83.66 | 11.01 |
| Offsets, retained | 80.76 | 47.51 | 15.50 |
| Offsets, parallel | 78.24 | 46.63 | 15.68 |
| Table+MVCC, retained | 107.05 | 83.09 | 10.82 |
| Table+MVCC, parallel | 107.35 | 84.70 | 11.01 |
| Offsets+MVCC, retained | 75.18 | 46.41 | 9.51 |
| Offsets+MVCC, parallel | 78.22 | 47.23 | 15.42 |

Every interleaved cycle still takes three fresh inventories and repairs no fewer
root slots. Compared with the private-preparation milestone below, the largest
offset root-stress call falls from 111.07 to 15.50 ms for retained GC and from
108.95 to 15.68 ms for parallel GC. Cycle medians fall from about 318 ms to
81/78 ms. This is the completed version, including stricter root authentication;
it is not an isolated cache-only or production-latency claim. A separate
[cache-only milestone](alias-schema2-manifest.json) reached 6.87/15.76 ms,
which must not be substituted for the completed results. Added set overhead
for mostly distinct raw root handles is not isolated by the alias fixture.

The deliberately exclusive small moving fixture completes in 247.61/244.66 ms
without/with MVCC, with largest calls 135.53/132.72 ms. Its graph is small;
large-graph movement remains an unresolved pause. Ordinary closed control work
also remains material: even the completed nonmoving alias fixture has closed
windows around 47 ms for offsets and 84–89 ms for tables. Preparation admission
and reduced repeated work have not implemented concurrent publication/retirement.

The native audit/test loop also refined error handling: a failed mapped root
cannot advance GC. An existing pending cycle remains closed, while a fresh
pre-capture failure creates no pending cycle and preserves application admission.
The final tests cover both cases, retry, and host-only parent/child liveness.

## Private-preparation implementation, before alias-resolution caching

[Six-profile schema-2 manifest](final-schema2-manifest.json): 90 successful
trials, zero failures. [Median/min/max summaries](final-schema2-summary.json)
retain all 30 workload/collector groups. Both table and nonmoving-offset
collectors admit application calls during E tracing and private F preparation.
Every trial checks live values, aliases, all table slots, volatile-chain length
and sum, and durable values after reopening.

For the case with 4,096 host roots and 4,096 ordinary Wasm table slots, both
collectors now enumerate roots exactly **three times** per cycle: initial
capture, fresh F capture and handoff. The prior isolated root-cache milestone
used 52 inventories for retained GC and 5 for parallel GC; the original
unconditional control used 589 and 541. These are inventory counts, not a
latency guarantee. Enumeration timers exclude subsequent identity resolution.

| Build and collector | Cycle median (ms) | Largest closed-window median (ms) | Largest public-call median (ms) |
| --- | ---: | ---: | ---: |
| Table, retained | 145.00 | 99.07 | 10.85 |
| Table, parallel | 146.61 | 103.98 | 11.10 |
| Offsets, retained | 318.19 | 168.47 | 111.07 |
| Offsets, parallel | 318.06 | 171.11 | 108.95 |
| Table+MVCC, retained | 154.91 | 109.67 | 11.21 |
| Table+MVCC, parallel | 144.43 | 101.46 | 11.23 |
| Offsets+MVCC, retained | 336.92 | 181.38 | 117.13 |
| Offsets+MVCC, parallel | 335.99 | 179.64 | 118.08 |

Closed windows split on every admitted return and include polling/driver time.
A public GC call occupies its Store even when its return admits transactions.
The root-stress case exposes repeated resolution of identical physical offset
references inside the remaining fresh inventories: an offset idle call grows
from 5.68 ms in the control case to 110.51 ms with aliases, while raw enumeration
itself takes only 0.39 ms. This is a measured follow-up candidate, separate from
correctness of the admitted-preparation protocol.

Volatile collection on 4,096 reachable records fell from the isolated baseline
medians of 18.59/18.76 ms (retained/parallel fixture) to 7.86/7.75 ms. The same
4,100 obsolete records were reclaimed and 294,912 encoded volatile bytes
remained. Reusable arena backing increased from 2 MiB to 4 MiB because the new
sweep does not compact a partially occupied arena. This is capacity, not RSS.
No peak-memory or universal allocation-success claim follows from the fixture.

The moving benchmarks deliberately request exclusive collection and have only
four durable objects. Their root-stress cycle medians were 365.01 ms without
MVCC and 369.37 ms with MVCC, with largest calls 145.32 and 148.00 ms. These
results do not qualify movement of a large graph as low latency. The optional
moving tail remains synchronous and outside the slice budget. Interleaved
moving-build correctness is covered separately by the native feature matrix.

## Larger parallel fixtures

[Exact qualified-binary runs](private-preparation-large-manifest.json) completed
12 successful trials. Alias uses 32,768 array edges; distinct uses 1,024 added
children. Each trial commits eight scalar writes during admitted tracing and
checks the latest value and aliases. This benchmark predates schema-2 window
accounting: its `final_pause_nanos` is now a **span including open preparation**.
It cannot supply continuous admission-window comparisons.

| Addressing / workload | Initial admission (ms) | Closing span (ms) | Largest individual call (ms) | Control preparation (ms) | Control finalization (ms) | Control retirement (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Table / alias | 15.86 | 191.11 | 22.46 | 57.30 | 58.15 | 27.67 |
| Table / distinct | 41.05 | 742.46 | 100.42 | 265.95 | 200.28 | 113.12 |
| Offsets / alias | 15.03 | 104.78 | 24.98 | 3.28 | 44.51 | 28.74 |
| Offsets / distinct | 29.51 | 1106.47 | 304.59 | 107.86 | 396.63 | 149.29 |

These numbers show that native control work and full-record/snapshot operations
remain significant. Moving only whole-dead reclamation out of the fence would
not address these dominant costs. F materialization can yield to transactions;
mutable installation, root traversal, sealing, native prepared authority and
retirement still rely on closed admission. The next concurrency stage needs a
real late-publication/suffix and reader/retirement protocol before those gates
can open. Recovery scan, active-snapshot horizons, staged moving-offset repair
and asynchronous durable I/O also remain separate work.
