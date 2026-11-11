# Candidate native checkpoints — PASSED full12-v3

Latest actual qualification: **all12 unfiltered regular library profiles passed**, with **28,792 passing executions, zero failures,253 ignored and zero filtered**. Every profile exited0 and reported source unchanged; all24 pre/post input manifests are byte-identical to the initial capture. See [the final ledger](ledger-v3.json) and [per-profile counts, durations and hashes](full12-v3-profile-counts.csv).

| Checkpoint | Passed executions | Failed | Ignored | Filtered | Outcome |
| --- | ---: | ---: | ---: | ---: | --- |
| [V1](ledger.json) | 28,690 | 49 | 253 | 0 | Failed, preserved |
| [V2](ledger-v2.json) | 28,742 | 2 | 253 | 0 | Failed, preserved |
| [V3](ledger-v3.json) | 28,792 | 0 | 253 | 0 | Passed |

All51 exact `(prior checkpoint,profile,test)` failure observations from v1/v2 are actually `ok` in v3, with no absent or renamed substitutions: [reconciliation](v1-v2-to-v3-native-observations.csv). [Repair history](REPAIR-HISTORY.md) distinguishes the fixture and functional polling changes from runtime semantics; both red runs retain their original raw failure bodies and identities.

The tested input manifest SHA256 is `7cf381bd4548643e41231f01f13ea776cf145a773b7bc534450a0f519246ddd3`. All2,736 recorded inputs match the exact Git blob bytes in source commit `fabbd9be5ff652cb6cb39999f14ce5a233c1ffbb` and current working files: [independent mapping receipt](commit-input-match-v3.json). Raw report HEAD remains `6e3a9cd8c637fa970601e687e76f4ce8ffe2e007`; it was not rewritten to the later commit. Original timestamps and absolute paths are preserved.

[V3's39 gzip artifacts](artifacts-v3.json) preserve report,12logs,initial+24input manifests and progress byte-for-byte. [V1's41 artifacts](artifacts.json), including18-error compile-v1 and45.29s successful no-run compile-v2, and [V2's39 artifacts](artifacts-v2.json) remain distinct. Compression is deterministic gzip/mtime0; decompressed bytes and all SHA256 checks were verified. `SHA256SUMS` covers the complete evidence directory.

Parent separately reports87 Python checks passed (39benchmark+13qualifier+35oracle) and formatting checks passed. These are actual tool receipts without saved raw logs, not native executions or synthetic artifacts. Ignored tests did not run. This captured Wasmtime input qualification does not establish a complete external dependency/toolchain freeze, isolated GC pause, Optane performance, or power-cut durability. Earlier green baseline and remote9aff remain separate historical evidence.
