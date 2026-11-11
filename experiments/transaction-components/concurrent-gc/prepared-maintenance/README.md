# Preparing maintenance while transactions run

The optimization ledger exposes the remaining cost in exclusive reclamation.
Astra proposed moving read-only preparation out of that interval. The smallest
new capability would let a collector hand a disposable plan to the existing
coordinator. The coordinator would apply it only after acquiring exclusive
admission and checking its captured authority.

```text
prepare(pinned immutable cut, work budget) → pending | prepared plan
apply_if_current(prepared plan, exclusive admission) → stale | applied
```

The cut must bind the storage incarnation, the exact accepted publication
frontier, and the selected control authority. At installation the coordinator
also rechecks current host and volatile roots against the prepared live set.
Those roots can change without an accepted publication. The plan retains source protection while any reader relies on the captured
generations. Application writes remain
admitted while workers prepare. A stale plan is discarded. An exclusive
fallback after a bounded number of stale attempts would let maintenance
progress on a continuously writing Store.

Both collectors could use this handoff. RetainedGraph can prepare and apply
under one exclusive interval. ParallelSnapshot can prepare before taking
exclusive admission. The existing coordinator still validates current roots,
publishes durable authority, and retires covered storage. The plan is
process-local and disappears on crash. A selected seal remains the recovery
authority.

## Model scope

The finite model abstracts three identities, two accepted commits, one
authority change, one Store change, and one crash. Preparation chooses
candidates from a pinned cut. An independent check compares the selected
proof with current liveness. TLC matched all eleven outcomes. It found failures
when the protocol ignored a stamp field or a newly exposed host root, allowed a commit after
validation, unpinned a worker's view early, or retired a source before the
seal. Witnesses cover overlapping preparation and commit, stale-plan
rejection, and reclaim after recovering a selected seal.

Integration still needs a native immutable reader that can stay pinned
during application writes, exact frontier comparison for every supported
backend, and fault tests around installation and source reuse. The model
covers the proposed handoff. It leaves native control publication and
transaction admission unchanged.

```sh
python3 check.py --jar /path/to/tla2tools.jar --output-dir /tmp/prepared-maintenance-check
```

[Model](PreparedMaintenance.tla) · [Frozen results](evidence/report.json)
