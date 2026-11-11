# Error admission state: fresh versus pending

Seven TLC outcomes matched: two safe cases, three expected faults and two
witnesses. This is a separate refinement; the original fourteen frozen inputs,
results and logs are unchanged. No native synchronization change is proposed.

Strong common guarantee: a persistent normalization error returns before any
collector advancement or proof write. Fresh invocation starts with pending=false,
phase=None. Real GC permit temporarily excludes users. The close helper does not
create pending state, and permit drop restores prior admission. That is safe:
no collection has begun. Preserve this behavior rather than inventing a latch.

An existing pending OpenTrace invocation closes to ExclusiveTrace before root
validation. On error the GC permit drops but pending/phase remain; user admission
stays blocked. Already ExclusiveTrace or Finalized pending states are already
closed and the real helper leaves them closed; the finite pending case chooses
OpenTrace to exercise the actual transition.

The native helper only transitions existing OpenTrace, as inspected in
region_runtime.rs. begin_gc_with_policy sets gc_active, not pending; permit Drop
clears gc_active, not pending or phase. UserAllowed derives from gc_active and
(!pending || phase==Open). Native pending setup remains at capture startup.

Faults catch omitting the pending close, artificially creating fresh pending
state, and advancing/publishing after root error. Witnesses exhibit fresh user
admission restored and pending user admission blocked after return. Error is
forced, so this model does not re-prove successful-root resolution, root coverage,
physical source authentication, retry execution, MVCC rebase or liveness. Those
are source obligations and the enclosing fourteen-case normalization abstraction.

The updated native test was inspected read-only: initial invalid physical root
expects Err, unchanged object versions, no manifest and value 10 still readable;
then it drops that cell, drives E complete before F, registers the invalid root
again, checks unchanged manifest plus blocked application entry, drops it and
completes retry. Host-only-root/child retention remains a separate test. The
pending fixture is already closed before the second failure; the model also
checks OpenTrace closing on error. Execution results are parent-owned, not run
by this reviewer. No runtime edits or Cargo runs.

Reproduce using the JAR identity recorded in evidence/freeze.json:

    python3 evidence/inputs/check.py --jar /path/to/tla2tools.jar --output-dir /fresh/output

The directory freezes exact configs, commands and full compressed TLC logs.

Astra sanity review returned GO. proof=0 means zero NEW publications relative
to entry; it does not mean an existing pending manifest is absent. The small
model starts after successful admission/rebase and does not cover errors in
those earlier operations or successful retry. Exclusive/Finalized closure is
a source conclusion, not an enumerated TLC case.
