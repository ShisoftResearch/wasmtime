# Scoped capture inventory and retained genesis

This is a new custom transactional/persistent GC gate. Accepted copy, graph,
prefix, cross-stream and retirement gates are unchanged. It adds no runtime
activation, native Wasmtime/WasmGC collector change, per-object location index,
cache, radix, spill, compatibility reader, Cargo change or commit.

## Contract mapping and finite trajectory

The source contract is `persist::gc_control::CaptureContract`: explicit region
scopes, unique scoped base-stream identities and a dependency policy. Each stream
is either `Closed(ControlCut)` or `GenesisRetained`. Genesis carries an optional
initial log anchor and independent next-log/object-data/undo-data floors. Paired
object/undo floors are modeled independently of resume mode for **every closed
descriptor**, including retained boundaries, not just fully retired empty streams.
This matches the all-`ControlCut` paired-floor adjustment; the model does not
depend on whether those fields are nested in the wire resume enum.

The model uses two fixed scopes (incarnation token 9/region 0 and token 10/region
1) and five scoped stream-key tokens:

| Key | Scope | Initial role/state |
| --- | --- | --- |
| a | 9/0 | Application, inherited ClosedEmpty; no physical header remains; log/object/undo floors 3/5/6 |
| b | 10/1 | Application, data-only GenesisNone; object/undo floors 2/3, no log allocated |
| c | 9/0 | Application, retained empty log at sequence 0, block 20/generation 0; explicit genesis anchor |
| r | 9/0 | Relocation, closed retained history; cut eligibility assumed from prior semantic proof |
| m | 10/1 | Retained maintenance namespace: PGC, control, carrier or copy role in separate quotient cases |

Object-data and undo-data are separate physical namespace projections of each
base stream (the runtime tags them `0x40000000` and `0x80000000`). Both contribute
to raw inventory even without log blocks. Object-only and undo-only positive
trajectories and omitted-physical-only malformed fixtures check that distinction.
Scopes and keys are finite identity tokens, not byte encodings or object IDs.
The maintenance-role cases share the same fixed graph; they are not all possible
maintenance-stream combinations.

There are three committed seal identities, 1/2/3, and two replacement captures.
Seal 2 carries the same complete inventory, including physically absent a. The
first subsequent b allocation uses log sequence 0, object sequence 2 and undo
sequence 3, with a reused physical log slot at **generation 1**. Its provisional
ordinary transaction then acquires a genuine final LP. Seal 3 can carry b's
closed sequence-0 transaction with log/object/undo floors 1/3/4. The original b
log/data and old control heads can disappear under separately assumed complete
logical discharge. The latest contract still carries all five keys, both scopes
and a's unchanged old cut/floors. There is at most one crash, at any construction
or recovery point; a crash restarts recovery from the surviving committed seals.

## Writer completeness is not a reader oracle

Each writer publication records its raw physical-key observation. The checked
inventory equation is exactly **previous contract keys union raw physical keys**.
Floors equal the per-namespace maximum of previous recorded floors and the
observed physical next sequence; they cannot regress. Inherited closed cuts
cannot regress or be reclassified as genesis. Incomplete and abandoned/unresolved
transactions reject capture rather than being skipped because a later LP exists.
The model summarizes those transaction/undo states; it does not implement their
byte parser. The `resolved` trajectory assumes previously verified resolution.

The reader selects the highest committed seal **before** body/semantic validation.
It requires the actual opened region scopes and all visible physical log/object/
undo stream keys to be covered by the selected contract. It never treats an
omitted physical key as newly created. It does **not** consult the hidden previous
inventory when an old head has disappeared. The unchanged physically absent a is
protected by the writer's cumulative equation; a fully self-consistent malicious
omission of erased history is not independently discoverable by the reader.
The mapped-region inputs and physical header scan are assumed complete and
stable; omitting a backend externally is not detected by an omniscient oracle.

