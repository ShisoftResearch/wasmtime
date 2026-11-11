# Astra review

Reviewer thread: 01a1c4b9-170d-7802-950e-035a34abcc70 (gpt-6-astra).
Review was requested by the user. This lane and the reviewer made no runtime
edits. The following summarizes the review exchange rather than claiming a
formal proof of Rust.

Native review supported using existing NonobjectMetadata and its append path,
including regions with empty nonobject groups. Optional conflicts must disable
reuse without adding errors to otherwise valid metadata joins. F-only opt-in
depends on audited admission and call-path exclusion, not callback syntax.

The 53-case draft needed a second commit and first-commit-only fault, explicit
conflict/rescan fallback coverage, and corrected disturbed authority/cohort
handling. Those changes produced the current 60-case run. Astra independently
read the final model and verified report success and model/check-list input
hashes, reporting no remaining blocker in the bounded same-call protocol.

The separate regional merge model makes absorbing None explicit. Astra found
no blocker: seen distinguishes absence from present None; equal observations
survive; unequal observations and None disable reuse permanently. Interleaved
regions and the skip-empty-groups fault cover independent regional merging.
Observation equality must cover every scope/baseline/stream-map field.

One witness limitation remains explicit: WitnessEqualEmptyGroups uses a global
emptyGroups flag, so the witness predicate alone does not require the empty
append to belong to the region with equal observations. The exhaustive safe
merge invariant and SkipEmptyGroups fault independently cover that behavior.

Both reviews are bounded-model GO. Native parser/preflight correctness, scoped
no-writer assumptions, native implementation and actual performance are not
certified by TLC. No speedup is claimed.
