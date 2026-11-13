# Managed direct-offset read results

Repeated scalar reads after one capability cast took **38–60% less time** than the previous scoped-offset reader across the tested workloads. Repeated alias reads took **40–53% less time**. These are ranges of matched median duration reductions, not confidence intervals. **Object tables remain faster**: the managed pre-cast scalar path took about **2.0–3.1×** the object-table duration.

The change authenticates receiver framing once per bounded Wasm segment and reuses private facts tied to the actual admission guard, raw anchor and read context. It adds no ObjectId-to-address directory. Permission/CC checks, snapshot selection rules, mapped-copy locks and independent escaping pins remain enforced. Polls perform a stopped admission handoff; they add no GC service or new moving-GC eligibility.

## Verification

| Evidence | Result |
|---|---|
| TLA+ | 52 expected outcomes, including safe cases, negative controls and witnesses; input/output hashes independently verified |
| Frozen native matrix | 10,192 passing test invocations over 9 profiles; zero failures; 98 existing ignored tests |
| Plain Wasm embedding | ABI tag 8; 4 native memory reads before/after growth; 16 old/foreign artifacts rejected under 2 version strategies |
| Matched comparison | 324/324 native processes passed graph, identity, checksum, GC and reopen oracles |

The matrix covers full offset/table libraries with single-version/MVCC visibility, relevant native tests with moving/nonmoving offsets, and poll/host-boundary mechanisms with optional call-hook support both disabled and enabled. Collector-specific library tests compile retained, reference and parallel variants. This is bounded model evidence plus native regression qualification, not a full Rust/durability composition proof or qualification of every CC/logging/backend combination.

An attempted minimal-feature library-unit build failed on test imports requiring features omitted by that command. It is retained as a failed configuration attempt and is not counted as passing. The plain production embedding path is verified separately by the standalone probe. Earlier fixture failures, the interrupted qualification and the abandoned pre-ABI build are also retained; final adoption uses qualification-v4 only.

## Representative timings

All rows below use 128 parents. Repeated reads use 5,000 iterations in one transaction. Values are medians in µs per loop iteration; ratios are medians of matched within-trial ratios, so they need not equal ratios of the displayed medians. Full min/max spreads are in [REPORT.md](REPORT.md).

| Visibility | Updates | Read path | Previous scoped offset | Managed offset | Object table | Managed / previous | Managed / table |
|---|---:|---|---:|---:|---:|---:|---:|
| MVCC | 0 | Current child, repeated cast | 2.541 | 1.579 | 0.394 | 0.610 | 3.948 |
| MVCC | 64 | Alias | 9.394 | 5.293 | 1.573 | 0.567 | 3.348 |
| MVCC | 64 | Scalar, one cast | 0.781 | 0.471 | 0.159 | 0.601 | 2.942 |
| Single version | 0 | Current child, repeated cast | 2.070 | 1.064 | 0.457 | 0.509 | 2.297 |
| Single version | 64 | Alias | 8.672 | 4.614 | 2.111 | 0.539 | 2.174 |
| Single version | 64 | Scalar, one cast | 1.253 | 0.503 | 0.236 | 0.399 | 2.112 |

![Scalar read comparison](scalar-read-comparison.png)

Zero-update controls contain one published child version. Nonzero histories may begin from an older physical anchor. The pre-cast loop runs after the original alias/child controls, so it measures a hot scalar path; loop arithmetic and one cast/transaction boundary remain amortized into its duration. This does not measure a bare machine-pointer load.

## First-read tradeoff

First post-update alias reads are mixed. In the two 64-update MVCC workloads,
managed-offset matched median duration is **13.7% higher at one parent** and
**17.4% higher at 128 parents** than the previous scoped reader. Their observed
ratio ranges are 1.062–1.221 and 0.889–1.585 respectively; the latter is noisy.
These first-read results must accompany the warm-repeat gains. The bounded
32-hop attempt can do work before leased fallback; that is a plausible code-level
explanation, not an isolated causal cold-read profile. See the full first-alias
table in [REPORT.md](REPORT.md). A future cold-path change should compare a smaller bounded attempt with a leased continuation that preserves the original anchor and snapshot, with model checking before implementation.

