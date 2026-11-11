# Pinned E materialization receipts for F reconciliation

Baseline: `e835cc015d3497d74ea9277fc4dbf9926f84df01`. Model/design only;
no runtime edits or commits. Final decision and TLC totals: [RESULTS.md](RESULTS.md).

**Safety/design GO after 54/54 TLC expectations matched. Performance/implementation
NO-GO for implementing the first-stage sealed-only design on the current
fixture.** Its 1024 distinct objects can fit one 512 KiB writable data block,
so the anticipated hit rate is low. A native prototype needs a measured
sealed-source fixture. The active-tail body-only alternative below needs
separate validation.

## Decision and scope

The narrow candidate is an optional, bounded, process-local receipt for
`RetainedObjectInventory::materialize`. Produce it during admitted
ParallelSnapshot E tracing, then consume it only when the fresh F inventory
selects the **exact same candidate and physical source**. Leave the following
two calls in `RetainedClosing::Reconcile` unchanged: shared-directory
reconciliation and ObjectTable installation. They validate different facts.
No source-validation receipt becomes liveness, copy, publication, or retirement
authority.

The optimization benchmark recorded these profiles before this review.

| Profile | Observed time | Consequence |
| --- | ---: | --- |
| Table final pause | ~2670 ms | Mostly exclusive copy/finish/allocation fences |
| Table source validation | ~11 ms | Reject a new generic interface for this saving |
| Quiet distinct offset close | ~398 ms | Investigate F materialization subphase |
| Offset finalize / prepare / retire | ~373 / 104 / 155 ms | Separate costs, not all saved by this design |

The 398 ms includes materialization, directory and heap admission, and other
closing work. The optimization benchmark now times those operations separately.

The full prepared-maintenance proposal still needs a coherent immutable
application/control/physical-inventory cut across admitted writes. Final
control metadata includes current endpoints, allocator state, this cycle's
copies and linear reconciliation. Final verification authenticates newly
written output. Those operations cannot be moved wholesale into E tracing.
An epoch-stable F census alone also does not capture host/volatile roots or
anonymous/new-stream commits. This receipt avoids that broad interface.

## Native contract

1. **Eligibility before optional reads.** Start from the existing captured E
   inventory, layouts and mapped cohort, protected by retained-GC admission.
   Select only fully sealed object source chunks whose metadata read footprint
   is stable under admitted appends. Establish eligibility under the initial
   exclusive capture boundary, or from a stable descriptor certified there;
   do not race mutable tail inspection in the worker to infer eligibility.
   Active tails, unsupported backends, oversize records and exhausted capacity
   use the ordinary F path. Sealed source protection must cover both the
   record bytes and metadata consulted by the validator. A backing `Arc` alone
   does not pin physical generations.
2. **Complete proof, not trace completion.** The private constructor must run
   all checks equivalent to `ObjectCandidate::validate_materialize` and the
   region/base translation in `RetainedObjectInventory::materialize`.
   Existing `RetainedGraphView::prepare_object` validates frames, spans and
   copied-source CRC, but does not supply that complete proof. An initial
   prototype can call the existing materializer on eligible E sources during
   tracing and save its small winner metadata; it must not rebrand the current
   trace result. Reusing completed subchecks is a later, separately reviewed
   optimization. Preserve ordinary publication checks, selected copy/moving
   checks, direct-format rejection and complete extent validation.
3. **Opaque ownership and exact identity.** Place a private receipt beside
   `ObjectCandidate`/`RetainedObjectInventory`, where `ObjectCandidate` already
   has full `Eq` over private ordinary/carried/moving publication evidence.
   Retain candidate, owned `RecoveredObjectWinner`, incarnation/cohort,
   generation/extent, region routing and composite byte base, plus canonical
   backing identity and translated offset for the entire `24 + record_len`
   range. `storage_coordination_key_for_range` is the existing backing-identity
   mechanism. No match by ID/version, length, CRC, epoch, or local offset alone.
   A newly built composite mapping may have a different Arc with the same
   backing; pointer-only comparison is a safe miss, not a useful general key.
4. **Cycle binding and source lifetime.** The receipt pool belongs to the
   captured E cut/cycle. Join every worker before accepting its completed
   receipts. At the existing completed-E handoff, bind/compare the exact
   acknowledged completed manifest, immutable E cut, selected C authority and
   attached cohort. Discard on mismatch, recovery, uncertainty or cancellation.
   Preserve the existing join-before-source-release Drop ordering. Carry the
   pool into F closing, while E protection is still held, and consume/drop it
   before the F seal releases E. Do not keep it through WholeDead/Mixed or add
   source pins that impede cleanup. Own F delta/context publications do not
   retroactively invalidate a successfully transferred E pool.
