# Offset forwarding-chain native verification

Source: `d81419710e718a827b0bb3d31be05eebf63bc2e7` on
`research/offset-forward-chain-2026-11-11`. Nine frozen correctness runs passed.
Before and after each run, the runner checked HEAD and that native source/test
paths were clean. Later documentation commits do not change this tested code.

| Run | Passed | Failed | Existing ignores |
| --- | ---: | ---: | ---: |
| library-offset-mvcc | 2678 | 0 | 25 |
| library-offset-single | 2510 | 0 | 24 |
| library-table-mvcc | 2476 | 0 | 25 |
| library-table-single | 2332 | 0 | 24 |
| native-nonmoving-single | 10 | 0 | 0 |
| native-nonmoving-mvcc | 11 | 0 | 0 |
| native-moving-single | 9 | 0 | 0 |
| native-moving-mvcc | 10 | 0 | 0 |
| compiler-identity | 1 | 0 | 0 |

Total: **10,037 test executions, zero failures**;
98 ignored instances across profiles. These counts include
repeated tests in different configurations, rather than distinct test cases.
No new ignores were added.

Persistent offsets use one physical version chain for addressing and snapshot
selection. Object-table mode retains its ordinary MVCC histories. The former
whole-graph update closure and old moving format reader are removed.

The native integration target covers unchanged parent/root records, aliases,
structs/arrays/cycles, two-Store old/new snapshots, aborts around checkpoints,
source retirement, and repeated reopen. Separate moving runs retain existing
feature availability. Full library runs include the new public historical-E
case: original LP/body retirement, three moves with two consecutive member-backed
copies, authority renewal, multiple cold opens, and tracing completion.

The [JSON receipt](qualification.json) contains exact command arrays, compiler
version, source commit, wall times, counts, source-stability checks and log hashes.
Each `*.log.gz` file contains its original raw output; both compressed and raw
SHA-256 values are recorded. Wall times include compilation and are diagnostic
verification timings. Reproduction starts from the recorded code commit and uses
the receipt's Cargo features/targets; adapt its cache path for another machine.

The [implementation log](../2026-11-11-offset-forward-chain-implementation.md)
retains failed development runs, corrections and scoped acceptance results.
[Model evidence](../offset-forward-chain-model/README.md) and
[selected-member review](../offset-forward-chain-model/selected-member-copy/NATIVE_AUTHORITY_REVIEW.md)
record the checked finite cases and native source bindings.

These checks use local file-backed storage. Existing subprocess crash tests
remain separate from hardware power-loss testing. The particular unchanged
nonmoving carry between member-backed E copies has model/source coverage; that
carry is not part of the new public native three-move fixture. Moving keeps its
existing quiescent admission, and these results establish no total pause bound.
The Optane campaign remains on its earlier frozen source; these are correctness
results for the new chain.
