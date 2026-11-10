# Transaction component backlog

The immediate deliverable is the
[component contract and selection interface](2026-11-09-transaction-component-selection.md).
The items below remain open. They are not additional prerequisites for writing
that interface, and their presence does not claim an agreed expansion of thesis
scope.

| Priority | Work item | Completion evidence |
| --- | --- | --- |
| Next | Replaceability demonstration | Add or substitute one agreed component through its defined port; show the application and unrelated implementations remain unchanged. A second collector is a candidate, not yet implemented or mandatory. |
| Next | Flexibility overhead evaluation | Matched configurable and specialized builds with identical semantics, algorithm, storage, compiler settings and workload. Inspect dispatch/inlining in generated code; use repeated measurements and an agreed performance criterion. |
| Next | Advisor walkthrough | Review component responsibilities, selection time, compatible combinations and the single-collector limitation; agree the thesis dimensions and Wasmtime/Virgil scope. |
| Later | Qualification of the full selected component matrix | Exercise all seven CC policies with both visibility modes and intended backends, through the new setup facade; record per-cell results and unsupported cases. Existing benchmark coverage and two GC suites do not make every cell newly qualified. |
| Later | Persistent Wasm extension specification | Define the module-entity persistence matrix, encodings, imports/exports, initialization, type/layout identity, and rejected cases. |
| Later | Shared-module A+B then A+C | Specify and implement shared roots/types/code/table binding, then demonstrate sequential use of the same store by both compositions. Same-module reopen is the current checked contract. |
| Later | Additional engine binding | Implement equivalent logical ports in an agreed OCaml/Wizard adapter or extract a shared library. Verify semantics rather than copying engine-specific state structures. |
| Conditional | Additional persistent collector | Select a concrete experimental question and implement the full lifecycle/authority contract. Another scheduling mode, a test oracle, or an MVCC wrapper is not a second algorithm. |
| Conditional | Checked public DAX setup | Add capability validation, strict hardware persistence behavior, checked module binding and recovery qualification. Research emulation is not hardware qualification. |
| Conditional | Cross-build reopen compatibility | Decide whether a store written by one CC/visibility build may reopen under another. Validate durable-format/protocol compatibility explicitly; no migration/backward reader is implied. |
| Conditional | Split/extract ports further | Do so only when an actual second adapter exposes coupling. Avoid redesigning the coordinator or fragmenting publication safety to make an abstract diagram look cleaner. |

The following are not new default work items: persistent object directories,
object-table caching, bounded total metadata/recovery RAM, live guest-stack GC,
parallel multi-Store persistent collection, and backward compatibility.

## Validation of the interface milestone

The later [single-version interleaving qualification](2026-11-09-single-version-gc-interleaving-results.md)
removes the former MVCC-only marking restriction. It records 2,059 default and
2,198 MVCC library passes, plus strict-2PL/optimistic single-version tests,
terminal-error repairs and new model checks. The current map has 84 compatible
recipes and 84 rejected selections. The table below remains the earlier
interface-only qualification at its original source window.

The interface binding is implemented in `c112bd8742`. The
[validation record](component-evidence/2026-11-09/validation.json) binds commands,
logs and relevant checkout input hashes; the
[evidence guide](component-evidence/2026-11-09/README.md) explains reproduction
and scope.

| Final check | Result |
| --- | --- |
| Full default library suite, lock-based/single-version | 2,047 passed, 0 failed, 16 ignored |
| Full MVCC library suite, lock-based/MVCC | 2,197 passed, 0 failed, 18 ignored |
| Explicit optimistic/MVCC build, component profile tests | 6 passed, 0 failed |
| Documented minimal optimistic/MVCC library build | Passed |
| Interactive map selection logic | 168 combinations checked: 70 compatible recipes, 98 rejected |
| Desktop diagram/recipe rendering | Headless Chrome render visually checked |

The new tests cover incompatible-build/schedule refusal before file creation,
retry after preflight refusal, ordinary volatile execution, explicit create/open,
recovered values, manual collection and automatic schedule installation. Existing
full-suite tests cover the scheduler's automatic operation and interruption
paths. Test execution included the pre-existing uncommitted checkout work;
those changes were preserved and are not part of the component commits.

The alternate-policy check found and fixed a public-enum/internal-trait naming
collision. The initial attempt to run all library unit-test compilation with
the minimal library features also hit existing test-harness feature assumptions.
The minimal **library build** passes; the final alternate-policy tests use the
established benchmark feature closure. The superseded failure log is retained.

No GC algorithm, durable schema or publication ordering changed, so this work
adds no new TLA+ protocol/model claim. The 168 map cases are recipe logic checks,
not 168 executed systems. Broader per-component qualification and performance
evidence remain open above.
