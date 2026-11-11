# Step 10 final results: GO

Final run: 2026-11-10. All 36 cases matched. Nine exhaustive safe checks explored 404,019 distinct states. Thirteen fault controls and fourteen witnesses reached their exact expected invariant.

GO applies to Linux FileBackedMemory, record length >32768, <=4096-byte original writes, a successfully synchronized per-token prefix, and <=32768-byte logical body-sync requests. The finish suffix is synchronized before any tail mutation. No Rust edits or commits were made.

Frozen runtime HEAD: `9e2d9fab4b9f1eced8f27220b6c36b12a00c37ea`. Individual source hashes and snapshots are in `evidence-final`.

| Case | Expected result | Generated / distinct states | Matched |
| --- | --- | --- | --- |
| SafeCrossing | No violation; empty queue | 1985 / 613 | yes |
| SafeTwoWindows | No violation; empty queue | 3454 / 1049 | yes |
| SafeExactMultiple | No violation; empty queue | 2695 / 827 | yes |
| SafeRatio8 | No violation; empty queue | 24608 / 5471 | yes |
| SafeReuse | No violation; empty queue | 5280 / 1654 | yes |
| SafeSmall | No violation; empty queue | 864 / 297 | yes |
| SafeDax | No violation; empty queue | 1310 / 446 | yes |
| SafeOtherFile | No violation; empty queue | 1310 / 446 | yes |
| FaultSkipEarlier | PrefixSound (expected violation) | 91 / 52 | yes |
| FaultAdvanceFilled | PrefixSound (expected violation) | 138 / 76 | yes |
| FaultFlushBacklog | WorkBound (expected violation) | 138 / 76 | yes |
| FaultStrictCrossing | ReturnedBound (expected violation) | 91 / 52 | yes |
| FaultSkipSuffix | TailOrdered (expected violation) | 1330 / 429 | yes |
| FaultReadback | TailOrdered (expected violation) | 1501 / 463 | yes |
| FaultFinishAck | FinishAcknowledged (expected violation) | 1705 / 529 | yes |
| FaultCertificate | CertificateSafe (expected violation) | 1708 / 532 | yes |
| FaultRetire | SourceRetained (expected violation) | 1766 / 545 | yes |
| FaultReuse | ReuseRequiresRefresh (expected violation) | 26 / 19 | yes |
| FaultStaleToken | NoStaleToken (expected violation) | 213 / 110 | yes |
| FaultDaxGate | UnchangedPaths (expected violation) | 8 / 7 | yes |
| FaultSmallGate | UnchangedPaths (expected violation) | 8 / 7 | yes |
| WitnessComplete | WitnessComplete (expected violation) | 1854 / 574 | yes |
| WitnessExactMultiple | WitnessExactMultiple (expected violation) | 2434 / 744 | yes |
| WitnessCrossing | WitnessCrossing (expected violation) | 138 / 76 | yes |
| WitnessDirtyCrash | WitnessDirtyCrash (expected violation) | 12 / 11 | yes |
| WitnessWindowLoss | WitnessWindowLoss (expected violation) | 93 / 54 | yes |
| WitnessSuffixLoss | WitnessSuffixLoss (expected violation) | 1332 / 431 | yes |
| WitnessTailLoss | WitnessTailLoss (expected violation) | 1626 / 507 | yes |
| WitnessFenceLoss | WitnessFenceLoss (expected violation) | 1705 / 529 | yes |
| WitnessCertificateLoss | WitnessCertificateLoss (expected violation) | 1862 / 578 | yes |
| WitnessReuse | WitnessReuse (expected violation) | 3844 / 1223 | yes |
| WitnessPartialEarlier | WitnessPartialEarlier (expected violation) | 91 / 52 | yes |
| SafeByteBounds | No violation; empty queue | 589824 / 393216 | yes |
| WitnessByteCrossing | WitnessCrossing (expected violation) | 393214 / 393214 | yes |
| WitnessPageExpansion | WitnessExpanded (expected violation) | 368645 / 368645 | yes |
| WitnessTransientBacklog | WitnessTransient (expected violation) | 368650 / 368650 | yes |

Witness invariants negate reachability: an expected violation establishes the named reachable state. Fault controls run deliberately weakened protocols. All safe configurations retain every safety invariant.

## Concrete bounds and failure witnesses

- Page expansion: 32768 logical bytes, offset 1, 4096-byte pages => 36864 bytes of page coverage.
- Transient backlog: pre-increment residual 32767 plus 4096 copied bytes => 36863; sync 32768 and leave 4095.
- Earlier partial: syncing from the latest increment instead of the synchronized prefix leaves an earlier dirty byte outside the guarantee; `FaultSkipEarlier` violates `PrefixSound`.
- Suffix acknowledgement loss: body can be fully durable with old tail still 0; token is poisoned and no certificate exists.
- Tail acknowledgement loss: new tail may be durable, but no certificate or retirement is allowed.
- Final-fence acknowledgement loss: raw finish remains unsuccessful even after durable body/tail.
- Certificate acknowledgement loss: recovery validates/reinstates durable certificate authority before installation; source remains retained until then.
- Reuse: old dirty scratch survives abandonment/refresh, then a second epoch overwrites and synchronizes every destination byte before successful finish.

## Native correspondence

| Source | Relevant functions | Obligation |
| --- | --- | --- |
| `vm/memory/tmemory/block_region/gc_copy.rs` | `RawCopyReservation`, `gc_write_copy_extent` | Add synced prefix; retain <=4 KiB increments and token identity/poisoning |
| same | `gc_finish_copy_extent` | Suffix sync before tail write; retain tail flush/fence and acknowledgement |
| same | reserve/drop/rebuild functions | Retain existing-header/fresh-allocation fences; drop plus successful refresh before reuse |
| `vm/memory/tmemory/block_region.rs` | `flush_bytes`, `file_backed_flush_range`, `flush_file_backed_mapping` | MS_SYNC guarantee and page-expanded range |
| `transaction/persist/gc_copy.rs` | `copy_in_region`, `verify_gc_copy_step`, `finish_in_region` | Original copy bounds, complete readback, private reservation, unpublished proof until finish |

These are source-level correspondences, not a machine-checked extraction of Rust. Existing certificate implementation, readback CRCs, pin/lease authority, and allocation atomicity remain assumptions and are not replaced by the model.

## Tool and archive provenance

TLC 2.19 (08 August 2024, revision 5a47802), four concurrent processes, one worker each, `-seed 1 -fp 0 -Xmx512m`.

TLC jar SHA-256: `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.

```text
openjdk version "25.0.5.0.3" 2026-10-24
OpenJDK Runtime Environment (build 25.0.5.0.3+1-1-26.04.1-Ubuntu)
OpenJDK 64-Bit Server VM (build 25.0.5.0.3+1-1-26.04.1-Ubuntu, mixed mode, sharing)
```

All executed inputs, native-source snapshots, Java/JAR identity, per-case commands and full compressed traces are frozen. Source bytes stayed unchanged during the final run. All hashes and the decompressed log hashes were verified before packaging. Draft scratch has been removed.
