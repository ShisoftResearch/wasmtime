# Transactional global test mirrors and persistent recovery

Checkpoint: 2026-10-08. Original operational `tglobal` tests now run against
both volatile and persistent declarations. Scenarios whose assertion depends
on durable publication remain `pglobal`-only and verify recovery from storage.

## Mirroring coverage

| Original coverage | Persistent coverage |
| --- | --- |
| Global-bearing proposal scripts | All 50 scripts receive an automatically generated `transaction-pglobal` trial; 100 mirrored executions across default and MVCC |
| Native global tests | 27 shared-body families have separately named `tglobal` and `pglobal` tests; 21 families run in default and all 27 in MVCC |
| Parser validation | Both categories in ten paired validator families, category-local export resolution/rejection, and the raw mutability-bit reader |
| WAT instruction and module parsing | Six paired WAST library families and one paired WAT facade family, including native namespace and import/export byte checks |
| Reference byte contracts | Three original global-bearing native encodings also validate persistent mirrors; captured OCaml bytes remain unchanged |
| Existing printer/encoder coverage | Mixed import/definition printing and persistent mutable/shared flag roundtrips remain enabled |

The reference checkout is not edited and does not gain an unsupported `pglobal`
syntax. The harness transforms native test inputs at runtime. It preserves
`tglobal.get/set`, identifiers, export names, diagnostics, and comments;
quoted module text is transformed recursively. `spectest` exposes distinct
`pglobal_i32/i64/f32/f64` helpers for mirrored imports.

Binary fixture transformation is scoped to global types and transactional
import/export kinds. Transactional globals without the persistence bit gain it;
ordinary globals and code bytes are not rewritten. Original malformed binary
cases remain rejection checks, including encodings with no transactional flag.
A separate binary contract checks exact output, split string payloads,
idempotence, ordinary-global preservation, and malformed persistent flags.

### Native paired families

Each family below keeps one assertion body and compiles its global declarations
as either category. The first six are MVCC-only.

- `mvcc_commit_fault_rollback_failure_retains_progress_for_explicit_retry`
- `mvcc_commit_fault_host_selected_commit_drives_retained_retry`
- `mvcc_commit_fault_abortable_cut_points_restore_mixed_domain_predecessors`
- `mvcc_commit_fault_post_lp_cut_points_force_complete_all_domains`
- `mvcc_visibility_tglobal_reads_snapshot_and_staged_value_first`
- `mvcc_visibility_tglobal_reference_snapshot_is_stable`
- `mock_transaction_global_i32_set_commits_to_backing_global`
- `mock_transaction_global_i64_fail_discards_staged_write`
- `mock_transaction_global_get_observes_staged_i32_write`
- `mock_transaction_global_imported_tglobal_commits_to_backing_global`
- `mock_transaction_global_aliases_share_staged_identity`
- `mock_transaction_global_float_sets_commit_bitwise`
- `mock_transaction_global_v128_get_reads_defined_global`
- `mock_transaction_global_v128_set_commits_bitwise`
- `native_ordinary_and_transactional_index_zero_initialize_independently`
- `native_tglobal_initializers_observe_prior_transactional_globals`
- `native_direct_linking_rejects_cross_namespace_entity_imports`
- `native_runtime_enumeration_includes_transactional_physical_slots`
- `native_transactional_exports_keep_public_type_identity`
- `module_compilation_accepts_transaction_global_get_helper_lowering`
- `module_compilation_accepts_transaction_global_set_helper_lowering`
- `transaction_external_global_get_is_an_operand_stack_root`
- `transaction_external_global_write_uses_gc_barriers`
- `transaction_externalized_global_snapshot_is_the_only_gc_root`
- `transaction_reference_global_is_not_an_ordinary_gc_root`
- `transaction_external_exact_global_is_a_real_gc_root`
- `transaction_object_static_initializers_follow_active_transaction_local_lifetime`

## Persistence-specific verification

