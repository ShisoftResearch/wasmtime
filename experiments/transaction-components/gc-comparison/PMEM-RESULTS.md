# Native PMem qualification on Optane

Completed 2026-11-11 at 08:14:28 UTC on `192.168.89.253`. All 13 required
invocations passed: two regular fixture regressions, five real-fsdax checks,
and six sized mixed object/linear stress runs. Raw commands, hashes and outputs
are in [pmem-results](pmem-results/metadata.json) and
[the result ledger](pmem-results/results.json).

The native mapping asserted `RequireDaxPmem`, `X86Clwb`, and a 64-byte cache line.
It flushed ordinary and unaligned boundary ranges, including the last byte of
the mapping, then compared all 4,096 bytes after reopen. Commit/reopen, growth,
initial zero capacity and retired object-chunk reuse also passed. The static
disassembly contains CLWB/SFENCE instruction sites. GDB was unavailable, so
`debugger_execution_witness` is **false**; static presence is not an instruction
execution trace or count. No CLFLUSH/CLFLUSHOPT fallback was added.

| Requested per-root budget | Runs | Object rate, MiB/s | Linear rate, MiB/s | Object recovery, seconds | Linear reopen, seconds |
| --- | --- | --- | --- | --- | --- |
| 256 MiB | 3 | 274.9–300.2 | 473.7–484.0 | 0.058–0.066 | 0.018 |
| 4 GiB | 3 | 244.5–248.3 | 477.4–481.8 | 0.931–0.947 | 0.346–0.349 |

These are the stress helper's reported rates, not media bandwidth. The budget
splits into 45% object data, 45% linear data and headroom; framing/reserves and
PID-dependent sizing affect actual amounts. Every expected object ID/count was
checked, plus selected object/linear payload samples. Object recovery uses a
snapshot of the live log; linear storage explicitly reopens. This is not an
exhaustive payload comparison, cold-cache measurement or physical power cut.

## Fixes and reproducibility

The qualified runtime base is `8795edc61a`, with test-only patches from
`b001da24cb` and `a0c90b6b73`, and root dependency patch declaration
`47b32b8a22`. The two source-file hashes, root manifest/lock hashes, binary hash,
compiler, exact command and XFS-DAX mount UUID are recorded in metadata. This
qualifies the existing native PMem paths separately from subsequent GC changes;
repeat relevant checks on the final benchmark source before final timings.

Earlier failed attempts are retained rather than overwritten:

- `pmem-results-initial-missing-json-patch`: portable locked build exposed a
  missing `json-from-wast` workspace patch declaration; the manifest was fixed.
- `pmem-results-initial-lazy-winner-cache`: the chunk-reuse fixture queried a
  lazy winner cache as though it were eagerly populated. It now explicitly
  materializes the expected selected object and still verifies retired-ID
  rejection, chunk reuse and generation advancement.
- `pmem-results-stale-timestamp`: deterministic archive timestamps made Cargo
  reuse the old test artifact. The runner now touches verified extracted source
  files and runs the newly added regular chunk-reuse test before hardware tests.
  Its exact-test guard rejects an old binary that lacks that regression.

The stress inventory fixture also uses the full explicit writer-ID inventory
instead of a single ID, preserving exact recovered counts and sample checks.
All owned test files were removed; unrelated existing PMem data was untouched.

This evidence does not establish a checked native-PMem/three-GC public adapter.
The previous GC timings use FileBacked on XFS DAX. Their backend and these
CLWB-qualified internal paths remain distinct in the all-component report.
