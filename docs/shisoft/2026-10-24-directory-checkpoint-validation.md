# Directory checkpoints and relocation-history retirement

This increment extends the [October 23 paged collector](2026-10-23-paged-gc-validation.md)
in `.worktrees/persistent-gc`. The [protocol contract](2026-10-24-directory-checkpoint-contract.md)
describes the publication and recovery obligations. Changes remain uncommitted.

Relocation history says that an object moved from one physical location to
another without changing identity or logical version. The new directory
checkpoint records current object locations and exact committed application and
relocation boundaries. Recovery can then skip covered object publications before
touching reclaimed bytes, and replay newer publications and moves.

## Implemented behavior

The public collection path now runs in this order under exclusive admission:

1. Complete durable marking and logical local/shared-directory cleanup.
2. Build the current object directory and closed application-stream cuts in
   separate bounded phases. Validate current source spans incrementally.
3. Persist their pages and publish a `GCRS1` manifest in logical stream
   `GC_DIRECTORY_STREAM` (`0x1fff_fffa`) in the existing physical main log.
4. Install the immutable directory base, drain old overlay entries in bounded
   steps, reconcile loaded slots, and release obsolete mapped backing.
5. Reclaim whole dead chunks and perform eligible mixed-chunk relocations.
   These moves are newer than the checkpoint and remain protected replay tail.
6. Retire covered relocation log blocks and unneeded data/copy chunks, obsolete
   directory pages, and old marking metadata. Release mutation admission.

Publishing before physical reclamation is essential on subsequent collections:
an older checkpoint can still name an object that the new mark found dead.
Completed marking alone does not remove that old recovery dependency. Moves
performed after publication can be covered by the next collection's checkpoint.

Directory entries preserve object identity, logical and directory versions,
layout, and generation-aware physical source descriptors. Raw directory lookup
does not dereference object storage. A merged runtime cursor selects an overlay
replacement before materializing its potentially retired base entry.

Cuts identify the position **after** a final committed log entry, including
storage incarnation, stream, block/generation, sequence, and transaction ID.
Capture refuses unresolved transactions. The complete scan's canonical cut
count/checksum is bound to the published tree. Application streams include the
production `0x20000000..=0x3fffffff` range; maintenance exclusion uses exact
reserved IDs, not a numeric threshold. Empty directories retain allocation and
directory version frontiers.

Recovery selects the newest directory manifest before reading obsolete
relocation payloads. Missing/corrupt selected pages fail recovery. Sorted
external event processing joins base entries, newer object publications, and
ordered relocation decisions before reading final sources. The resulting
object directory stays in an external index instead of a final winner vector.
Conflicting ordinary equal-version publications remain errors. Roots, layouts,
linear memory, undo, and other nonobject records retain their existing replay
semantics and commit counts.

Lost publication acknowledgements and failures during installation keep
mutation blocked. Retry first resolves the exact previous/attempted committed
head. If the new publication did not commit, the current in-memory source and
version assignments remain valid and fresh capture preserves them. If it did
commit, retry completes any abandoned rebase drain, installs the authoritative
recovered base, reconciles slots, and releases obsolete backing. Unexpected or
corrupt newest heads are errors, never a reason to select an older checkpoint.
Head resolution and replay installation obey the per-call slice limit; startup
recovery discovery and index construction remain outside that limit.

## Validation

The final retry fix passed the focused suite and both full library suites.

The formal gate now contains **51 expected outcomes: 14 positive exhaustive
checks and 37 intentional negative controls**. The first 31 checks precede the
previous increment. This increment adds 16 directory checks and four separate
replacement-checkpoint checks. Both new gates passed independently before their
corresponding runtime edits were authorized. All current model/config hashes
match their passing evidence:

- `/tmp/transaction-gc-directory-tlc-gate/report.json`
- `/tmp/transaction-gc-replacement-parent/report.json`
- `/tmp/transaction-gc-directory-all-gates-verified.json`

These finite protocol models are not a refinement proof of Rust or a proof of
end-to-end resource bounds. [Model documentation](../../tests/transaction_gc_tla/README.md)
records their finite scopes, assumptions, and reproduction commands.