| Original scenario | Recovery assertion |
| --- | --- |
| Staged struct writes, explicit failure, and trap rollback | `pglobal_object_staged_writes_roll_back_and_survive_reopen`: committed 5 survives Store destruction; aborted 99 and trapped 77 do not |
| Static array/struct initializer handles | `pglobal_static_initializers_publish_transaction_handles_and_survive_reopen`: replace initializer 41 with 47, then recover result 49 rather than initializer result 43 |
| Exported transactional array publication | `exported_tfunc_publishing_tarray_to_pglobal_survives_reopen`: write 19.25, abort 99, and recover 19.25 |
| Transaction ownership transferred to an ordinary tail target | Original cross-module route still runs; the same persistent-root module is then exercised with a host tail target and checked recovery returns 42 after an aborted replacement with 99 |
| Existing graph, meeting, host-capture, GC, and Kotlin recovery scenarios | Remain persistent-root fixtures using `pglobal`; reopen, alias/cycle preservation, root removal, and volatile reinitialization pass |

Non-initializer recovered values are important: merely reading a declaration's
initial value after reopening would not distinguish recovery from recreation.
The tail-target recovery phase uses a host import because checked storage
supports one module instance per Store; it does not claim checked multi-module
recovery. The original cross-module execution assertion is retained separately.

The mixed-global suite still checks that only `pglobal` publishes durable roots.
`tglobal` graphs remain live while rooted, are reclaimed after their last root
expires, and reset in a new Store even when former aliases target persistent
objects. These tests are not converted into persistence tests.

## Final results

Counts are passing test executions, including repeated cases across profiles,
not unique test cases. Intermediate focused runs are excluded.

| Suite | Default | MVCC | Other |
| --- | ---: | ---: | ---: |
| Wasmtime transaction units | 624 | 718 | - |
| Selected native and compiled Kotlin integrations | 70 | 70 | - |
| Proposal scripts, persistent mirrors, and binary contract | 224 | 224 | - |
| Patched encoder/parser/printer/WAST/WAT libraries | - | - | 267 |
| Reference byte contracts | - | - | 7 |
| Discovery and mirror utility tests | - | - | 16 |
| Total | 918 | 1,012 | 290 |

**2,220 passing executions.** Each WAST profile contains the 173 original
scripts, 50 persistent mirrors, and one binary contract. Selected integrations
exercise both ordinary collectors where applicable, including nine mixed-global
cases, native concurrency controls, and fourteen compiled Kotlin toolset tests.
Rust formatting checks and `git diff --check` pass in both repositories.

### Exclusions and limitations

The existing parser initializer-policy mismatch is not changed:
`validator::tests::transactional_global_const_expr_uses_transactional_context`
expects an ordinary global with transactional identity to reject a constructor
that the preexisting policy intentionally allows. Mirroring gives this one
outdated assertion two variants; both are excluded from the filtered parser
run. The parser result is 114 passing and two filtered tests, not an unfiltered
all-green claim.

One preexisting full external Deuce workload is intentionally ignored in each
selected integration profile. Its six native concurrency/control tests run.

Scalar `pglobal` tests establish in-memory commit/abort, not scalar durability.
Checked recovery still rejects scalar persistent roots, imported transactional
globals, and transactional tables. No recovery support is invented for those
unsupported configurations. Persistent shared-scalar MVCC fixtures therefore
remain in-memory authority/history checks.

## Reproduction

From Wasmtime, run transaction units with `cargo test --offline --release
-p wasmtime --features transaction --lib runtime::transaction::tests`, and
repeat with `--features transaction,transaction-mvcc`.

Run original and mirrored WAST scripts with:

```sh
WASMTIME_TEST_TRANSACTION_WAST=1 cargo test --offline --release \
  --features transaction --test wast transaction-
WASMTIME_TEST_TRANSACTION_WAST=1 cargo test --offline --release \
  --features transaction,transaction-mvcc --test wast transaction-
```

The selected integrations are `transaction_call_frames`,
`transaction_deuce_concurrency`, `transaction_gc`, `transaction_globals`,
`transaction_kotlin_toolset`, `transaction_lifetime_stress`,
`transaction_meeting_contract`, `transaction_reference_boundaries`, and
`transaction_reopen`. Kotlin tests require the project's JDK/Gradle setup.

In the sibling toolchain checkout:

```sh
cargo test --offline --release \
  -p wasm-encoder@0.258.0 -p wasmparser@0.258.0 \
  -p wasmprinter@0.258.0 -p wast@258.0.0 -p wat@1.258.0 --lib -- \
  --skip validator::tests::transactional_global_const_expr_uses_transactional_context
cargo test --offline --release -p wast@258.0.0 --test transaction-reference-bytes
```
