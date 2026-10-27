# Allocation/header/LP publication: finite crash gate proposal

The original 62-check gate was accepted at `daaa94ef32`. The current 138-check
source extends it for generic cross-owner/cross-kind reuse; this extension needs
independent acceptance before broadening runtime repair.

This independent gate fills a demonstrated gap in `scan_retirement_repair`.
That earlier model includes independently persisted span metadata and explicitly
rejects mixed-generation allocation, but does not model allocation headers or
stale LP visibility. Existing gates and runtime files are unchanged here. Parent
independent verification is required before dependent repair/activation.

## Actual code seams and current gaps

`block_region/control_reservation.rs::initialize_control_extent` originally
wrote Active block metadata before the new empty header. Carver has changed that
reserved path to: validate claim/predecessor; write **empty header**, flush/fence;
write every Active metadata cell, flush/fence the range; then predecessor link,
flush/fence; then update RAM stream cursors. The metadata range is **not atomic**.

At review time, ordinary File/DAX `alloc_log_block` and
`alloc_data_chunk_for_class` still use metadata-first initialization. Successor
claims can use ordinary stream names, so namespace alone cannot distinguish
correctly initialized allocations. The proposed repair mode MUST NOT be enabled
globally until every relevant writer uses the ordering, or an authenticated
format discriminator provides equivalent evidence. `LegacyEmptyHeaderRepair`
is a counterexample to applying the rule while legacy writers remain possible.

No allocation repair is implemented by this gate. Carver's independent fsynced
crash-image fixtures deliberately require usable prior authority for partial
spans and are expected red against current root recovery. Current root recovery
may mutate an allocator before a later strict inventory rejects a mixed span;
the rejection-without-mutation obligation here is a proposed repair requirement,
not a claimed refinement of current Rust.

There is a second concrete ordering obligation after initialization: a new log
header count must not become durable while its slot still contains an older,
CRC-valid final LP. A RAM write of the new LP followed by count plus one final
flush/fence does not establish this ordering. Carver agrees the minimal reserved
append fix is **data fence -> exact LP write/flush/fence -> header-count
write/flush/fence**. Ordinary append paths need the same argument. This model
makes that pre-count LP durability requirement explicit and includes a
`CountBeforeLP` counterexample. Header-first allocation alone does not solve it.

## Two recovery modes, not one availability claim

`Repair = "reject"` is the conservative baseline. Mixed Active/Free or
new-Active/old-Retired spans reject without changing the image or admitting a
writer. Coherent unlinked empty allocations can be cleaned with preserved
generation; coherent linked empty tails are retained and resumed. Header-only
crashes with no Active metadata leave reusable allocation state. Those cases have
successful restart/reuse witnesses. This mode intentionally does NOT promise
recovery availability for every crash image.

`Repair = "complete"` is Hooke's conditional proposed extension. Any Active
cell, including a suffix while the head is still reusable, can anchor a candidate
only when the whole global preflight succeeds:

* header is initialized empty, correctly typed/owned, with matching extent;
* every cell is the exact new Active identity, canonical Free at the same
  generation, OR one coherent old Retired identity at generation new-minus-one; old owner
  and old kind are independent of the new allocation, with identical extent
  bounds/count across the remaining old cells; an old Log extent is singleton;
* Free and Retired alternatives cannot be mixed; owner/kind/extent/generation,
  Sealed cells and neighboring overlap conflicts reject;
* no predecessor link refers to an incomplete span;
* prior selected authority remains readable and outside the reused allocation.

Repair monotonically completes only the new Active identity, then persists the
whole span and fences before linking or writing publication data. It does not
restore old LPs, headers or object bytes. Crash during repair is scanned again.
The empty-header candidate has no explicit generation field; the all-writers
header-first premise is therefore essential, not inferred from bytes. Global
neighbor conflict is an abstract preflight input here; this gate does not prove
the runtime interval-overlap scanner.

## Persistence and bounds

The finite model uses one candidate span (one log block or three data/undo
blocks), one abstract retained-authority region, old/new owners chosen from three
abstract names, old/new log/data/undo kinds, one predecessor link, one stale
CRC-valid LP, one new LP/body, generation 0/1 (plus an injected conflict at 2), at
most two crashes and three allocation attempts. The header's stream, sequence,
count, extent and type fields persist independently. Each complete block metadata
cell persists independently; writes can reach disk **before** an explicit fence.
A successful fence requires the covered modeled state already durable. Crash
discards volatile state, preserving the independently persisted image.

