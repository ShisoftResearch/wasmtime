# Full offset+MVCC library comparison

2026-11-11. Read-only qualification audit. Parent executed the native suites;
this lane compared saved logs and inspected rejection sites. No native edits,
native tests, remote activity, or additional test exclusions were performed.

| Run | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| Detached baseline `47b32b8a22` | 2083 | 276 | 24 |
| Current wrapper implementation | 2179 | 268 | 24 |

There are exactly **266 common failing test names**, ten baseline failures
explicitly excluded as table-only fixtures, and two newly failing selected-C
helper fixtures. No previously existing test newly fails in these executions.
This is a regression comparison, not a green full-library qualification.
The 266 shared failures remain unresolved failures.

The ten exclusions are exactly those individually audited in
`FIXTURE-SCOPE-REVIEW.md`: unbound logical-ID publishers and table-specific
copy/alias assumptions fail before the new token is exercised. They are not ten
runtime fixes or ten passes. Their addressing-independent contracts still need
appropriate offset fixtures; the entire control-capture module must not be gated.

The two new failures are
`selected_semantic_closure_floor_namespace_and_obsolete_copy_conflicts_fail_all_budgets`
and `selected_semantic_closure_large_root_and_carried_origin_matches_legacy_all_budgets`.
Both reject `GCIP1 requires the original in-place ordinary source`.
Parent/Carver report replacement of their invalid relocated-copy certificates
with valid in-place fixtures. This comparison does not claim those fixes pass:
their subsequent qualification remains separate evidence.

## Cause classification and scope

Of the 266 common failures, 260 have an identical first panic/error cause.
The other six retain the same failure condition: five print GC reports whose
slice/timing/counter values differ, and one prints a `ControlRegionPlan` with
different runtime incarnation values. Raw causes and complete failure sections
are retained in `offset-mvcc-baseline-comparison/failures.json`.

The current first-cause grouping is diagnostic, not permission to exclude tests:

| First-cause family | Count | Source contract / interpretation |
| --- | ---: | --- |
| Unbound direct publication | 60 | `persist/direct_append.rs::prepare_bound_direct_records` requires a binding before reservation. Inspect each publisher fixture. |
| Root encoding contract | 56 | `recovery.rs` requires one nullable reference for a global root. Inspect each encoded root; this is not automatically table-only. |
| In-place certificate contract | 41 | `transaction/direct_gc.rs` requires the original in-place source for GCIP1. Includes the two new helper fixtures. |
| Missing direct record flag | 22 | `persist/gc_copy.rs` and `recovery.rs` reject old non-direct records. Inspect each producer, not just the rejecting consumer. |
| Explicit table compaction unsupported | 6 | `transaction/state.rs` rejects explicit table compaction in this nonmoving offset profile. |
| Single-region reservation contract | 5 | `persist/direct_append.rs` rejects multi-region direct reservations. |
| Other / individual diagnosis required | 78 | Wasm causes, ABI/identity assertions, fault hooks, recovery-model expectations and runtime failures. |

Counts classify only the first cause, so nested Wasm errors can contain the same
underlying contracts without appearing in those rows. In particular,
`active_startup_transaction_roots_stage_until_commit` has the nested single-region
reservation rejection. MVCC policy helper `all_persistent_gc_policy_calls`
includes table compaction; some callback and visibility assertions therefore
observe the earlier unsupported-compaction rejection instead of their intended
hook. Any repair should preserve offset coverage for the other policy entries.

The GC-heap-unallocated panic in
`durable_func_extern_registry_hooks_rebind_live_refs_after_reopen`, the five-second
hook timeout in `mvcc_commit_prepare_disjoint_installations_overlap`, and the
generation-exhaustion assertion also fail on the detached baseline. This rules
out treating their appearance here as newly introduced failures; it does not
establish that they are harmless, invalid fixtures, or appropriate exclusions.

## Reproducibility and next qualification

`offset-mvcc-baseline-comparison/comparison.json` freezes exact test names,
counts, log SHA-256 values and limitations. Both input logs are archived as gzip
in that directory. The parent-provided comparison was independently checked by
parsing the actual failure sections. Full diagnostic inventories remain separate
from the narrower supported offset profile qualification.

Next evidence is the corrected twelve-profile qualification plus new helper
tests, owned by parent/Carver. A pass there must be reported with that scope;
neither the old historical failure count nor this baseline comparison licenses
claiming that the full offset+MVCC library passes.
