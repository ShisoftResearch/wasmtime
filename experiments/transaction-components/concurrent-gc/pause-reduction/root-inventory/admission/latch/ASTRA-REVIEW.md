# Astra latch sanity review

GO; no mismatch for the specified post-admission root-error path. Fresh None
stays nonpending and restores user admission after permit drop; pending Open
transitions Exclusive and remains blocked. Exclusive/Finalized are not TLC states
here: native close preserves them, and pending user admission rejects every
phase except OpenTrace. Do not claim model coverage for those phases.

proof=0 denotes zero NEW publication/advancement relative to entry, not absence
of an already published pending manifest. Earlier full-rebase/admission errors,
retry success and source authentication are outside this small refinement.
No native changes, model reruns or new blocker from this reviewer.
