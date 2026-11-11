# Exclusive finalization: one semantic readback

**GO for the narrow native adapter described below.** Final TLC evidence matched
28/28 expectations: four exhaustive safe runs, fourteen fault counterexamples,
and ten reachability witnesses. Safe runs explored 407,634 distinct states in
total. This is bounded model evidence plus a source-level equivalence argument;
it is not a machine-checked refinement of Rust or a performance measurement.

Only this new directory was written by this task. No Rust edits, commits, or
external project interactions were made. Other tasks were concurrently editing
the shared worktree; their files were not changed by this task.

## Precise native adapter

1. Add a read-only `pub(crate) fn selected_seal(&self) -> ControlSeal` accessor
   to `ValidatedControlBundle`, returning its existing `self.selected_seal`.
   `ControlSeal` already implements `Copy`; expose no new constructor or mutation.
2. In `ControlReservation::verify_finish`, retain the barrier/reader/registered
   plan validation, completion-or-stabilization gate, complete-extents check,
   last-record-is-seal check, and checked construction of the expected LP.
3. Replace the preliminary `PhysicalInventory::scan` + `ControlAttemptCursor`
   + `ControlSealCursor` pass with the existing, unchanged
   `ValidatedControlBundle::read_selected(&reservation.reader, publisher)?`.
   Require `Some`; keep the returned bundle for the eventual verified token.
4. Obtain its retained seal. Compare `seal.position()` with the reserved log
   claim: **block, generation, sequence, entry index, and stream**. Compare the
   **entire** `seal.entry()` with the expected `TxLogEntry` constructed above.
   Compare the **entire** `selected.envelope()` with the publication envelope.
   Do not reduce these comparisons to serial, nonce, batch ID, or data pointer.
   Scope/incarnation remain bound by the existing barrier, reader, decoded full
   envelope, semantic scan, and acknowledged receipt identity checks.
5. In the existing acknowledged branch (`!failed && next_record == records.len()`),
   require the actual `last_receipt`, call **`receipt.validate_current(view)?`**
   on the same publisher mapping, then retain all receipt block/generation/
   sequence/entry/stream/preimage comparisons against the selected seal and
   expected LP. An accessor alone does not replace current-receipt validation.
6. Keep `slot.take()` after every fallible check. Keep the selected bundle in
   `VerifiedControlPublication` and leave preparation, installation, pending
   release, and retirement protocols unchanged.

All of this remains inside the same existing exclusive capture barrier. The
accessor returns observation already certified by the semantic bundle; it must
not become a way to construct a bundle from a raw seal. No recovery changes are
needed or recommended. No envelope reread or second head selection is needed.

"One readback" means one call to the existing semantic reader. Its log-only
bootstrap and subsequent complete physical inventory passes both remain.

## Why the two attempt inputs are equivalent on success

Both inputs have Rust type `PhysicalInventory`, but they have different content:

| Property | `attempts::inventory` | `PhysicalInventory::scan` |
| --- | --- | --- |
| Block traversal | Every metadata slot | Allocation heads; validate every span member; advance by span length |
| Included logs | Control and carrier only | Every supported live log stream |
| Data headers/chunks | Not read or indexed | Validated and indexed, including sequence/floor checks |
| Extent/reserved-field validation | Maintenance log anchor and single-block identity | Complete live allocation identity, including reserved fields |
| Maintenance log header/count/sequence | Validates identity, capacity, checked successor; sorts and rejects duplicate sequences | Same relevant log checks, plus full-inventory restrictions |
| Failure on unrelated invalid data | May still select a head | Rejects |

Both use the same storage incarnation and requested region. On successful full
scan, every live maintenance log is a one-block anchored allocation. It cannot
be hidden inside a data extent: the full scan checks every span member for equal
kind/owner/anchor/length/generation. Therefore both builders copy the same
`(block, generation, sequence)` descriptors for each maintenance stream and sort
them identically. A data-only stream with no log descriptors is irrelevant.

`ControlAttemptCursor::step` uses the inventory scope and the logs of precisely
the control and carrier streams. It does not consume object/undo chunks, data
floors, or unrelated stream descriptors. It revalidates the same headers/LPs,
records the same provisional and committed attempts, and supplies the same seal
reducer. Its observed allocation maxima are not used by this finalization path.

The semantic reader already does its own log-only bootstrap, selected-envelope
and carrier-closure checks, then complete `PhysicalInventory::scan` for **every**
mapped region, followed by semantic validation. Thus a successful candidate
retains every full-scan rejection that the preliminary scan imposed.

