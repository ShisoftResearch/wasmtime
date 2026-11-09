# Carrier packing: actual finite TLC evidence

Checked 2026-11-09 against the frozen TLA, runner, and generated configurations
identified by the hashes below. Qualification is tied to those exact inputs,
not to a repository HEAD or runtime-code revision.

Verdict: the finite packing adaptation passes all nine safety searches, with
exhausted queues; eight completion cost witnesses, one recovery witness, and
fourteen deliberate unsafe controls reach their exact expected invariants.
No unexpected model counterexample remains. The README states the abstraction
and integration limits; this is not a Rust refinement or global optimality proof.

## Frozen run

Output directory: `/home/shisoft/.cache/wasmtime-gc-tlc/carrier-packing-final-byte-policy-20261109`.
`report.json` contains all commands, generated config hashes, input hashes, log
hashes, exit codes, state counts, and actual cost counters. Full TLC output and
counterexample traces are in the adjacent named `.log` files.
`independent-verification.json` records a separate verification of all inputs,
configs, logs, completion results, named failures, and raw trace cost counters.
The redundant repository Group1.cfg/Group2.cfg were removed after this run;
the frozen copies remain evidence of that run. Generated per-case configurations
are the primary reproducible inputs. TLA and check.py remain byte-identical to
the checked frozen copies; documentation is separately archived in final-source.
`RESULTS.md` is derived after the run and is not a checked model input.

| Frozen artifact | SHA-256 |
| --- | --- |
| CarrierPacking.tla | `87868f6f25f2283e79f5a2f721aca7f1f4d2089f40805de77c15ad5913e5c69d` |
| Group1.cfg | `20644e4a6861be37f699e7d3c0c2828c139c55f3e9c682f77310f1cdb6ab700d` |
| Group2.cfg | `3a22001bc380b625758283c3b8cd6d76cb738cfe711139764a7b12056ee456eb` |
| README.md | `c70b2603f11b4048d309fd69452b922ba9bfb42c937f76ba60808fba59670708` |
| check.py | `b7ebb695e89f9978e3a9c05a9cc70eaf2e5bfbe9dfe2efff6433a2be50d3ccad` |
| TLC jar | `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88` |
| report.json | `1d5987f34df93edfc03f285ebe6680b392de5e67273f0a528a6042256fda2549` |
| independent-verification.json | `e43514c9471fc813b87aa8f85bc0b7369f9d22beece1590e7861020831858838` |

## Actual output summary

TLC 2.19 (08 August 2024), one worker, fingerprint 0, seed 1. Safety runs exit 0.
Cost/recovery reachability witnesses intentionally exit 12, as do unsafe
controls; only the exact listed invariant is accepted. A nonzero queue for an
expected counterexample means TLC stopped at that witness, not a safety pass.

| Case | Generated / distinct / queued | Exit | Expected result |
| --- | --- | --- | --- |
| n4-g1 | 9516 / 5725 / 0 | 0 | No error; queue exhausted |
| n4-g1-cost | 141 / 91 / 0 | 12 | NoCompletedRun; appends=5, fences=15 |
| n4-g2 | 4562 / 2579 / 0 | 0 | No error; queue exhausted |
| n4-g2-cost | 121 / 63 / 0 | 12 | NoCompletedRun; appends=3, fences=9 |
| n6-g1 | 17490 / 10387 / 0 | 0 | No error; queue exhausted |
| n6-g1-cost | 197 / 127 / 0 | 12 | NoCompletedRun; appends=7, fences=21 |
| n6-g2 | 7933 / 4274 / 0 | 0 | No error; queue exhausted |
| n6-g2-cost | 167 / 85 / 0 | 12 | NoCompletedRun; appends=4, fences=12 |
| n6-g3 | 5422 / 2735 / 0 | 0 | No error; queue exhausted |
| n6-g3-cost | 173 / 71 / 0 | 12 | NoCompletedRun; appends=3, fences=9 |
| n5-g3-oversize | 8549 / 4332 / 0 | 0 | No error; queue exhausted |
| n5-g3-oversize-cost | 157 / 81 / 0 | 12 | NoCompletedRun; appends=4, fences=12 |
| n6-g6 | 4778 / 2619 / 0 | 0 | No error; queue exhausted |
| n6-g6-cost | 181 / 71 / 0 | 12 | NoCompletedRun; appends=3, fences=9 |
| n5-g5-oversize | 8549 / 4332 / 0 | 0 | No error; queue exhausted |
| n5-g5-oversize-cost | 157 / 81 / 0 | 12 | NoCompletedRun; appends=4, fences=12 |
| reject-malformed | 12282 / 7491 / 0 | 0 | No error; queue exhausted |
| recover-new-witness | 844 / 492 / 22 | 12 | NoRecoveredNew |
| early-ack | 10 / 9 / 6 | 12 | AcknowledgedWhole |
| skip-group-unchecked-seal | 1111 / 650 / 91 | 12 | NoLostFact |
| missing-closure | 730 / 487 / 30 | 12 | NoLostFact |
| partial-group | 37 / 20 / 8 | 12 | RecoveryWholeGroups |
| first-frame-only | 131 / 70 / 6 | 12 | RecoveryExactFrames |
| early-reclaim | 144 / 83 / 11 | 12 | NoLostFact |
| unchecked-scope | 844 / 492 / 22 | 12 | AuthorityScope |
| unchecked-batch | 844 / 492 / 22 | 12 | AuthorityScope |
| unchecked-ordinal | 844 / 492 / 22 | 12 | AuthorityOrdinals |
| unchecked-sequence | 844 / 492 / 22 | 12 | AuthorityOrdinals |
| unchecked-digest | 844 / 492 / 22 | 12 | AuthorityDigest |
| unchecked-counts | 844 / 492 / 22 | 12 | AuthorityCounts |
| unchecked-keys | 844 / 492 / 22 | 12 | AuthorityKeys |
| unchecked-frame-tail | 872 / 498 / 22 | 12 | AuthorityFraming |

The byte-only six-fact case is 4+2 frames: three appends and nine fences
including the seal, versus seven appends and twenty-one fences for singleton
groups over the same facts. The byte-only oversize fixture is 1+1+3 frames:
four appends and twelve fences including the seal. Each record retains all
existing three flush/fence pairs; initialization and retry costs are excluded.

## Compressed handoff

Final source, documentation, generated configurations, raw logs, reports, and
per-file hash index are archived in:
[evidence/evidence.tar.gz](evidence/evidence.tar.gz).
The adjacent [handoff.json](evidence/handoff.json) records the archive SHA-256,
index SHA-256, and final source hashes. [index.json](evidence/index.json) lists
every archived input/output hash. TLC state
databases are excluded; complete text outputs and counterexamples are included.
The earlier first-model run remains at
`~/.cache/wasmtime-gc-tlc/carrier-packing-first-20261109/`.
