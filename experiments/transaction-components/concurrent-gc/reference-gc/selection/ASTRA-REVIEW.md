# Astra bounded selection design review

Rapid design GO: explicit byte254 Retained0/Parallel1/Reference2 and exact
selected/context equality close the observed crosskind alias. Preserve0/1,
reject unknown>2 and use explicit mapping rather than Rust enum order. Keep
RGC6 size/reserved fields and Reference sidecar6/7. Carry actual enum through
capture, closing and all recovery paths. Reference exclusivity, incomplete
import shape and selected sidecar equality remain independent obligations.
No compatibility for experimental Reference0 is coherent with this contract.

Source hook review found history.rs c[254]<=1 and a Reference fixture using
false. Update them. Keep direct_trace_rebind's all-zero mode check unchanged:
it correctly allows only exclusive Retained0, not nonmoving Reference.
No native edits or Cargo by the reviewer. Native implementation remains unreviewed.

Final model review GO:17/17 matched; model/checks equal frozen inputs. No
abstraction error found. Exact matching rejects sidecar-only crosskind switches
including complete state; Reference exclusivity and import shape are independent.
Marker integrity is assumed. GenericValid abstracts the broader page/manifest
checks; byte3 represents unknown values. RewriteReference demonstrates helper
preservation only: noninterleaving Reference does not execute native F closing.
The legacy Reference0 fault correctly shows why fallback would restore ambiguity.
No reviewer edits or model reruns.

Scope correction from native qualification: every model state starts with a
present context marker. Exact matching protects that checkpoint while present;
it does not bind original collector identity once all relevant PGC metadata is
safely forgotten and only common C authority remains. A full-GC tamper fixture
may therefore be inapplicable; an acknowledged partial-import fixture is the
correct target. No extra C kind record, proof retention or synchronization is
required. This is a documentation/fixture scope correction, not a new Astra
review or a model rerun. The frozen17 inputs/results are unchanged.