| Rust run | Result | Evidence |
| --- | --- | --- |
| Directory-focused default tests after final retry fix | 44 passed, zero failed | `/tmp/persistent-gc-directory-targeted-final.log` |
| Full default library suite after final retry fix | 1,395 passed, zero failed, nine ignored; 72.74 seconds | `/tmp/persistent-gc-directory-default-final.log` |
| Full MVCC library suite after final retry fix | 1,534 passed, zero failed, nine ignored; 77.46 seconds | `/tmp/persistent-gc-directory-mvcc-final.log` |

All 44 changed/new Rust files passed the selective `rustfmt --check` after the
final retry fix, and `git diff --check` passed. The nine ignored tests are not
counted as passes; the existing
subprocess crash helper is invoked explicitly by its parent test.

Reproduce from the worktree:

```sh
python3 tests/transaction_gc_tla/check.py
cargo test -p wasmtime --lib --offline -j4 -- --test-threads=4
cargo test -p wasmtime --lib --features transaction-mvcc --offline -j4 -- --test-threads=4
```

Coverage includes actual removal of an older relocation log block, its decision
data, and an obsolete copy chunk followed by reopening; retention of the cut
block and current copy; base-to-tail redirects after original/intermediate
sources are retired; nonempty-to-empty checkpoint replacement; post-checkpoint
updates and new streams; allocation frontiers; alias/version preservation;
lost acknowledgements; interrupted bounded rebase draining; source spans larger
than the cleaner limit; corrupt/missing pages; provisional cuts; exact metadata
membership; and oversized-reference rejection before page allocation.

The test work also corrected a 24-byte physical-address error, restored type
layout conflict validation without cloning the full registry per refresh, and
fixed production application-stream classification. Existing regression tests
were preserved.

The final retry regression first reproduced a real failure: after an earlier
checkpoint and two updates to the same object, a failed replacement publication
caused replay to propose a lower in-memory directory version. The failing run is
`/tmp/persistent-gc-directory-before-commit-regression.log`. The passing test now
checks that both record and directory versions, values, aliases, and reopening
survive retry. The generic guard against downgrading a loaded object's version
was preserved.

## Limits and costs

- This remains quiescent collection. Directory publication and replay do not
  introduce concurrent mutation barriers or online MVCC collection.
- Directory construction has bounded buffers, but writes a complete sorted
  directory each cycle: write volume is proportional to live object count.
  Unchanged directory leaves are not shared yet. The existing mark tree still
  publishes only changed pages/paths.
- Production directory recovery avoids a final object winner vector and a
  history-sized relocation map on the checkpoint path. Startup still eagerly
  installs object slots; mutable overlays, some burned version counters,
  nonobject recovery structures, and the pre-checkpoint compatibility path
  remain resident. Total runtime RAM is not bounded by the GC cache budget.
- A logical directory lookup can perform hundreds of bounded page reads;
  `slice_work` is not a count of physical reads. Initial recovery, Store root
  enumeration, and MVCC rebase remain outside slice bounds.
- Raw-copy retirement conservatively stops when there is a newer relocation
  tail. A later checkpoint can cover it. Continual new moves can therefore
  delay copy-space reclamation; this is not a proof of bounded long-term disk
  use. Application nonobject logs are still retained.
- The mixed cleaner still supports source region zero, encoded records up to
  64 KiB, and source chunks up to 16 blocks. Directory source descriptors support
  larger records within the existing publication format. Writable tails and
  unsupported candidates remain retained.
- Physical cleanup cursors remain process-local. Reopening reconstructs a safe
  authoritative base; unfinished reclamation can require a fresh collection.
  There is no promise to resume every physical cleanup cursor without retracing.
- Metadata counters now include directory/cut/manifest payload and directory
  manifest publications. They exclude backend framing, relocation decisions,
  object copies, and other device traffic. Existing allocator/block metadata
  updates have not been converted into exclusively sequential writes.

No terabyte-scale performance or crash-on-real-hardware claim is made.
