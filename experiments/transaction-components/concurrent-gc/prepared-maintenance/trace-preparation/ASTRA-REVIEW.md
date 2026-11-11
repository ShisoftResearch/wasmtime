# Astra review record

Reviewer task: `01a1c4b9-170d-7802-950e-035a34abcc70`.
Review explicitly requested with model `gpt-6-astra`; authoring agent: Codex
(GPT-6). Review date: 2026-11-10 America/New_York (2026-11-11 UTC at finalization).
The reviewer performed source/model inspection, no edits or Cargo commands.

The review narrowed the first proposal after the user supplied profiling.
Source-validation reuse alone targets approximately 11 ms in the table trial,
which does not justify the broader handoff. F materialization receipts are a
more plausible offset target, subject to subphase measurement.

Native findings incorporated into README.md:

- `ObjectCandidate` already has private, complete equality over publication
  evidence. Pair it with full backing/region/base/extent identity; a winner or
  ID/version pair is insufficient.
- Current trace preparation is not equivalent to `validate_materialize`.
  Receipts must complete all its checks. Runtime and ObjectTable admission
  remain required and may reject a valid materialization receipt.
- Source-retirement protection lasts through F, so receipts can be consumed
  before F sealing without extending pins into WholeDead/Mixed.
- Active chunk metadata can change while the record bytes remain immutable.
  First-stage optional preparation is restricted to certified sealed sources.
- Speculative failure is a miss, followed by current F validation; a newer
  valid F version can supersede a failed E attempt.
- Limit total receipts including worker-local/pending reservations, not only
  the final joined map. Synchronous validation latency is not bounded by that
  memory cap.

The first model review requested a superseded-error witness and an explicit
no-active-tail-read property. The updated model also added independent backing
translation changes, a real native-admission conflict/rejection, and outstanding
cache reservations.

Final reviewer response on the updated model:

> Final updated-model read: no remaining concrete blocker in bounded protocol;
> GO conditional on final frozen TLC matrix matching.

The reviewer also explicitly retained these native obligations: global capacity
reservation, sealed-source/backing authentication, exact candidate and selected-E
binding, owned metadata without borrowed mapped slices, and unchanged fresh F,
runtime/heap/root/seal behavior. The model does not prove Rust aliasing, feature
builds, latency or speedup. This review is independent of the other Astra lane
modeling exclusive fence coalescing.

After TLC completed, the user supplied the active-tail fixture caveat. Astra
agreed that the body-only split has no approval from the 54 existing checks.
It requires a captured published range, worker reads confined to that range,
continuous protection against overwrite/reuse, and fresh F checks of all span
generations, geometry, headers, tail bounds and candidate/backing identity.
CRC evidence applies only where the source format has such a reference.
Ordinary materialization is mostly header/metadata checking; moving just its
body proof may save little. The decision remains to profile that split before
introducing an interface, or use the sealed-source fixture first.
