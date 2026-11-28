# Per-object publication gates: write-set extension of ForwardChain.tla

Design check for replacing the global direct-chain publication gate by one
gate per written object (`docs/shisoft/2026-11-28-offset-scaling.md`,
section 5), implemented on 2026-11-28
(`docs/shisoft/2026-11-28-zero-offset-gate.md`).

`WriteSetChain.tla` gives each transaction a write set and a set of
unwritten objects its records reference, one gate per object, a reserving
timestamp clock, an ordered watermark (`Advance`: pass the next timestamp
once its owner decided), and crash plus recovery (forward cells rebuilt from
predecessor words, undecided transactions aborted, clock restarted above
every timestamp). Shapes (three transactions, two objects, unless noted):
`disjoint` = {a}+ref b, {b}+ref a, {a,b}; `overlap` = {a}+ref b, {a,b}, {a};
`same` = all {a}+ref b; `safe_disjoint_n4` adds a fourth {a,b} writer (no
crash). Safe configurations allow one crash.

`GateProtocol.tla` models the protocol as implemented, adding what the first
model leaves out: the region-wide gate as an exclusive parent (births run
alone), the object directory (references start at a source the directory
updates after a decision), ordered publication as the MVCC coordinator does
it (a sealed commit publishes once every smaller reservation is decided),
recovery as implemented (the RAM clock restarts at the greatest durable
committed timestamp; rule B drops orphan births, in process at abort and at
recovery), and retention/moving GC (`Collect`: with no gate holder, re-root a
chain at its latest committed member at the watermark and rewrite committed
references and the directory). Configurations `gp_*.cfg`; shapes as above plus
`birth` (t1 births c and writes a, t2 writes b and references c, t3 appends
to c and references a) and `birth-free` (t2 references nothing). New
invariants: `ExclusiveAlone`, `BirthAlone`, `PendingAboveWatermark`,
`RefResolvable`, each with a mutant (`gp_bad_*`), and (2026-11-28, matrix
finding F3) `IdentityReadAgreement`: a read by object identity starts at the
directory source and selects at the snapshot like a read of any word; its
mutant `gp_bad_read_current` returns the newest installed member instead, as
host reads of durable offset objects under MVCC did.

Run `python3 run_write_set.py` and `python3 run_gate_protocol.py` (TLC from
`~/.cache/wasmtime-gc-tlc/retained-cut-stream-final-2026-11-04/tla2tools.jar`);
they write `receipt.json` and `receipt_gate_protocol.json` and one log per
configuration, and assert every expectation: `safe_*`/`gp_safe_*` pass,
`bad_*`/`gp_bad_*` violate the invariant their config names,
`witness_*`/`gp_witness_*` reach their witness.
