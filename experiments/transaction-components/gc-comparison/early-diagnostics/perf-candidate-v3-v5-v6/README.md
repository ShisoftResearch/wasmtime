# Candidate-v3 perf V5/V6 — diagnostic callchains only

| Attempt | Recording outcome | Native graph/reopen checks | Samples | Lost samples |
| --- | --- | --- | ---: | ---: |
| V5 | Failed to produce a usable profile | Passed, native exit0 | 0 | Not reported |
| V6 | Usable diagnostic profile | Passed | 4,120 | 0 |

V5's perf process also exited0, but offline reports said the data had no samples. Its metadata records a forked wrapper instead of the intended exec path. Preserve this as an operator/profile failure, not a benchmark correctness failure or successful profile. V6 is a separate capture using the corrected exec wrapper; no V5 raw record was overwritten or reclassified.

Both captures used the frozen source SHA256 `00fc0cc7f33028db29b615b483d31defcf64d289a50ecdacb34d9eafeb8b80eb`, offset binary SHA256 `767487f8f533ead51689b25600ad0f26f109305a909dd2cb63d47247ac47e33d`. They profile the earlier candidate-v3 source, **not A or B implementations**. The matched recipe was lockbased/single-version/ordinary offset Retained, distinct4096, natural mutating,64commits,4096log blocks, CPUs0–7/node0 on file-backed Optane DAX. Sampling used199Hz `cycles:u`, DWARF stacks16384bytes, per-thread mode. Full commands, source/binary verification receipts and placement text are archived unchanged.

V6's [whole-profile groups](raw/v6/hot-callchains.json.gz) and [final-observation visible stacks](raw/v6/final-observation-hotchains.json.gz) retain their original scope. FinalCaptureObservationCursor appears in206samples and6.974% of whole-profile sampled user-cycle periods; storage coordination appears in2.509%, the user-space fstat chain1.272%, and FinalControlCapture0.508%. These are overlapping inclusive observations, not disjoint percentages or percentages of a particular pause. The final-observation subreport still uses the whole-profile denominator. No exact maximum unavailable window is attributed by this sample set.

Overlapping-map/unwind warnings, HYBRID_TOPOLOGY messages, unknown frames and truncated outer stacks are preserved in stderr and reports. Zero lost samples does not repair incomplete unwinds. `cycles:u` excludes kernel execution, so it does not measure fstat's kernel cost. Zero sampled occurrences do not prove zero work. Profile instrumentation affects execution; these captures do not establish timing ranks or a performance pass. **Full campaign remains HOLD.**

The full V6 perf.data remains remote only:68,880,744bytes, SHA256 `27a6dc4068f92727543a8efe88fb8fb66f5413c17fa737d9f3405d00cc6cd4f1`. V5's remote-only61,036-byte file is separately recorded in [the ledger](ledger.json). No full perf.data or binary is present here, and their hashes are recorded remote verification evidence, not local rehash claims. [The source00fc/native12 prerequisite archive](../candidate-v3-optane-v1/README.md) remains separate from this profiling result.

[artifacts.json](artifacts.json) records exact local source paths, byte counts and raw/gzip SHA256 for every copied small artifact. Compression uses gzip/mtime0 and was checked byte-for-byte. `.gitattributes` disables text conversion for this directory. `SHA256SUMS` records intended bytes; current Git filter output was checked, but actual index/blob verification remains required after staging or committing. No native/source/model edits, Cargo, perf or remote commands were run for archiving.
