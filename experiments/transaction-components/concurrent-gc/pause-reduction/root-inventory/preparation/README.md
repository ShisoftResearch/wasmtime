# Single-slice private F root inventory

Implementation GO for skipping root enumeration ONLY when entry phase is
Gather or Prepare, stamp is Some, and max_slices is exactly Some(1).
No runtime edit or Cargo run was made by this lane.

The entry predicate must stay true for fresh capture and Handoff. Budgets above
one and unbounded invocations keep the current conservative enumeration. Closed
fallback (stamp None) keeps its already frozen roots and closed admission.
can_interleave remains an admission predicate; do not narrow it to change only
root collection. Prefer a separate root-needs predicate on RetainedClosing.

Source basis: advance_retained_closing checks report.slices against max_slices
before each step, then increments slices after the step. Gather can advance to
Prepare and Prepare can advance to Handoff, but neither performs Handoff work.
With Some(1), that transition consumes the call's remaining slice. Fresh capture
also consumes a slice. The next Handoff invocation enumerates fresh handles
before admission and replaces the prepared list only after stamp validation.

With a larger budget, Prepare can reach and execute Handoff in the same call.
Skipping its entry roots without an added yield would install an empty/stale
list. That broader change is deliberately rejected by this refinement.

Host roots may change between private preparation polls, even without a durable
publication. They cannot change while the Store is exclusively owned inside a
native call. The model explicitly allows such a change after preparation starts
and checks that Handoff consumes the current inventory. Frozen fallback roots
are reused only while application admission remains closed.

All 12 expected TLC outcomes matched: four exhaustive safe configurations, four
faults and four witnesses. Faults detect same-call fallthrough after a skipped
inventory, missing Handoff inventory, applying the optimization to larger
budgets, and omitting fresh capture roots. Witnesses cover omitted preparation
inventory, changed host roots during preparation, fresh larger-budget handoff,
and closed fallback reuse.

The model abstracts handles as root sets, a single external root change, and
bounded phase transitions over at most six calls. It imports the checked F
publication/source-protection protocol; it does not re-prove that protocol or
native root enumeration. Native errors/recovery retain the existing closed-
admission behavior and rebuild fresh entry state; no new error handling is
introduced. No device latency or liveness claim is made.

Frozen inputs, JAR identity, commands, raw-log SHA256s and compressed full logs
are in evidence. Reproduce with:

    python3 evidence/inputs/check.py --jar /path/to/tla2tools.jar --output-dir /fresh/output

Use the recorded JAR hash for the same tooling. SHA256SUMS.json covers the
current model, configs, documentation and evidence. This new proof does not
modify the parent's earlier root-inventory models or coordination's frozen
38-case evidence.
