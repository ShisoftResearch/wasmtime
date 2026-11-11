# Admission measurement evidence

This archive preserves actual diagnostics and steering, **not a completed GC
comparison or a performance improvement**. Aggregate blocking remains unresolved;
the full campaign is on hold pending correctness review, targeted first-call and
blocking measurements, and explicit operator release. Archive creation performed
only local evidence reads, compression, verification and a research-only commit.

## Observations and qualification boundaries

| Evidence | Actual outcome and scope |
| --- | --- |
| Current frozen49 offset/Retained profile | 3,151 samples, zero lost; 16 indexed metadata/raw-text files. Perf container exit chain is zero; a separately observed native wait code is absent. |
| Earlier local measurement v1 | Cargo exited 101 during compilation; no tests executed. Source `da03589655c63cdce62a2b907696d8a60f33b802`, freeze `677acb3aa2a9604eea42ad2fb86e13380c3c29726677be22d180fa239ef50883`. |
| Corrected local measurement v2 | Five synthetic tests passed, exit zero, clean source `cd7cb5644b6ad54b47e3f684381e27f0a713b8f8`; this is not a native GC workload. Both red and green receipts and streams are retained. |
| Server admission v2 | Two release builds, five synthetic tests, 36 successful native invocations (12 warmups and 24 paired large executions); all 39 recorded phase exits zero. 363 indexed files, 10,085,889 uncompressed bytes, verified locally. Diagnostic only. |
| Cold-writer correction `e02ca4a590505e22be490334f53b34f4093475d9` | Separate benchmark-source correction: 14 CC policy/visibility benchmark-module profiles, 730 passed, zero failed, 14 ignored. Seven single-version and seven MVCC profiles; not full12. Original causal red and four targeted green cases are retained. |
| Earlier frozen49 campaign | 419 terminal attempts: 418 passed (392 warmups, 22 GC, four CC), one failed; one additional started attempt was interrupted without a terminal result. This campaign remains failed and incomplete. |

The failed campaign case was
`cc--wound-wait-file-optane-write-skew-w16-r2/000001`: native exit 101,
`cold writer restoration requires idle nonquarantined cohort`. The e02 benchmark
fix reuses the worker's existing state for its pair oracle; it retains the runtime
cold-restoration guard. Its causal reproduction and narrow qualification do not
complete or retroactively repair the old campaign. No new-source full12, full70,
NativePMem13 or full-matrix completion is claimed here.

## What the measurements establish

The paired runs compare uninstrumented frozen49 with instrumented cd7/b382,
using the preserved canonical recipe, CPU 0–7/node 0, Optane XFS DAX, fresh stores,
trial 1 and 64 completed transactions. Two counterbalanced large rounds are not
the campaign's three-repetition coverage. Offset Retained/Parallel API sums were
4.34–5.53% lower with instrumentation, whereas table Retained was 1.62–4.93%
higher. These are negative-overhead observations, **not an optimization benefit
or a correction factor**. Future cost probes need the same instrumented b382
baseline. Binary layout, scheduling and compiler effects remain possible causes.

For offset Retained/Parallel, the first recovered-snapshot child was
129.651–131.761 ms, enclosing almost the entire 130.369–132.484 ms first API call.
Its recovery, callback/PreparedCaptureCut and inventory subcosts are not yet
separated. Winning unavailable envelopes were 3.371–3.556 seconds, with
97.37–97.50% inside API calls and zero zero-slice polls. These envelopes end at an
open return; they are not independently measured lock lifetimes or queued
transaction latency. Nested child spans and overlapping whole-profile call
chains must not be added together.

[Astra's frozen steering memo](ASTRA-TRACE-STEERING.md) and
[Boyle's independent analysis](BOYLE-SOURCE-SPAN-REVIEW.md) retain the findings,
source hypotheses and unresolved attribution. [The paired summary](paired-summary.txt)
is the independent mechanical extraction. The profile's unwind/map warnings
limit stack attribution; an unresolved libc symbol is not an identified memmove
cause. Repeated catalog traversal and duplicate validation are hypotheses, not
proof of quadratic behavior or authorization to bypass any validation.

The next pure measurement was planned, not executed by this archive task:
split native recovery from the snapshot callback/PreparedCaptureCut/inventory,
measure cycle take/restore assignments and size, then refine finalization/closing
attribution. No cache, boxing, guard reuse or semantic optimization is represented
by these diagnostics.

## Source identity and durable bytes

The archive branch starts at cd7. It changes only this research directory;
candidate code and other worktrees are untouched. Raw reports, timestamps, paths
and HEAD fields are preserved, including old red receipts. The two measurement
identities are distinct:

- Frozen49 source-freeze SHA-256: `49f66ea3dc2f226ae6f7a3d79da3b23f7ac0312674d22e93866b5908f11fa236`;
  build manifest `1b364d2a52e9a7ffd8a7915486d62acda912da38027ccbaaec444f49ed15a868`;
  profile index `585a0502f7af9b3fcf3694f631c05f9248bc0f2f20d7690fa7a63711f7eb6582`.
- Instrumented cd7 source-freeze SHA-256:
  `b38265c0528b14859b7865504c648ef0663f8aca3b997468cb420753287eb318`;
  v2 evidence index `0d4e0726ff99e8bfa3c9f4ad2fd0494def100604d9f2fa0ced9d15edea95cc9b`.
  The supplied freeze also inventories external wasm-tools revision
  `048b5f89b4a1801ce24a7c2b470cc15d48d9ec2c` and its recorded status.

[ARCHIVE.json](ARCHIVE.json) inventories every compressed member with SHA-256 and
size, original index paths, immutable e02 Git provenance and the remote-only perf
file descriptor. [SHA256SUMS](SHA256SUMS) covers every other archive file. Bundles:

- `data/current49-profile.tar.gz`: original index plus all 16 indexed files.
- `data/admission-v2.tar.gz`: original index plus all 363 indexed files, including
  source inventories, build receipts, placement and raw native results.
- `data/paired-independent-analysis.tar.gz`: paired JSON/receipt and Boyle's
  checked JSON/CSV analyses. Paired text SHA-256 is
  `498e8bf4a1a6fe33f182356ec4547830982175b06609f5806b5b7131cdac07e6`.
- `data/local-synthetic-red-green.tar.gz`: both local attempts, original freezes
  and the JSON-expression fix patch; compile failure remains a compile failure.
- `data/e02-cc14-committed-proof.tar.gz`: 40 immutable research Git blobs from
  e02, including its 39-entry artifact manifest and nested 46-member raw archive.
- `data/failed49-campaign-ledger.tar.gz`: failed campaign summary and fixed
  two-event steering ledger; detailed failed-case bytes are also in the e02 bundle.
- `data/profile-index-export-error.tar.gz`: preserved metadata-export error,
  separate from the successful profile/container result.

All 379 indexed files were checked against original sizes/hashes. Every bundle
was reopened and all members byte-compared; e02's manifest and all 46 nested raw
members were checked too. Git attributes disable normalization here; staged and
committed Git blobs are checked against the same working bytes, including CSVs
inside bundles. The 52,763,720-byte `perf.data` remains remote-only at its indexed
path/SHA; no local perf data, binary or target-directory copy is claimed. Original
absolute cache paths remain provenance, not substitutes for the archived bytes.