Metadata-cell persistence is modeled as old-or-new for a complete record; **this
is not proof of 32-byte atomic hardware writes**. Arbitrary intra-record tears,
CRC collisions, torn predecessor pointer words, kernel/filesystem/device behavior
and arbitrary region sizes remain outside the bound. Corrupt identity fixtures
exercise rejection but do not exhaust every byte tear. Header `extent/type` fields
abstract the relevant log/data framing; real log headers imply extent one through
metadata. The retained-authority boolean is a writer obligation, not a forged
receipt available to a runtime caller.

`evidence`, `violated`, `repairWrites`, phase and attempt/crash counters are
specification monitors/process state, not new persisted formats. Fresh allocation
must preserve the consumed generation; reset-to-zero would allow an old data
reference to alias new allocation and is a named negative control. Unpublished
orphan reuse preserves its already-consumed generation, matching the existing
orphan-generation rule rather than incrementing on every cleanup.

Safety has no fairness assumptions. Liveness uses weak fairness of protocol
progress and a bound of two crashes, and means **eventual terminal success OR
explicit rejection**, not universal availability. Reachability separately proves
successful cases, including repaired partial spans and two-crash/three-attempt
reuse. This is neither an unbounded storage proof nor a general power-loss proof.

## Named checks

`checks.json` now contains 138 exact checks (original 62 plus 76 extension cases):

* 78 positives: the original 31, safety and fair terminal completion for 21
  legal cross-identity geometries, plus five new invalid-image rejection checks.
* 15 negative controls: the original 12 ordering/preflight controls plus accepting
  conflicting old Retired owners, conflicting old Retired kinds, or a multi-block
  old Log extent.
* 45 reachability witnesses: original 19, successful reuse for all 21 cross-
  identity geometries (requiring actual partial repair for three-cell cases),
  plus rejection of five new corrupt images.

The original check names remain. Every original configuration explicitly sets
`OldOwner = 7` and `OldKind` equal to its existing `Kind`; these defaults preserve
its old scenario. The owner/kind corruption fixtures now target **new Active**
metadata, rather than mislabeling a different coherent old Retired identity as
corruption. New Free-owner/Free-kind fixtures ensure malformed canonical Free
metadata remains rejected. There is no storage-format compatibility mechanism.

Cross-identity coverage uses new owner 7, old owners 7/8, and old/new log/data/undo
kinds at span one (15 nonidentical combinations). At span three only data/undo
kinds participate (six nonidentical combinations). Singleton data/undo geometry
matches generic Small/Medium allocation; old Log geometry is always one block.
Owner numbers abstract stream identities: actual-file fixtures must use each
role's correct physical namespace/tag, not blindly copy model integers into raw
owner fields. Multi-block old logs are tested as invalid images, never excluded
by an assumption that would hide their rejection path.

`Repairable` chooses an existing remaining Retired cell and requires all other
Retired cells to equal that entire old identity; it does not consult the initial
`OldOwner/OldKind` constants as a recovery oracle. Those constants only construct
initial images. Coherence alone is insufficient without matching extent bounds,
old generation + 1, known kind, singleton old-Log geometry, exact new Active and
fresh header identity, global nonoverlap, and absence of a Free/Retired hybrid.

Each witness checks a negated state predicate and must fail with that exact named
invariant; it is positive reachability evidence, not a protocol safety failure.
The legacy repair control checks `RepairUsesFreshHeader`, so it reaches actual
repair writes over stale initialization rather than merely stopping at the
initial Active-first ordering violation.

## Frozen reproduction

```sh
python3 tests/transaction_gc_tla/scan_allocation_publication/check.py \
  --workers 1 --timeout 60 \
  --output-dir "$HOME/.cache/wasmtime-gc-tlc/scan-allocation-publication-review"
```

Use a new output directory outside the repository. `--check NAME` selects cases.
The inherited snapshot runner captures and SHA-256 hashes the model, all configs,
manifest, README, runner and TLC jar; executes the captured runner/read-only
inputs; records command, exact exit/invariant, counts, elapsed time and log hash;
then checks input immutability. Parse errors, unrelated violations and timeouts
cannot count as an expected counterexample. Final worker evidence is reported
with its output directory; parent independently reproduces before activation.