This fixed construction starts with its five named keys already inventoried;
the positive creation event allocates the first log within an explicitly
inventoried genesis name. Unknown key z is a reader-rejection fixture. The union
equation specifies writer treatment of physical keys, but this gate does not
enumerate arbitrary growth of the stream-name namespace or all region graphs.

## Genesis, first append and paired-floor recovery

`GenesisRetained` grants **no covered prefix**, even if data allocations or an
empty log exist. A captured initial anchor requires the same sequence-0 block
and generation to remain. Missing/reused anchors or unexplained nonzero starts
are errors; an empty captured log is not optional. Generation 0 is valid.

Captured `first_log = None`, with next-log floor 0, is durable evidence that no
earlier log prefix existed. The reader accepts either no current logs or a
complete contiguous current chain **starting at sequence 0**. Current metadata
and actual ordinary LP validation supply the new chain's identity/commit proof;
the newly allocated slot need not have generation 0. The positive witness reaches
first append, final LP, crash **before replacement seal 3**, and successful replay
under seal 2 at generation 1. No birth LP is invented. Another witness reaches a
provisional first append and normal rollback before admission, without applying
an uncommitted effect. A normal rollback action abstracts correctly restored and
fenced undo; it is not a caller-supplied permission to ignore an unresolved tail.

ClosedEmpty replay tolerates still-present covered blocks and checks any visible
closing block against its recorded block/generation. Uncovered tails start at
the exact successor and remain contiguous. It does not dereference a deleted
closing LP. A closed declaration alone is not enough to create cut authority:
genesis has none; retained maintenance declarations are observations only.

On reopen, each restored counter is the maximum of its captured floor and the
current physical next sequence in **that same namespace**. Object floors never
substitute for undo floors. Empty a's 5/6 and closed b's 3/4 survive even with no
physical data left. Future allocation validates all checked successors before
making any allocation; separate object and undo overflow cases reject without
wrapping. `MaxSeq = 7` is a finite quotient of the checked integer boundary,
not a runtime sequence cap. A forged maximum closed sequence cannot wrap its
required next-log position to zero.

## Dependency policy and limits

The staged policy is explicit: retain immutable layout registries and PGC
authority. The maintenance namespace m can be observed as closed, but PGC,
control, carrier and copy observations do not become application/relocation cuts.
Layout and PGC availability are protected dependency predicates in the model;
their page graphs, byte validation and old/new sharing are not expanded here.
**Keeping all PGC history is not the final goal.** Self-contained completed-epoch,
GC-progress/control replacement and safe PGC/control history rollover/reclamation
remain required within the overall GC goal, through a later protocol and gate.

The model assumes committed seal identities and immutable selected contract
bodies, with prior nonce/scope/count/digest closure. It is not another proof of
the control codec, SHA-256, singleton LP scanner or same-serial retry isolation.
Current raw descriptors are assumed to have passed physical allocation/header/
generation/ownership checks; exact captured-anchor reuse is tested separately.
The final-LP action abstracts actual ordinary commit proof. Preserving applied
effects after closed-prefix removal assumes genuine GCRL2/nonobject class
discharges from the other protocol components. A contract inventory is not an
object lookup map and never mints certificates for unrelocated ordinary records.

These are fixed finite trajectories, **not arbitrary histories or all graphs**:
two scopes, five named keys plus one malformed unknown-key token, seals 1..3,
construction pc 0..5, current log/data sequence sets within 0..7, generation 0/1,
one ordinary provisional/final transaction and at most one crash. Recovery reads
the chosen authority, rolls back unresolved tails, restores counters and plans a
checked future allocation. The allocation plan does not publish another object
or model concurrent writers. The state space includes rejection of malformed
authorities and capture refusal for unresolved transactions. Weak fairness of
the progressing finite Step action checks eventual admission or explicit error;
specific successful-resume states have separate reachability witnesses.

