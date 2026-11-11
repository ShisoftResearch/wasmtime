# Independent Astra review

Reviewer model requested: `gpt-6-astra`.
Reviewer thread: `01a1c82a-b384-7ab1-8b69-8d1529b1a299`.
Authoring agent: Codex GPT-6. Date: 2026-11-10.
Review was read-only: no runtime edits, Cargo runs, commits or external posts.

Astra confirmed that generic primary mutations remain possible during
PreparationExclusion and do not necessarily change its validation result.
Retained seal/LP/envelope observation cannot authenticate unchanged carriers or
exclude a newer head. The two production retirement branches support feasibility
of a restricted interval, but reviewing them is not an audit of every alternative
internal API callable between slices.

Final cross-poll judgment after reviewing the original 49 frozen outcomes:

> NO generic existing-capability substitution; conditional design GO with
> retirement-only primary mode+validate_reader+all existing checks is warranted.

Model review led to explicit dirty-prefix persistence at crash (atomic old/new
for one-member logs), recovery-required rather than recovery-success labels,
lease arrival between poll and intent, pending admission/identity drift,
registry failure quarantine, two-error bounds, and mixed/uniform retry witnesses.
Astra verified the 49-case report, frozen/current model hash equality, queue
exhaustion and the intended torn-crash and retry traces. Candidate derivation,
retirement-only enforcement and complete recovery remain outside the proof.

After the user's follow-up, Astra independently traced the synchronous
preparation path and gave GO for:

```rust
let inventory = selected.inventory(scope)?;
selected.validate_inventory(view, inventory)?;
```

The reviewer confirmed that the bundle stores the unchanged full inventory;
all intervening dependency and resident probes are read-only; the same reader,
mutable primary call and preparation remain held. The index comparison becomes
reflexive, while incarnation/log-snapshot checks still run. The lexical absence
of writes is the proof; neither a log-only index nor cross-poll reuse is licensed.

The added PreparationInventory model review confirmed useful log+body progress
and initial-rejection witnesses. It requested an accurate wrong-scope legacy
rejection and a mutation fault outside retained logs; both are incorporated in
the final model. Candidate filtering is explicitly an abstraction of shared
unchanged downstream logic, not the actual floor/protection algorithm.