This yields both directions under stable mapped views:

- Legacy success implies identical bootstrap head and successful semantic
  validation; the candidate sees the same seal, envelope, and receipt facts.
- Candidate success implies the full publisher scan succeeded. Its maintenance
  projection therefore equals bootstrap's. The legacy preliminary scan selects
  the same exact seal and passes its receipt checks, then its semantic read
  returns the same authority.

Failure **diagnostic order and work performed before an error can change**.
Success/rejection, selected authority, reservation retention, and publication
ordering are the equivalence target; identical error strings and failing-path
I/O counts are not. On malformed data, bootstrap may select the newest head and
then reject full semantics. It must never try an older body after that failure.

## Checks that cannot be removed

- A semantically valid seal need only be inside the visible entry count. The
  append receipt additionally requires the terminal `next_block`, exactly the
  last visible entry, matching storage identity, and current preimage. The
  `FaultReceiptCurrent` trace accepts a nonterminal receipt if this is dropped.
- Same envelope does not establish the reserved physical LP. Position and full
  LP mutations each produce an acceptance mismatch when their checks are omitted.
- A readable seal is not a durability fence. Lost acknowledgement still requires
  exact final-seal stabilization before finalization; no receipt is fabricated.
- The bootstrap inventory cannot replace the semantic inventory. The inventory
  fault and witness demonstrate a selectable head alongside invalid data.
- Verification creates no retirement permission. Installation and the existing
  source/pin/lease/retirement checks remain separate. The model checks necessary
  installation-before-retirement and pending-release order only.

## Models and limits

`InventoryProjection.tla` independently walks a bounded allocation image with
the two traversal algorithms. Safe bounds are 2, 3, and 4 blocks with 14 descriptor
classes per slot, including two-block data spans, duplicate log sequences,
unrelated logs, corrupt headers, reserved bits, and sequence exhaustion. It
checks `full success => bootstrap success and identical maintenance projection`.
Generation/scope are shared immutable inputs, so this model omits their numeric
values. It abstracts header validity and does not reproduce byte decoding or
every full-inventory rejection. The source argument above covers the projection.

`Finalization.tla` separately executes the legacy and candidate check sequences
against one immutable snapshot. SafeProtocol crosses 27 scenario classes, two
acknowledgement modes, seven receipt classes, and fourteen physical/semantic
health classes (5,292 initial combinations). It can begin with an unstabilized
lost acknowledgement or take a successful exact stabilization first. Semantic
payload validators are independent validity predicates, not implementations of
the replay/copy/moving proofs; they are intentionally unchanged by the adapter.
Some independent field perturbations overapproximate realizable well-formed LPs.

The model checks bidirectional acceptance, exact selected authority, full semantic
validation, retention on rejection, pending release, retirement order, and a
successful-path reduction from four abstract scan stages to two. Those counters
are **not** counts of mapped reads or bytes. Crash witnesses terminate the online
run and check accepted evidence was durable; they do not model complete recovery.
No liveness claim, concurrent mutation tolerance, or general GC correctness proof
is made. Exclusive view stability is required, not supplied by readback itself.

## Frozen evidence and reproduction

The authoritative run is [evidence-final/report.json](evidence-final/report.json).
[RESULTS.md](RESULTS.md) lists every expected result. Each case has a complete
compressed TLC log including the fault/witness state trace. `freeze.json` records
the inspected runtime source hashes, repository HEAD, Java version, model/config
hashes, and TLC jar identity. Runtime source snapshots, exact executed inputs,
and the TLC jar are included. `SHA256.json` covers every evidence file except
itself. `ARCHIVE_SHA256.json` covers the final report, runnable model inputs,
and the frozen evidence; `archive.sha256` identifies the tar archive.

From this directory, a fresh run can be made entirely within its ownership:

```sh
python3 check.py --output evidence-recheck --jar evidence-final/tools/tla2tools.jar
```

The runner refuses an existing output directory, requires TLC exit 0 plus a
drained queue for safe cases, and exit 12 with the exact named invariant and a
multi-state trace for faults/witnesses. Parsing errors and timeouts do not count
as expected failures. The final run uses one TLC worker per case, four cases in
parallel, `-seed 1 -fp 0`, and a 512 MiB heap per process.

The supplied ~393 ms offset-distinct finalization observation motivates removing
the extra publisher inventory/attempt/seal scan and envelope read. This task did
not rerun that benchmark or predict the speedup. Full semantic mapped reads stay
in place. Runtime implementation and its targeted native tests remain future
work; the requested model-first GO is complete.