No depth/state constraint, simulation or symmetry reduction is used. TLC uses
fingerprints, not a collision-free mathematical proof. There is no Rust
refinement, arbitrary byte-tear/flush proof, allocation implementation proof,
unbounded sequence/exhaustion proof, independent rollback-byte proof or formal
composition of all previous modules. No production constructor or activation is
authorized merely by this standalone local run; parent reproduction and source
review remain separate.

## Executed checks and frozen evidence

The authoritative local snapshot is
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-capture-inventory-full-1/`:
**105/105 matched: 54 positive checks (27 safety + 27 fair termination),
42 unsafe fault controls and 9 reachability witnesses**, in **62.310 seconds**
summed TLC runtime. Session 25273 is terminal, exit 0. All 108 executable source/
frozen-input hashes, 105 log hashes and the current/frozen jar were verified.
Every positive search drained its queue. Inputs are frozen for parent
reproduction; this README is informational and not an executable input.

| Positive family (safety and fair termination) | Generated | Distinct |
| --- | ---: | ---: |
| Normal / object-only / undo-only / resolved / retained maintenance roles | 53 | 48 |
| Incomplete or abandoned capture | 8 | 8 |
| Object/undo future-allocation overflow | 16 | 12 |
| Each malformed authority fixture | 7 | 6 |

The exact names, categories and targets are in `checks.json`. Writer controls
cover omitted unchanged streams, dropped regions, forged genesis, regressed cuts/
floors, skipped unresolved/abandoned transactions, closed cuts without a final
LP, genesis prefix grants/removal, missing paired floors and dependency retirement.
Reader controls cover visible omissions, missing/reused/nonzero anchors, scope,
malformed selected bodies, old-seal fallback, namespace floor confusion, overflow
and rollback omission. Maintenance cut controls are named for each retained role.

The nine witnesses are separate from unsafe controls: committed first append
before the next seal; provisional first append rollback; repeated seals with
old-head removal and preserved inventory; genesis-to-closed transition; exact
paired ClosedEmpty floors; data-only genesis; a retained empty genesis anchor;
checked overflow rejection; and rejection of a missing initial anchor.

| Artifact | SHA-256 |
| --- | --- |
| CaptureInventory.tla | `c8b515ddb2c07a11c4bf5f75d481a920a32122d609884b12f7af5d528a6534dd` |
| checks.json | `03a34d43393888729aebead8264730a2d8f655256d33d3f28b96b5a4066bde84` |
| check.py | `6e7e3750c0487c057e3e5e6b66932e620945077b07ab0f240794739f62146a13` |
| freeze.json | `c8d599e298fc3401bc6d0508fe13841034d879e18f716f610970c0055892d893` |
| report.json | `43cef77a4f31b908d8d09f1fafd3408cc60da4cb987b81a51009c3254174b1d9` |

From the worktree, choose a new output directory outside git:

```sh
python3 tests/transaction_gc_tla/scan_capture_inventory/check.py \
  --workers 2 --timeout 120 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/scan-capture-inventory-reproduce
```

The copied standalone runner snapshots the module, configs, manifest, itself and
jar bytes once, hashes them, and executes the captured runner with readonly
captured inputs. Nonempty output reuse is rejected. Freeze/report artifacts keep
exact commands, tool versions, per-check outcomes/counts and log hashes. Unsafe
controls and witnesses require exit 12 with exactly the named invariant; parse
errors/timeouts cannot match. A final check verifies captured bytes unchanged.
Heap and timeout settings are tool settings, not product memory/work caps.

Smoke 1's corrected forward-reference error and subsequent four/eight-check
smoke runs are preserved outside git. Only the full-1 hashes above describe this
105-check snapshot. Changed files are confined to this new subtree: one module,
105 configs, manifest, copied runner and README. No accepted gate, Rust runtime,
measurement harness, Cargo input, stage or commit was changed in this lane.
