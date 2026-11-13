# Borrowed views and atomic offset chains

These are separate finite protocol checks on base
`f9eb82b768d4b36d18ffcb7e01e884abe8a94c2a`, not a full runtime proof.
No production changes, Cargo runs, native qualification, or measurements belong
to this workstream.

Run `python3 check.py --list` to list cases. A default invocation runs all cases;
named cases run a subset. The runner generates explicit configurations, freezes
input hashes, runs TLC with one worker, and records Java/jar/log hashes. Safe
cases must exhaust with zero queued states. Negative controls and witnesses must
violate their exact named invariant with TLC exit 12. A timeout, parser error, or
unexpected invariant failure is never a pass. No state constraints, symmetry,
fairness, or search truncation are used.

## Scope

| Module | Finite obligation |
| --- | --- |
| `Borrowed` | Detached exclusive cache ownership, context invalidation, error/trap/panic restoration, decoder non-reentry and no pointer escape |
| `Admission` | Three closing source gates, explicit close-before-mutation, poison rejection, prior-operation completion and repair exclusion |
| `PinnedPayload` | Independent pinned mapping, append growth, bounded committed immutable payload, bytewise decoding and backing lifetime |
| `Authority` | Single-version future-even cold witness, warm pre/post sampling, unrelated invalidation, pending publication ownership, fixed MVCC snapshot and sticky-zero overflow |
| `AtomicChain` | Two prepared appenders, gated canonical rank issuance, expected-null append publication, stale-tail retry with a fresh immutable predecessor, separate prepare/register/install failure, quarantine, Acquire publication visibility, two expected-value shortening attempts, and backward selection |
| `AtomicAccess` | Both possible four-byte-aligned auxiliary bases, exact new frame extent, eight-byte cell alignment, writable atomic storage, atomic/broad-copy exclusion, independent mapping pin and physical-generation protection |
| `AtomicRecovery` | Body/dependency durability before LP, decisions after LP, corrupt saved cells ignored, canonical rebuild before admission, and retained old-snapshot body |

`AtomicChain` has a root, two initial candidates, one fresh retry candidate and
one same-ID historical-E outsider. Readers take at most four forward hops, more
than the three-member published chain can require. They can select snapshot 1
or a later snapshot. Publication-only and shortening-only checks isolate
obligations; combined old/latest cases include readers and shorteners together.
All action choices within each declared finite scenario are explored. An
installation failure after registration stops live use: it does not roll back
an already issued rank or silently certify a sibling.

`AtomicAccess` represents atomic actor intervals and the broad-copy exclusion
protocol, not Rust instruction semantics. It permits concurrent atomic writers
and concurrent read/read accesses, rejects overlapping atomic-write/byte-read
and byte-write/atomic accesses, and keeps a separate host pin relevant to reuse.
Broad scans still require their existing source/control authority. The mapping
pin alone is not authority against backing reuse or truncation.

The release/acquire visibility flag is a protocol assumption to be implemented
with appropriate Rust atomics. It is not a weak-memory proof. Immutable payload
loads remain ordinary bytewise/unaligned loads. The readonly payload mapping
must never serve as the writable allocation capability for atomic cell access.

`AtomicRecovery` uses a fixed independent canonical predecessor prefix and a
deliberately corrupt saved forward word. It does not replace the existing
selected-topology/retained-E validation, physical copy authentication, or durable
recovery proof. A volatile CAS is neither a persistence flush nor transaction LP.
Multiword traversal is not modeled as a whole-chain atomic snapshot; TM policy
and pre/post validation remain responsible for read semantics.

## Evidence binding

The initial 57 checks are bound by `evidence/borrowed-checks.json`. Their exact
original runner/config/model inputs are retained in `evidence/borrowed-inputs/`;
the top-level runner subsequently gained atomic cases. Initial logs have the
leaf names recorded in that receipt. The historical `subset-checks.json` from
early smoke runs is superseded by the named final receipts; it is not a gate.

Final receipts and the implementation gate are recorded in
`docs/shisoft/2026-11-12-offset-borrowed-model.md`. Every receipt must be read with
its explicit selected-case list and input hashes, rather than inferred from its
filename. Native audits and regression qualification remain separate duties.
