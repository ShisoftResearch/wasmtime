# Selected-C native checkpoint v6

The parent-run TABLE nonmoving full regular library suite passed: **2,232 passed,
0 failed, 23 ignored**, in 42.99 seconds. All 11 new selected-C tests passed.
This is the prewrapper v6 checkpoint; final wrapper v7 integration and offset/MVCC
profile qualification remain pending.

The selected tests cover actual one-byte bootstrap reads, pure seal reduction,
large unique roots and carried origins, floor/namespace and obsolete-copy
conflicts, no-C/incomplete results, newest-invalid-head rejection, all-version
ordinary conflicts, valid ordinary/born suffixes, provisional abandoned endpoints,
oversized envelopes, every closed resume mode and missing required tails, and
provisional PGC role/epoch checks. Carrier canonical hashing also consumes the
byte allowance; physical reads are counted independently and stay within it.

The implementation preserves replay preparation builders, shared Arc inventories
and getters, canonical binary-search stream lookup, and per-publisher synchronous
API semantics. Its private nonmoving closure completes all semantic gates before
constructing a validated bundle.

Moving/rebind retains the existing synchronous selected-C implementation and valid
format support. Its unbounded preparation cost is an explicit performance residual.
The full supported component matrix must still include moving configurations.
No whole-feature boundedness or measured latency GO follows from this checkpoint.

The compile and test logs were inspected and archived without running Cargo in
this lane:

- [Compile log](selected-c-native-v6/compile.log.gz), originally
  `/tmp/gc-offset-pause-helper-checkpoint-table-v6.log`.
- [Full test log](selected-c-native-v6/tests.log.gz), originally
  `/tmp/gc-offset-pause-library-table-prewrapper.log`.
- [Post-test receipt and log hashes](selected-c-native-v6.json).

The [source review](SELECTED-C-SOURCE-REVIEW.md), model GO receipts and their frozen
hashes remain unchanged. This separate post-test receipt does not certify later
shared-worktree edits, allocation/error-discard latency, or the final wrapper.
