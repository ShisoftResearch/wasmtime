# Bounded admission review

Astra reviewed the model, recorded outcomes and native Gather/Prepare loop.
Verdict: GO for the bounded design; no concrete native blocker found. Neither
private phase consumes rebased MVCC metadata or installs objects, and Some(1)
yields before Handoff. Keep both permits, quiescence/undo cleanup, owned-E and
no-recovery guards. Keep trace_only exclusive to RetainedTrace.

19/19 recorded outcomes matched; current model and checks matched frozen inputs.
This reviews the design, not the subsequent native integration. owned is true
throughout the abstraction; ram=visible and fixed E/F identities are preserved
by construction, so CurrentAndViews is not independent proof of native source
validity. Errors, retry details and rebase failures import existing contracts.
The source receipt predates the new native admission enum variant.

No edits or Cargo runs by the reviewer.

## Native integration follow-up

No blocker found in the implemented refinement. `state.rs` now declares the
separate RetainedPreparation variant and selects it via
`owns_retained_preparation(config)`: exact Some(1), no capture/replay, interleaved
completed E, not finalized/cleanup done, and stamped Gather/Prepare. A real
closing state witnesses the owned completed-E capture; selection does not use
the broader can_interleave predicate. Handoff does not qualify. The execution
argument remains exactly admission == RetainedTrace.

`gc_admission_mvcc.rs` skips only the rebase/metadata branch for the two private
modes. begin_gc_barrier, durable runtime policy/permit, post-commit undo cleanup
and outer local-quiescence checks remain. Single-version admission continues to
route the new mode through durable admission without inventing an MVCC view.
`retained_closing.rs` still charges each Gather/Prepare step before another
phase and defers current-object reconciliation/layout merge to Handoff or later.
The root helper skips only stamped Gather/Prepare with exact Some(1); fresh
capture/Handoff and larger budgets retain their inventories.

The new trace_admission regression was read, not executed by this reviewer. It
loops over available RetainedGraph/ParallelSnapshot collectors; rejects pending
commits and active snapshots; checks metadata/history preservation and omitted
root inventories across private polls; checks full rebase and a fresh inventory
at Handoff and Some(2); and checks final values/aliasing after reopen. Its writes
also exercise stale preparation reaching the existing retry path. It does not
by itself test every independent host-root mutation or injected I/O failure;
those remain separate root/protocol/source obligations, not inferred coverage.

This integration review is distinct from the earlier Astra design review. The
new source receipt records the working-tree file hashes reviewed here. Parent
reports CC6 green and has started the final9 matrix; no result of that in-flight
matrix is claimed here. No Cargo run, production edit or commit by this lane.

Astra independently reviewed the implemented integration afterward and also
returned GO with no concrete blocker. It confirmed that recovery/new-cycle
branches cannot run from the eligible state; owned E follows closing construction
and the !finalized invariant (the retained-view clearing site first finalizes);
errors exit without running Handoff/tail; next Handoff/Some(2)/fallback uses
full admission. Test assertions were inspected; no tests run by the reviewer.
