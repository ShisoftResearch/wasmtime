# Terminal retry model GO

14/14 finite TLC cases matched: seven safe explorations, four deliberate faults, three reachability witnesses. Frozen inputs and raw logs: evidence-v3. Evidence-v1 records a model-expression parenthesization error, corrected before GO; v2 passed before adding native partial-batch cases.

## Implementation contract

1. Validate the retained transaction/backend/prepared-plan binding and retain or reacquire the existing required relocation admission before any effects.
2. Rollback remains its existing path. ForceCommit resumes force completion directly, including markerless irreversible decisions; do not reinstall abortable values, append publications, or publish LP again. Recovery-required outcomes remain blocked.
3. Validate marker count <= immutable publication count. A complete marker batch is an idempotent no-op, preserving final_marker (also for the empty batch). An incomplete nonempty NativeGraph batch is rejected without effects. A volatile prefix may resume only its unaccepted suffix using existing ordinary publication semantics.
4. Retain the prepared plan, transaction identity, markers, decision, installed-progress and relocation admission when completion fails again. Existing completion steps must remain individually idempotent.
5. No new disk format, weaker native admission, fabricated direct offsets, or repeated accepted LP.

## Limits and tests

The finite abstraction enumerates zero/two-record batches, one interruption, native atomic and volatile prefix publication, accepted-LP and markerless force decisions. It models immutable plan and binding as preconditions rather than their implementation. It does not prove allocator, crash flush, callback or thread safety, nor all internal completion effects. Source review must verify those assumptions. Faults reproduce repeat LP, duplicate records, lost native guard, and rejecting a complete batch. Native partial refusal is explicitly initialized and witnessed.

Native qualification must include AfterDurableLp + failing root-delta completion + retry, native and volatile complete-batch retry, markerless force-completion retry, and preserved refusal of actual partial native batches. Do not suppress the failing terminal test.
