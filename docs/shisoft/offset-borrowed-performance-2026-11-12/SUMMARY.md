# Borrowed offset reads: results

Warm scalar reads meet the object-table target in this campaign: their paired median durations are lower in all 18 visibility/workload groups. This does not establish parity for complete transactions, reference-heavy loops or cold resolution.

Runtime: `837ac02d80de4ff1e7fb5c65b161cb8d9cc10c7e`. Baseline offset: `f9eb82b768d4b36d18ffcb7e01e884abe8a94c2a`. All variants use the same driver, guest program, compiler and sysroot. These are local file-backed NVMe results, not Optane/PMEM measurements.

## What changed

- Borrow selected immutable payloads within existing bounded mutator segments. Warm scalar reads and cached target-identity projection avoid per-field Arc operations, scope/record reconstruction, cache locks, header authentication and intermediate encoded-slot buffers.
- Acquire native mapping ownership at cold boundaries; retain actual User protection against retirement and reuse. Atomics publish forward links and observe admission/CC state; they do not replace ownership.
- Use aligned TXCHAIN2 forwarding cells, Acquire loads and CAS. GC uses the complete allocation and zeroes the reserved suffix in fresh copies. Recovery ignores saved forwarding bytes and rebuilds before admission. Existing GC interfaces and all three collector variants remain supported.
- Reuse scalar ABI result buffers in both addressing modes. Cold paths, unsupported mapping capabilities, target misses and staged objects retain their required handling.

## Validation

- Astra/model gate before runtime changes: **107 expected outcomes**, comprising 25 exhaustive safe explorations, 48 negative controls and 34 witnesses. These are bounded component obligations, not a complete-runtime or Rust weak-memory proof.
- Final frozen native matrix: **9 profiles, 10,283 passing test invocations, zero failures**, with 98 pre-existing ignored subprocess-entry tests. Profiles cover table/offset, single-version/MVCC, moving/nonmoving, all available collectors and the call-hook mechanism.
- Supplemental CC checks: **30 passes**, exercising the authority/admission helper under six additional compile-time policies; the default lock-based policy is covered by the main matrix.
- Final benchmark: **324/324 processes validated**, covering nine graph/history workloads, both visibility modes, three runtime variants and six matched repetitions. Graph values, aliases, GC completion and reopening oracles passed.

## Measured warm scalar loop

The loop casts once, then repeatedly loads a scalar and computes a checked checksum. Times include the guest loop, amortized transaction boundary and existing polls. They are not raw hardware-load latency.

- Versus previous offsets: paired median duration ratios **0.186–0.204**, or **79.6–81.4% less time**.
- Versus object tables: ratios **0.420–0.671**, or **32.9–58.0% less time**.

Example with 128 parents and 64 committed updates; microseconds per checked loop iteration, using the median of six trials:

| Visibility | Previous offset | Borrowed offset | Object table |
|---|---:|---:|---:|
| Single version | 0.501 | 0.098 | 0.221 |
| MVCC | 0.453 | 0.089 | 0.138 |

![Warm scalar comparison](scalar-read-comparison.png)

## Remaining costs

- Reference-heavy indexed alias loops: optimized/previous-offset paired median ratios **0.476–0.839**; optimized/table **1.068–2.642**.
- Child loops that repeat root lookup and permission casts: optimized/previous-offset paired median ratios **0.585–0.695**; optimized/table **1.354–2.897**.
- First timed alias after updates: optimized/previous-offset paired median ratios **0.898–1.343**; optimized/table **1.650–5.835**.
- Committed updates: optimized/previous-offset paired median ratios **0.986–1.022**; optimized/table **1.144–1.214**.
- Completed GC native-call total: optimized/previous-offset paired median ratios **0.966–1.031**; optimized/table **0.584–0.918**.

Unknown targets, bounded-cache misses, version walks, repeated permission acquisition and root lookup remain in the mixed-loop measurements. The first-timed-alias metric is not a cold-device read. First-use setup can be slower, and updates show no blanket speedup. Across-trial min/max ranges appear in the full report; these cohort ranges are neither confidence intervals nor latency-tail guarantees.

## Research trail and evidence

The [first campaign](../offset-borrowed-stage1-performance-2026-11-12/REPORT.md) qualified source `3a171dc835` and validated another 324 processes. It exposed avoidable reauthentication of already cached reference targets. The final iteration borrows those exact identity facts after parent decoding and CC validation, preserves the original raw reference, and keeps cold/staged fallbacks. Astra approved reuse under the existing checked contracts. Campaigns are separate in time; their medians are not a same-trial causal ablation.

- [Full final tables and ranges](REPORT.md), [raw observations](observations.csv), [paired summaries](pairwise_summary.json).
- [Implementation and failed-attempt ledger](../2026-11-12-offset-borrowed-implementation.md), [model gate](../2026-11-12-offset-borrowed-model.md).
- [Native evidence archive](native-evidence.tar.gz), [hash/path index](native-evidence-index.json), [bundle hashes](bundle.json). Large executables and storage images remain external with recorded paths and hashes.
