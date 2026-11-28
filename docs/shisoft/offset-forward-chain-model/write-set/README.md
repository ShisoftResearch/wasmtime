# Per-object publication gates: write-set extension of ForwardChain.tla

Design check for replacing the global direct-chain publication gate by one
gate per written object (`docs/shisoft/2026-11-28-offset-scaling.md`,
section 5). Not implemented in the runtime.

`WriteSetChain.tla` gives each transaction a write set and a set of
unwritten objects its records reference, one gate per object, a reserving
timestamp clock, an ordered watermark (`Advance`: pass the next timestamp
once its owner decided), and crash plus recovery (forward cells rebuilt from
predecessor words, undecided transactions aborted, clock restarted above
every timestamp). Shapes (three transactions, two objects, unless noted):
`disjoint` = {a}+ref b, {b}+ref a, {a,b}; `overlap` = {a}+ref b, {a,b}, {a};
`same` = all {a}+ref b; `safe_disjoint_n4` adds a fourth {a,b} writer (no
crash). Safe configurations allow one crash.

Run `python3 run_write_set.py` (TLC from
`~/.cache/wasmtime-gc-tlc/retained-cut-stream-final-2026-11-04/tla2tools.jar`,
4 workers); it writes `receipt.json` and one log per configuration, and
asserts every expectation: `safe_*` pass, `bad_*` violate the invariant
their config names, `witness_*` reach their witness.
