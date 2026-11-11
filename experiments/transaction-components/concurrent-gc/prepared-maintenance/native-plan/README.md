# Completed-E handoff and bounded two-set closing

**GO for native implementation, within the model assumptions below.** All 31
TLC checks matched: four exhaustive safe configurations, fifteen injected
faults, and twelve reachability witnesses. This is a model/design result,
not a measured speedup or a proof of the Rust implementation. Baseline reviewed:
`c94e3f80059e2a7f9a853006e95401501864abcd`. This work changes no Rust or durable formats.

The narrow specialization is an owned summary of **completed E marks only**.
It does not predict F, so intervening application commits do not make it stale.
F inventory capture, changed-version delta, directory reconciliation, current
durable/host/bridge/volatile root validation, union publication, and the F seal
remain the existing coordinator's responsibility.

## Native handoff

At the baseline, `state/parallel_snapshot.rs::collect_result` obtains a fully
joined `BTreeSet<u64>` and converts it to a consuming iterator. Later,
`state/retained_closing.rs::Gather` rereads the durable completed marks and
inserts them into `keep`. Retaining and moving the already computed set avoids
that second traversal and allocation. It retains the tree nodes until closing;
it does not claim lower peak memory in every workload.

1. Keep the joined set in `ParallelTrace`, with an optional last-imported ID.
   Resume each bounded import slice with one `range((Excluded(last), Unbounded))`
   seek, then iterate at most `slice_work` entries, stopping for `needs_flush`.
   Advance the cursor only after successful import. Empty sets are valid.
   Use `Option<u64>` and excluded bounds, never `last + 1`, so zero and
   `u64::MAX` remain representable. An uncertain error discards the volatile
   cursor/set along with poisoned collector state; it must not skip a failed ID.
2. `finish_parallel_import` means Marked, not committed Complete. Retain the set
   across the final flush. Bind it only when `flush_paged_gc` succeeds, a fresh
   publication is recorded, `collector.complete()` is true, and the exact
   committed manifest reference/anchor is installed. The complete set must
   have been imported, not merely a matching subset or a worker count.
3. The shared, optional handoff is conceptually
   `CompletedEMarks { manifest: GcPageRef, marks: BTreeSet<u64> }`.
   Keep it cycle-local. The whole `GcPageRef` matters: incarnation, physical
   generation/address, epoch, sequence, checksum, and the other encoded fields.
   Epoch or mark count alone is not an identity. Do not attach an old set to a
   newly selected reference, even if both sets have equal counts.
4. Under exclusive F admission, consume the option only if its reference equals
   the selected completed-E reference, with no pending uncertainty or recapture.
   Move ownership into closing; otherwise discard it and use bounded `Gather`
   from the selected durable completed tree. Recovery reconstructs no volatile
   handoff. `RetainedGraph` can supply no summary and use this same fallback;
   its mode support and the public collector interface need not change.
5. Retain the existing E source/retirement protection through F sealing. An
   owned set does not replace source protection. Once closing owns the set,
   its own AddDelta publications legitimately advance the current manifest.
   Compare the E reference at transfer, not against those later Keep manifests.

This is smaller than introducing a background mark reader. A background reader
would also need a pinned immutable mark root, completion/error/cancellation
state, and an exact reference-bound handoff. The modeled ordered-reader path is
the existing exclusive fallback, not a new asynchronous reader implementation.

## Closing without an eager union

Keep `E` and changed-version `D` in separate owned ordered sets. Capture moves
them; it neither clones D nor performs an unbudgeted `E.extend(D)`.

| Operation | Two-set behavior |
| --- | --- |
| Membership during root validation | `E.contains(id) || D.contains(id)`, plus the existing F inventory check |
| Reconcile successor after `last` | Seek each set strictly after `last`; return the smaller available ID |
| Equal successors | Emit once; the next excluded-bound seek advances both |
| Empty/exhausted set | Use the other set; finish only when both are exhausted |
| AddDelta | Preserve D through reconciliation and roots; use an independent cursor/iterator and pending ID |
| Yield/flush during AddDelta | Keep the pending ID until `retain_completed` accepts it |

The existing one-object reconciliation step remains bounded in enumeration;
it may still materialize/validate a full record synchronously. Two tree seeks
per successor cost logarithmic time. Import uses one seek per slice. An
alternative consuming D iterator is compatible only after all root membership
checks finish; it must preserve the pending-ID protocol. No extra shared
collector trait or durable wire field is required.

Intermediate Keep publications can persist a prefix of D without an F context.
After a crash the selected completed marks may therefore be a conservative
superset of original E. Recovery gathers that selected tree and computes fresh
F/D/root validation, then completes the union and F seal. An intermediate
completed mark manifest never grants retirement authority.

## Checked evidence and scope

[Model](CompletedEHandoff.tla), [case manifest](checks.json),
[frozen report](evidence/report.json), and [input/tool hashes](evidence/freeze.json).
Frozen inputs and compressed complete TLC logs are beside the report.

| Exhaustive configuration | Distinct states | Complete depth |
| --- | ---: | ---: |
| Worker handoff, budget 1 | 5,902 | 46 |
| Worker handoff, budget 2 | 5,576 | 42 |
| Ordered-reader fallback, budget 1 | 5,882 | 47 |
| Empty worker E, budget 1 | 4,760 | 44 |

All four searches completed with zero queued states. Faults separately violate
exact completed coverage, acknowledgement-before-binding, pin protection,
exact-reference validation, loss fallback, delta preservation, ordered prefix
coverage, root validation, exclusive F, pending-delta persistence, full union
before sealing, retirement authority, or bounded ID work. In particular, the
same-epoch/same-count replacement changes E from `{1,3}` to `{1,4}`.

Witness traces reach fast handoff after F churn; ordinary, stale, lost, and
recovery fallback; root rejection; fast sealing; sealing with overlapping
E/D; fallback sealing; lost-acknowledgement recovery to sealing; partial Keep
recovery to sealing; and retirement after sealed-authority recovery. Witness
configs intentionally violate a negated reachability invariant. Their TLC
exit 12 is expected, and the runner checks the exact invariant and a real trace.

The finite domain has five positive IDs, two initial E sizes, one application
commit, an optional same-epoch reference/store replacement, one volatile loss,
one crash, and one intermediate Keep publication. Each ID abstracts an identity;
F version-delta derivation and existing immutable-page validation are assumed.
Join correctness, raw I/O persistence ordering, root-graph traversal, native
admission fencing, Rust lifetimes, allocator cost, and feature builds are not
proved here. Recovery selection and F sealing are abstract durable operations.
No temporal fairness or general liveness theorem is asserted; the witnesses
show finite successful paths. Stuttering covers a harmless yield; uncertainty
must follow the modeled loss/recovery path. `BoundedWork` bounds enumerated IDs,
not wall time, allocations elsewhere, or the existing unfiltered F inventory
scan/encoding. Native boundary tests should include zero/MAX IDs, duplicate
E/D members, import and AddDelta flush boundaries, stale refs, and lost-ack
recovery before claiming implementation conformance.

Reproduce with Java and TLC 2.19 (the frozen run records the exact jar hash):

```sh
python3 check.py --jar /path/to/tla2tools.jar --output-dir /tmp/completed-e-check
```

The output directory must be new. The runner freezes all model/config/runner
inputs, hashes the tool and inputs, fixes TLC seed/fingerprint settings, and
requires exact outcomes. It performs no Rust edits or tests.
