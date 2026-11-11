# Staged GC A+B+C — full12-v3 PASSED

Actual full12-v3 qualification completed `2026-11-11T17:33:50.463674+00:00`: **29,212 passing executions,zero failed,253ignored,zero filtered**. All12 regular library profiles passed unfiltered, exited0 and reported source unchanged. All24 pre/post manifests are byte-identical to the initial capture. See [the final ledger](ledger-v3.json) and [all12 profile counts/durations/hashes](full12-v3-profile-counts.csv).

| Checkpoint | Actual outcome |
| --- | --- |
| Compile-v1 |99diagnostics; process exit **UNRECORDED**, no tests executed |
| Compile-v2 |Actual exit0/source unchanged, no-run; no tests executed |
| ABC full12-v1 |Red, three completed profiles then explicit group SIGINT/code130; interrupted profile counts remain absent |
| ABC full12-v2 |Full red:29,211passed/1failed/253ignored/0filtered |
| ABC full12-v3 |Full green:29,212passed/0failed/253ignored/0filtered |

The raw v3 report retains HEAD `6db563d46e3d735406c7575bbf5cc20c78fc9bd0`, original timestamps and absolute paths. Captured input SHA256 is `00e06c699e9d0c216219f6c4c38fe0b7ccf8c80d10850990d62a30683b90b578`. All2,746 native input Git blobs and both recorded runner Git blobs independently match source commit `356843f2e4bde3a240a21ad6bc07ad3fddbfd80a`: [mapping receipt](commit-input-match-v3.json). The later commit is recorded separately, not substituted into raw HEAD.

Allseven exact prior `(profile,test)` failure observations are now actually `ok`: [reconciliation](prior-to-v3-observations.csv). This includes two observations from the interrupted v1 profile, which remain distinct from completed failure totals. Original compile receipts, red runs, interruption note, complete fixed-window EEXIST body and exact four reviewed patches remain unchanged in [the historical ledger](ledger.json) and [historical repair narrative](README-red-checkpoints.md). The historical VMA occupant is still unknown; no skip,retry,new-address fallback or retrospective occupant claim qualifies the run.

[V3's39 byte-preserving gzip artifacts](artifacts-v3.json) contain report,12logs,initial+24input manifests and progress. [Earlier artifacts](artifacts.json) remain intact. `SHA256SUMS` covers the entire archive. Gzip/mtime0 decompression, raw log hashes, last parent summaries and Git filter output were checked; actual staged/index-byte comparison remains for parent after staging. No raw HEADs were rewritten and no source edits,Cargo or remote executions were performed for archiving.

This is functional qualification, not a latency pass, strict moving bound or full Optane campaign qualification. Those measurements and remaining release gates are separate. No unresolved historical failure was erased to obtain green.
