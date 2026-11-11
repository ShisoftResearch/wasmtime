# Single-slice private F admission

GO for a distinct `GcAdmissionMode::RetainedPreparation` with exact
`max_slices == Some(1)`, an owned retained cycle, completed E tracing,
interleaving enabled, no finalization/cleanup/recovery/capture in progress,
and `closing.is_private_preparation()` (stamp Some, phase Gather or Prepare).
No runtime edit or Cargo run was made by this lane.

In `state.rs`, select this mode separately from RetainedTrace. Keep the call's
`trace_only` argument exactly `admission == GcAdmissionMode::RetainedTrace`:
private F must execute, whereas E trace admission must yield before F.

In `state/gc_admission_mvcc.rs`, retain `begin_gc_barrier`, the runtime durable
GC permit/policy, post-commit undo cleanup and local transaction quiescence.
Skip only `prepare_full_rebase` / current-object validation /
`complete_full_rebase` for RetainedPreparation, and pass no MVCC view. The
single-version helper continues to use its normal durable admission.

Handoff always uses full admission and fresh root handles. Budgets above one,
unbounded work, stamp-None fallback, recovery and other phases retain full
admission. Do not change `can_interleave` to obtain this optimization.

Source basis (native lines can move): `state/retained_closing.rs` Gather reads
completed E marks and fills its owned set; Prepare materializes from the owned
inventory into owned recovered winners. `recovery/retained.rs` materialize
validates the frozen physical candidate through its mapped regional view;
neither phase reads current objects or MVCC history. Captured flush_pending
starts false and is set only in later phases. Each closing step consumes a
slice, including Prepare's transition to Handoff. Thus Some(1) cannot execute
Handoff work under preparation admission, even at end-of-inventory. Handoff
performs stamp validation/retry and root refresh before reconciliation/install.

19/19 expected TLC outcomes matched: 9 exhaustive safe configurations, 6
expected faults and 4 reachability witnesses. Safe cases cover Gather, Prepare,
Handoff, larger/unbounded budgets, fallback, active snapshots, pending commits
and recovery. Faults detect same-call Handoff fallthrough, omitted barrier,
skipped Handoff rebase, skipped fallback rebase, preparation during recovery,
and conflating preparation with the E-only execution flag. Witnesses show
preparation without rebase followed by full Handoff, an intervening application
version, read-only progress, and full-admission fallback.

This is an admission refinement, not another F publication proof. It imports
the existing checked stamp/authority/retained-source protocol (coordination's
38 cases) and root freshness refinement (the enclosing 12 cases). The model
preserves frozen E/F identities and current RAM while private preparation leaves
history/baseline untouched; full entry abstracts the existing validated rebase.
A late-version witness establishes the admission route only: actual stale-F
retry is covered by the earlier protocol, not inferred from this model.

The sole-Store host boundary excludes simultaneous execution. Active snapshots
and pending commits still block entry; this optimization does not admit GC
around those users. Physical source retention, object-independent materialize,
error poisoning/recovery and atomic native admission remain source obligations.
No latency, liveness, moving-offset or multi-Store claim is made.

Frozen model/config/runner inputs, JAR hash, commands and full compressed logs
are in evidence. Reproduce with:

    python3 evidence/inputs/check.py --jar /path/to/tla2tools.jar --output-dir /fresh/output

The source receipt records the reviewed native files independently of model
inputs. No parent frozen inputs or earlier evidence were changed.
