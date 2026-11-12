# Scoped native admission and recovery review

> Later modeled recovery variant: [reconstructed timestamp floor](recovery-floor/README.md)
> permits a lower post-restart watermark when all old application snapshots die,
> nonobject state is coherently rebased, and retained E uses exact physical views.
> This conditionally supersedes the explicit monotonic timestamp-floor requirement
> below; it does not weaken publication identity or ancestry retention.


Read-only source review during parent integration after model-first commit
`ae4cd0b884d56b5349e98feec9f71c69cfae2cd4`. Runtime WIP belongs to the parent/workers.
The original protocol model and canonical receipts are unchanged.

## Two attached Stores

Existing-persistent-version updates may use a shared owned publication guard
without the sole-Store relocation guard, provided no reference carrier needs
promotion/relocation. `region_runtime.rs::visibility` clones shared visibility;
CC operations and MVCC certification use the shared runtime authority and actual
granule read/write sets. Store count is absent from `ForwardChain.tla`: two
writers serialized by one shared gate already cover the abstract update case.
An old snapshot can coexist with another writer's commit. This is a protocol
binding, not qualification of all native multi-Store installation paths.

Required native guard contract:

- Acquire/check the owned gate under `gc_state`; retain the token, not its mutex,
  from predecessor selection through body persistence, cell installation,
  durable decision, shared outcome/watermark publication and terminal completion.
- Gate ownership is tied to runtime, transaction/publication and admission;
  retries must retain or revalidate that ownership. Normal abort unlocks only
  after installing all durable orphan ancestry. Uncertain LP outcomes quarantine
  before releasing execution; dropping a token must not reopen unsafe admission.
- Both directions of exclusion must be checked atomically: chain preparation
  rejects active physical maintenance/capture exclusion, and physical GC,
  movement, recovery repair and cleaner admission reject an owned chain gate.
  Preserve existing user-admission policy during retained-E tracing; do not
  reject the entire period merely because a durable E is pending.
- Keep normal granule permissions/certification. Refresh physical tails under
  the gate, including aborted nodes. The model's global `observed` comparison is
  only its all-writers-touch-all-objects footprint, not a new native global
  stale-snapshot rejection rule. Avoid waiting for a gate while holding locks
  that its owner must acquire; choose one consistent acquisition order.
- Promotion from volatile handles, new undisclosed carriers, or any commit that
  actually rewrites existing raw roots still requires the applicable sole-Store
  relocation/fixup contract. Validate the effect classification again after
  preparation so promotion cannot appear after admission was chosen.
- Every Store must share the outcome registry/coordinator and see the same
  physical cells. Store-local latest payload caches cannot bypass chain/snapshot
  resolution. CC uses the selected policy's shared metadata.

**Additional atomicity obligation:** independent file opens create separate
mapping locks. See [mapping-lock/README.md](mapping-lock/README.md). A global
writer gate alone does not make a concurrently read cell atomic across those
mappings. The added bounded model passes with a common lock and supplies a
counterexample with separate locks. Resolve this before claiming multi-Store
cell safety. No runtime fix was made here.

## Recovery after ordinary logs have been retired

`ControlFloors` currently records allocation/stream/GC floors and application
commit counts; those counts are not MVCC timestamps. Add an explicit selected
visibility timestamp floor to checkpoint authority, including retained-E cut
requirements. Carry it forward monotonically even when no surviving object
happens to have the maximum timestamp. Preserve namespace nonreuse floors too.

Checkpoint authority must certify physical committed membership/outcomes and
any selected relocation/replacement topology, not just latest object winners.
Scan all complete, valid generation-qualified chain bundles within admitted
chunk tails, including bodies without LPs. Rebuild cells from effective immutable
predecessors and selected checkpoints; unproved members remain aborted and are
still traversable. A publication-key lookup alone must never promote an orphan.

An aborted node can be an admitted alias/intermediate or a committed descendant's
recovery predecessor. Its lack of an ordinary LP means the selected checkpoint
needs structural ancestry retention distinct from committed-member evidence.
Do not forge an LP/committed origin for it or discard it via current-winner
reduction. For a retained chain, certify the orphan's physical identity,
immutable bundle integrity and predecessor relationship (or retain the native
input that establishes them). Such evidence preserves structure, not visibility.

Before deleting an ancestor or old log, select replacement authority that closes
all surviving application aliases, registered snapshots, retained-E views and
recovery ancestry. Only then install replacement topology and retire/reuse the
old generation. Cells are reconstructed, never recovery authority. Keep
ordinary E tracing interleaved as supported; physical rewrite/retirement retains
existing quiescent admission. None of this authorizes disabling collectors,
turning pruning into a no-op, or making the whole tracing cycle stop-the-world.
