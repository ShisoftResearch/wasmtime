# Bounded mutator-view obligations

The candidate API, source bindings, limitations and gate status are recorded in
[`2026-11-12-offset-mutator-fastpath-model.md`](../../../docs/shisoft/2026-11-12-offset-mutator-fastpath-model.md).

Run all checks with `python3 check.py`, or named cases with
`python3 check.py case_name ...`. `python3 check.py --list` lists cases.
Java and a local tla2tools.jar are required; `TLA_JAR` overrides the default path.

Each check uses one TLC worker with finite bounds. No symmetry, constraints or
state-space truncation is used. Terminal states deliberately disable deadlock
checks. Safety requires exhaustive success with zero queued states. Mutants and
witnesses require the exact configured violation and expected TLC exit code.
The separate Poll module uses weak fairness and checks eventual **handoff**;
it does not prove collector progress when active snapshots or other admissions
exclude maintenance. Source/root/geometry/body validity assumptions inherited
from existing protocols are explicit in the design record.

The three modules do not model a whole-GC implementation, native atomic order,
durability or crash recovery. SourceProof/BlockCache/Geometry from the earlier
scoped-reader work remain relevant but are not re-executed by this runner.
Native implementation and compiler poll coverage require independent review
and regression qualification after the gate.
