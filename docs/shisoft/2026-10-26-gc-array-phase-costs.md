# Schema-5 large-array phase attribution

Pinned binary SHA-256: `70aa05637fcd20f3c019bd5ef41ab0cb4f8993cc126421ce3403577db2561238`. Default lockbased build; no transaction-mvcc feature. The earlier schema-4 matrix used MVCC and a different binary: this is not a matched-build speedup comparison. No runtime optimization or source edits were made in this execution lane; no Cargo invoked.

Outcome: {'status': 'complete', 'cells': 3, 'measurement_rows': 9, 'scenario_summaries': 3, 'process_wall_seconds': 119.1065972391516}

Sequential fresh-process cells at 32/128/512 nodes; arrays contain 16x as many slots. Seed 1, rounds 3, one setup GC. Configuration, source-at-pin tracked patch/status, original path/stat, focused ledger, frozen harness/validator, command arrays and environment overrides are retained. Hash identifies the pinned executable; build commit is not inferred from execution-time HEAD.

Compiled relevant features: `std, runtime, cranelift, wat, gc, gc-copying, gc-drc, gc-null, transaction, transaction-cc-lockbased`. Full compiled feature enumeration is null.

Storage is /tmp tmpfs. GC-call and whole-scenario application requests are separate, not device traffic. Retirement history remains unbounded.

| Nodes | Array slots | Process s | Validation s (11 passes) | Validation % of run | Seed s | Measured GC s | Setup GC s | Open s (3) | Guest calls | Process HWM MiB |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 32 | 512 | 0.779 | 0.632 | 81.74 | 0.007 | 0.060 | 0.017 | 0.030 | 11297 | 75.19 |
| 128 | 2048 | 7.827 | 7.440 | 95.13 | 0.013 | 0.184 | 0.059 | 0.095 | 45089 | 75.63 |
| 512 | 8192 | 110.500 | 106.396 | 96.29 | 0.075 | 2.740 | 0.898 | 0.350 | 180257 | 77.52 |

| Nodes transition | Slot growth | Validation growth | Guest-call growth | Process growth | Seed growth | Measured GC growth |
|---|---:|---:|---:|---:|---:|---:|
| 32 -> 128 | 4.000x | 11.778x | 3.991x | 10.048x | 1.963x | 3.081x |
| 128 -> 512 | 4.000x | 14.300x | 3.998x | 14.118x | 5.706x | 14.907x |

`summary.json` retains setup/round/scenario/run timings and a flattened disjoint accounting whose leaves sum exactly to reported run elapsed. GC API time is nested in collection-wrapper time. Full wrapper overhead, setup GC, storage opens, validation and seed are distinct. Run timing excludes its own completion emission and process teardown; external process wall time includes them. Do not add nested totals.

Validation includes export lookup, guest entry/exit and all transactional reads/checks. Slots and successful guest calls are directly counted; there are no per-element timers. Source inspection found whole-payload acquisition in transactional array-element reads. Phase attribution can identify validation as expensive, but does not isolate decoding/cloning, transaction overhead or other work within that phase. No measured clone count or clone-byte attribution is claimed.

HWM is maximum sampled whole-process cumulative VmHWM, including engine/module setup, seeding, GC, validation and reopen. Each size uses a fresh process. It is not a GC-component or allocator peak. Device bytes, GC-component peak, live/free byte counts remain null. Temporary images are removed by the unchanged harness.

Artifacts: pinned binary and `binary-manifest.json`; copied focused validation evidence and frozen source/reader; each cell ledger/log/command JSON; `execution.log`, `outcome.json`, `summary.json`, `phases.csv`, source-start/end status+tracked patches, scripts and SHA256 manifest.
