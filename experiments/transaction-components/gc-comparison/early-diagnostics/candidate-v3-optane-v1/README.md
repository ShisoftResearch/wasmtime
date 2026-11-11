# Optane early diagnostic — performance unresolved, full campaign HOLD

All12 diagnostic cases passed their functional checks: six128-node warmups followed by six4096-node measurements, one repetition each. This is **not final qualification**. The captured report explicitly leaves all70 builds, new-source NativePMem13 and final parent release unsatisfied. The8836-case campaign remains on hold.

The matched lockbased/single-version `distinct4096 / natural / mutating` recipe used64 commits,4096 log blocks, CPUs0–7 and memory node0 on the prepared pmem0 XFS/DAX filesystem. The previous probe and this candidate show:

| Addressing | Collector | Max public API, ms: previous → candidate | Max unavailable window, ms: previous → candidate |
| --- | --- | ---: | ---: |
| offset | parallel | 511.814 → 214.461 | 2654.405 → 3695.770 |
| offset | reference | 528.073 → 618.489 | 528.073 → 618.489 |
| offset | retained | 833.599 → 340.960 | 2157.163 → 3472.278 |
| table | parallel | 46.372 → 46.559 | 515.754 → 662.765 |
| table | reference | 278.065 → 285.167 | 278.065 → 285.167 |
| table | retained | 46.835 → 46.908 | 478.122 → 622.296 |

The offset Retained/Parallel API peaks improved, while their unavailable windows worsened to3.47/3.70seconds. Table Retained/Parallel API peaks remain about46–47ms but windows increased to622/663ms. Reference also remains visible in the table; none of these single-repetition measurements establishes a general speedup or a latency pass. [Exact nanoseconds and call counts](latency-comparison.csv) preserve the comparison without threshold-based pass/fail.

[Counter scopes](counter-scopes.csv) separates peak-call deltas from aggregate cycle totals. On the offset Retained/Parallel peak calls, `control_prepare_ns` accounts for340.932/214.433ms while `control_capture_synchronous_ns` is zero. The aggregate capture counter is nonzero (3.148/2.008seconds); it is not a separate contiguous API pause and may overlap other counters. Do not turn the peak's zero into a whole-cycle claim or sum timing counters as disjoint costs. This identifies an observation to investigate, not a proven cause or an implemented fix.

The reviewed frozen source is `00fc0cc7f33028db29b615b483d31defcf64d289a50ecdacb34d9eafeb8b80eb`, revision `7deef7c41dd57af337a896c867b7f8d5324e210b`. The existing full12 native prerequisite remains green at input `7cf381bd4548643e41231f01f13ea776cf145a773b7bc534450a0f519246ddd3`:28,792 passing executions,zero failures,253ignored,zero filtered. Its original report/inputs/logs and all pre/post manifests are preserved here, and its captured inputs match the reviewed source-freeze map. This is not a rerun of native tests. The two diagnostic binaries were actually hashed remotely by Kepler; the exact receipt is archived, while binaries remain remote and are not claimed to have been rehashed locally.

[The ledger](ledger.json) records functional status, HOLD decision, gates, binary/source identities and all12 placement/raw-stream proofs. [The artifact index](artifacts.json) preserves every copied candidate metadata/raw file and the previous probe, including operator, build logs, native12 evidence, source freeze/file lists, comparison and raw attempt JSON/stdout/stderr/placement. Original absolute paths and timestamps inside raw bytes are untouched. Deterministic gzip/mtime0 and raw/compressed SHA256 preserve the evidence; `SHA256SUMS` covers this archive.

These file-backed DAX measurements do not establish native RequireDaxPmem qualification, a final instruction-PC witness or power-cut durability. Old green worktree and remote source archives were not modified. Only this new worktree's docs/evidence were written; no Cargo, native/model edits or remote commands were performed.
