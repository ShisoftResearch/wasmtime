# Native qualification

Runtime implementation commit: `494cc3ee4d`; model/audit archive commit:
`5f4450645b`. The recorded runs preceded these commits and contain exact dirty
source hashes; committing changed no tested Rust contents.

The completed implementation matrix is recorded in
[completed-qualification-manifest.json](../measurements/completed-qualification-manifest.json).
It ran 924 passing test executions across nine builds, with zero failures:

| Build | Passed | Ignored |
| --- | ---: | ---: |
| Both collectors, table | 101 | 4 |
| Both collectors, offsets | 101 | 4 |
| Both collectors, table + MVCC | 104 | 4 |
| Both collectors, offsets + MVCC | 104 | 4 |
| Retained only, table | 97 | 2 |
| Retained, moving offsets | 107 | 5 |
| Retained, moving offsets + MVCC | 108 | 5 |
| Parallel only, table | 101 | 3 |
| Parallel only, offsets | 101 | 4 |

These are filtered library tests, not the complete repository suite or 924
unique test functions. Ignored entries include manual timing tests and process
helpers. Parent tests invoke the relevant crash helpers. The filters include
repeated process-exit recovery, retained cuts/source validation, direct
relocation, native copy/control proofs, root inventories, private preparation,
late writes/aborts, MVCC history, automatic pressure, volatile sweep and bounded
heap invariants. Exact commands, names, full logs, Rust version, machine and
filesystem metadata, source hashes, and unchanged-source checks are archived.

[Six alternative concurrency-policy runs](cc/results.json) contribute 30 passing
executions, zero failures. They cover closing preparation/read-only stamp
stability and the applicable certification/commit-conflict tests. They precede
the final private-F admission refinement; the read-only commit code is unchanged
by that refinement. The profile's default lock-based policy is covered by the
nine-build matrix. [Six record-cell tests](../measurements/record-cell-tests.json)
separately exercise generation exhaustion, hole reuse and stale handles using
the exact qualified table binary.

[Production library checks](production/results.json) pass for offset+MVCC,
parallel-only offsets, and a build with no persistent collector. The first
production check exposed a missing explicit `TypeLayoutRegistry` import in
`retained_closing.rs`, masked by test imports. The import was corrected and all
three checks rerun successfully. The original failed log/result are retained
with a `missing-import-` prefix; they are development evidence, not a final
failing configuration.

Scoped Rust formatting and `git diff --check` pass. Repository-wide formatting
also reports pre-existing differences outside this work; those files were not
reformatted. Native qualification does not establish a latency bound, physical
power-loss behavior, or simultaneous mutating execution in multiple Stores.
Timing is recorded separately in [measurements](../measurements/README.md).


Earlier native milestones remain preserved: `final-qualification` has 910
successful executions before root memoization/authentication changes;
`alias-qualification` has 608 across six related builds after memoization.
`root-admission-qualification` records a missing test import, corrected before
native execution. The `-fixed` development run exposed an overstrong test
expectation that a fresh root-validation error should invent pending admission.
Source inspection and the seven-case latch refinement confirmed the existing
safe behavior: fresh application admission is preserved before any collection
starts; a pending cycle stays closed. The final test checks both paths and
successful retry. No runtime latch was added to make the test pass.

The completed matrix also checks a host-only persistent root and its child
(values 10/7) through closed F handoff, and a bad physical source that cannot
advance the durable proof. Fresh validation failure and pending-cycle failure
have separate admission assertions. These checks run for both available
collectors, including the moving-offset retained build.