## Writes and comparison scope

Matched committed-update duration ratios versus the previous scoped offset reader ranged from **0.976 to 1.015** across workload medians, with wider individual-trial spreads. There is no convincing write-speed improvement. Against object tables, managed-offset commits took about **15–22% more time** in this file-backed harness. The new read improvement should not be described as a write advantage over object tables.

Runtime sources: previous scoped offset `104234e8f31634fb77f21b2c3ad43b0d33e0115d`; managed offset and table control `b66e224ffef9c6b6fd35c1e37bd25032f345c5f7`. All six binaries use identical guest and driver-build inputs; feature flags select addressing and visibility. Compiler, sysroot and parser identities match. The earlier eager-cascade and earlier scoped-reader reports remain separate evidence.

The nine workloads are `1:0, 1:1, 1:64, 128:0, 128:1, 128:8, 128:64, 1024:0, 1024:8` (parents:updates), with two visibility modes, three variants and six matched trials. Each case also performs 100 individual read transactions. Storage is local file-backed NVMe, with 512 × 512-KiB log blocks (256 MiB), default logging and lock-based CC. The timed campaign uses the retained collector with automatic GC disabled during reads. Native moving-GC correctness is qualified separately.

Runs are pinned to logical CPU 14 on a shared Linux/x86-64 host with the existing powersave governor. Per-case load and system/compiler receipts are retained. Min/max error bars are observed trial ranges, not confidence intervals or tail-latency estimates. These results establish neither Optane/PMEM performance nor physical device traffic.

## Where the remaining cost went

Two separate matched read-heavy MVCC profiles used 128 parents, one update and 1,000,000 loop iterations per control. Both report zero lost samples (roughly 4K and 2K cycle samples). The following values are whole-process exclusive/self sample shares, not isolated field-load costs or additive causal savings.

| Symbol | Previous scoped offset self % | Managed offset self % |
|---|---:|---:|
| Source lease registry acquisition | 16.66 | 2.90 |
| Mapped slice callback | 13.20 | 4.77 |
| Receiver fact lookup | below reporting threshold / absent | 9.90 |
| Native memmove | 1.93 | 7.63 |
| Selected fact lookup | below reporting threshold / absent | 1.96 |
| Frame fact export | below reporting threshold / absent | 2.66 |

The warm admitted-field mechanism test acquires no independent source leases. The entire program still uses leases in strict/root/GC and other paths, consistent with the nonzero profile share. Cache lookup, fact export/copying, mapping callbacks and CC metadata remain visible. Memmove serves more than one caller, so the profile does not attribute every copied byte to capability metadata. The shared logical-version lookup is CC authority metadata, not an ObjectId-to-body address resolver.

The next useful target is reducing capability-metadata copying and repeated cache handling. Removing admission-latch checks needs a separate quarantine/latch model; replacing mapped-copy callbacks with raw loads needs a stable-mapping lifetime contract. Neither is assumed by this implementation.

## Reproduction and artifacts

- [Full tables and figures](REPORT.md), [scalar plot inputs](scalar-plot-inputs.json), [all matched ratios](pairwise_summary.csv).
- [Native evidence archive](native-evidence.tar.gz), [archive index](native-evidence-index.json), [bundle hashes](bundle.json). Large stores, binaries and raw perf streams remain external with paths and hashes in the index.
- [Implementation and integration ledger](../2026-11-12-offset-mutator-fastpath.md), [model assumptions and gate](../2026-11-12-offset-mutator-fastpath-model.md).
- Commits: model `3edb8326b9`; runtime/tests `77ce000092`; comparison harness `473372924f`; ABI fence `2eaefadb6b`; plain-build feature guards `b66e224ffe`.

Older compiled native artifacts are deliberately rejected by distinct new offset/table/plain ABI tags (6/7/8), including when package-version checks are disabled. Source Wasm can be compiled afresh. Persistent storage encoding and the three collector interfaces are not redesigned by this step.