5. **Current F selection is mandatory.** Under the existing exclusive permit,
   capture the normal fresh F inventory and complete accepted frontier,
   including anonymous counts and newly issued streams. Compute changed
   versions and enumerate the ordinary E-union-delta survivors. For each
   object, compare its fresh private candidate and physical/backing route to
   the receipt; only a complete match may return its winner instead of calling
   `materialize`. An unrelated commit may advance F while leaving a receipt
   usable. There is deliberately no requirement that the E and F application
   frontiers be equal. There is also no permission to reuse the E census as F.
6. **Installation and roots remain exclusive.** Preserve
   `reconcile_recovered_persistent_object_winner`, its exact source/CAS checks,
   `install_persistent_object_directory_entry`, full heap ABI/framing checks,
   local alias handling, layout merging and current durable/host/bridge/volatile
   root traversal. A valid receipt can still be rejected by current native
   admission. Keep the F union publication, context seal and retirement rules.
   A root can change without any application-frontier increment.
7. **Failures are misses.** Optional preparation failure stores no usable
   receipt and must not abort tracing merely because a speculative E result
   failed. A newer F source may be valid. Ordinary tracing errors keep their
   current behavior. On a miss, call the original materializer once and report
   its current error normally. Never reuse a partial validator or resurrect a
   receipt after a crash. Lost E acknowledgement follows durable selection and
   the existing recovery fallback.
8. **Bound the speculation.** Use a single cycle-wide slot/metadata-byte budget
   shared by all workers, pending results and the joined pool. Reserve before
   optional validation, release on failure, and never build unbounded
   per-worker maps before truncating at join. Bound optional source length and
   total speculative bytes as an additional scheduling policy. At most one
   speculative attempt per eligible E record, zero retry rounds after F
   mismatch; fall back while already exclusive. No unbounded stale-plan loop.
   The existing materializer is synchronous and can read full records and walk
   spans; this proposal does not claim bounded validation latency or improved
   peak RAM merely because the retained receipt is small.

Conceptual private interface (not a new collector/public/backend trait):

```text
prepare_E_receipt(protected E candidate, reserved slot) -> receipt | miss
F_inventory.try_receipt(id, receipt, exclusive cycle binding) -> winner | miss
miss -> F_inventory.materialize(id)       // existing behavior
winner -> existing runtime reconcile -> existing ObjectTable install
```

RetainedGraph keeps its current exclusive path and can provide no pool.
Table and in-place-offset ParallelSnapshot use the same optional handoff.
MVCC selection remains durable F selection, never a worker lookup in the live
ObjectTable or a transaction-local snapshot. Retained moving-offset builds
retain their existing path; a moving rebind is a receipt miss in this stage.

## Model and review boundaries

[TracePreparation.tla](TracePreparation.tla) models three objects, two marked E
objects, up to two accepted commits, one same-version relocation, a region
change, a backing/translation change, one authority/store/cycle replacement,
one runtime-root exposure, a native-admission conflict and one crash. The
private candidate tuple abstracts all native fields above. `mapping` represents
canonical backing and translated range independently of incarnation. Native
CRC collision resistance and actual struct decoding are assumptions, not a
result of finite-state checking.

Preparation uses two abstract units per record. It models one serialized
reservation from a global cache pool, including the unfinished receipt, not a
proof of a concurrent allocator implementation. Ineligible/full-cache records
skip optional reads entirely. The regular trace is abstracted as successful
except for the independently modeled optional materialization failure.
`BadInput` makes E object 2's materialization fail; a newer version can become
valid at F. The model checks both current failure and superseded-error fallback.

The native-admission conflict models an independent check still required after
materialization. It does not prove the directory/heap implementation. Durable
selection, E marking, root-closure construction, physical pin enforcement and
F seal persistence are abstract protocol operations. A crash joins/cancels
workers and discards volatile receipts atomically; process termination is not
claimed to execute Rust destructors. Source protection is reestablished during
modeled recovery before any further reads.

Addressing and MVCC configurations explicitly label the intended compatibility
matrix; they do not change this protocol's transitions or prove feature builds.
Retained configurations do exercise a different path: no speculative receipt
and no admitted application churn. No temporal fairness or unbounded progress
theorem is claimed. Bounded attempts plus successful fallback witnesses show
that this optimization introduces no retry requirement into the existing
exclusive path; callers still need to poll the collector.

