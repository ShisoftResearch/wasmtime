# Guard A — native full12 green, early diagnostic unresolved

A's full unfiltered regular library qualification passed all12 profiles: **28,828 passing executions,zero failed,253 ignored,zero filtered**. Every profile exited0 with source unchanged, and all24 pre/post manifests are byte-identical to input `7ba929b7f28f7c02f4c9edf2f3c5569706b9eadaf99bbefc383e0d056186e212`. [Native profile counts](native-profile-counts.csv) and [the ledger](ledger.json) record the actual result. The original report bytes match the durable deployment copy and remain unchanged, including raw HEAD `a79c6504ec459964497c4510d621d703195af38f` and original timestamps/paths.

Recorded A source commit is `67d00260044df70c82d3f6e57447ed732460ae39`; reviewed source-freeze SHA256 is `98c28de8506621b0254bd1ac90e4fea20b4701370d415341c322c68961e432f2`. Every captured native input hash matches that A freeze's file map. This metadata comparison does not audit or qualify the current B or combined B+A source.

The early Optane diagnostic separately passed all12 cases (six128-node warmups, six4096-node measurements), using lockbased/single-version table+offset × three collectors, natural mutating/64commits/4096log blocks, CPUs0–7/node0. One trial per measured case gives:

| Addressing | Collector | API maximum, ms:00fc → A | Unavailable-window maximum, ms:00fc → A |
| --- | --- | ---: | ---: |
| offset | reference | 618.489 → 619.555 | 618.489 → 619.555 |
| offset | retained | 340.960 → 344.062 | 3472.278 → 3506.872 |
| offset | parallel | 214.461 → 216.123 | 3695.770 → 3707.601 |
| table | reference | 285.167 → 286.736 | 285.167 → 286.736 |
| table | retained | 46.908 → 46.744 | 622.296 → 624.431 |
| table | parallel | 46.559 → 46.134 | 662.765 → 669.261 |

All measured changes versus00fc are within about±1%. These single-trial differences do not establish a statistical or causal improvement; latency remains unresolved and **full campaign stays HOLD**. [Original exact-nanosecond comparison CSV](comparison.csv), raw comparison JSON and every attempt's output/placement evidence are preserved. Aggregate timing counters overlap; peak-call details describe only that API call, not the whole unavailable window.

`remote-identity.json` preserves actual machine/source/binary hashes and all twelve native exit codes0. It explicitly does not record a separate top-level operator exit code; none is invented here. The two diagnostic binaries remain remote; local binary rehashes are not claimed. Full70 builds, new-source NativePMem13 and final release remain unsatisfied by this early diagnostic. Native qualification, file-backed XFS/DAX measurements, native PMem instruction qualification and power-cut durability are separate claims.

[Artifact index](artifacts.json) lists original paths, byte counts and raw/gzip SHA256 for copied A metadata,12native logs+manifests,12diagnostic attempts,build/freeze/operator/remote identity and original progress. Gzip/mtime0 decompression and checksums were verified; raw report HEADs were not rewritten. Scoped attributes preserve byte-exact CSV data. Current Git filter output was checked; the parent must still compare actual staged/index blobs after staging. No Rust, Cargo, oracle, runner, B source, A worktree or remote changes were made for this archive.