The Astra review requested the active-tail read guard, superseded-error witness,
canonical backing identity, total pending-worker cache cap and preservation of
native ABI checks. The final model includes those protocol boundaries. Review
provenance and native source hashes are frozen beside the TLC evidence.

## Performance gate for a later native prototype

The existing distinct fixture must remain a negative control. Do not silently
replace it with a favorable workload or force production chunks to seal merely
to manufacture hits. Before a runtime edit, propose this additional fixture:

1. Publish the same target graph through the normal API, then force ordinary
   object-data rollover with sufficient normal publications to exceed the
   **actual configured chunk capacity**, which may span multiple 512 KiB blocks.
   Keep the 1024 target survivors in earlier sealed chunks and a known survivor
   in the current active tail. Verify their physical source states; do not infer
   sealed status from byte counts or patch storage headers.
2. First profile unmodified code on that fixture: materialize, runtime reconcile
   and ObjectTable install separately, plus sealed/active target counts and
   bytes. If materialize is still a small cost, stop without implementing the
   receipt. The existing ~398 ms aggregate does not answer this question.
3. Only if that baseline supports the target, compare baseline/prototype on
   identical sealed, original active-tail and churned fixtures. Update selected
   targets during admitted trace to prove changed-source misses, alongside
   unchanged-source hits. Include a tiny pool and no pool to exercise bounded
   fallback. Compare table/offset and MVCC profiles without changing collectors.

Measure F materialize, shared-directory reconciliation and ObjectTable install
separately for table/offset, quiet and churned distinct/alias workloads. Record
eligible sealed-source bytes, hit/miss reasons, source reads/CRC bytes avoided,
optional trace CPU/wall time, pool peak including pending workers, initial and
final pauses and end-to-end completion. F capture/root/ABI/copy/fence counts must
not be represented as work saved by this receipt.

Only retain a runtime prototype if actual saved F materialization cost exceeds
lookup/receipt cost and the final pause improves consistently without material
trace/total-time regression. If eligibility or measured materialization cost is
small, stop this lane; do not grow a generic prepared-maintenance interface to
justify it. The currently available aggregate offset profile identifies a
plausible target, not that performance result.

### Active-tail alternative, not approved by the current model

A narrow alternative is to split materialization into an immutable record-body
proof and an exclusive physical/source check. Capture the exact committed E
candidate, source range and lifetime protection at E; have the worker validate
only stable record bytes using that descriptor, without reading mutable chunk
tail/header/link fields. At F, match the current candidate and backing, then
validate current headers, generation/extent coverage, framing and tail bounds
under the permit before reusing the body proof. Keep current directory, heap
ABI and root checks. Appends may grow the tail without changing the selected
record; that must be a modeled successful case, not automatic global staleness.

This could hit the current fixture, but the existing `validate_materialize`
does not provide that split: it calls `locate_data_record_offset`, which reads
current chunk metadata/tail, and validates spans/publication framing as well as
body data. Copied/moving candidates validate full CRC; ordinary candidates
primarily validate publication/header/extent metadata and map payload ranges.
Do not count all ordinary materialization time as removable CRC/ABI work.
Existing trace completion is also not a complete body proof for this
purpose. Retained source protection must be shown to forbid overwrite/reuse of
the entire range while allowing append changes elsewhere. Multi-block physical
checks are not automatically constant-cost. No cached proof may include mutable
metadata as if it were immutable, or substitute for current publication evidence.

Therefore this is a **separate NO-GO pending a precise native split and model**.
The present model deliberately fails `FaultActiveTail` on any optional tail
read. Extending the receipt to active tails requires new safe append-overlap,
header/tail revalidation, truncation/reuse, wrong-range, stale-body, current-F
selection and fallback cases. It must demonstrate saved materialization work
without duplicating the same full validation at F. Do not simply relax the
sealed eligibility guard in this model or in Rust.

Reproduce from this folder (new output directory):

```sh
python3 check.py --jar /home/shisoft/.local/lib/tla2tools.jar --output-dir replay
```

Use the jar SHA-256 and Java version recorded by the frozen run. The runner
copies every model/config/runner input, fixes seed/fingerprint/worker settings,
requires exhaustive zero-queue safe completions and exact exit-12 named
counterexamples for faults and negated witnesses, and stores complete compressed
logs. A witness is reachability evidence, not a passing safety configuration.
The evidence directory was renamed after completion; its archive-location
record explains historical absolute command paths. Frozen inputs can also be
replayed directly with `python3 evidence/inputs/check.py --jar ... --output-dir replay`.
