# Incremental directory checkpoint contract

> Historical direction, superseded by the user's explicit request to drop the
> radix directory and object-table caching, and to measure GC/recovery buffers
> before imposing bounds. Follow the revised completion plan. This file preserves
> prior evidence/design history; it is not the current implementation target.


Status: milestone-2 implementation and qualification completed; see the
[validation report](2026-10-26-incremental-directory-validation.md). The independent formal gate
passed all 24 expected outcomes before dependent runtime implementation:
four positive checks, fifteen fault controls, and five reachability witnesses.
The [gate evidence](gc-evidence/2026-10-26-incremental-directory-tlc.json)
records hashes and commands. The full completion objective remains in the
[execution ledger](2026-10-26-gc-execution-ledger.md).

## Preserved publication protocol

Keep the [existing directory contract](2026-10-24-directory-checkpoint-contract.md):
finish marking and logical cleanup; publish a complete directory and exact
closed cuts; reconcile runtime state; then reclaim physical storage. Newer
relocations stay in the protected replay tail. Unknown or corrupt dependencies
never mean empty coverage. Publication errors are resolved against the exact
previous/attempted heads, preserving current runtime versions if no commit occurred.

This increment changes the directory representation and how unchanged pages
are reused. Current-entry capture still traverses the complete logical directory
under exclusive admission. It does not introduce concurrent collection.

## Stable-key tree

- A leaf covers sixteen consecutive object identities: `leaf_key = id >> 4`.
  It contains a sixteen-bit presence bitmap and canonical entries in slot order.
  Entries retain the existing 128-byte encoding, including source descriptors
  and runtime directory versions.
- Index pages have sixteen child slots. Fifteen index levels cover all remaining
  sixty bits of the leaf key. The root is always level fifteen with prefix zero.
- Every child link contains its addressed page reference and entry count.
  A page binds its level, logical prefix, total count, schema/magic, and checksum.
- Absent children explicitly describe empty ranges. Referenced children must
  match the expected level, prefix, count, storage identity, and addressed framing.
- Rank/ordinal lookup uses child counts; identity lookup follows its fixed path.
  An empty tree has an explicit zero-count root, not a missing root reference.

Directory pages use distinct version-two page magics (`DGL2` leaves and `DGI2`
indexes). The first measured writer used fixed-width `DGI2` indexes; the
follow-up writer uses `DGI3`, with a presence bitmap and only present child
links. Leaves remain `DGL2`. Both index encodings remain explicitly readable;
legacy fixed-width indexes migrate once while equal leaves can remain shared.
Unknown encodings remain errors. The outer directory manifest continues to
carry its addressed root and count. Readers explicitly dispatch between version-one positional pages and
version-two stable-key pages. Unknown formats fail validation. Existing positional
checkpoints are read and migrated through one full new tree construction; their
pages remain protected until replacement commits. A new tree never embeds an old
positional child page.

## Streaming construction and reuse

The input is the complete strictly increasing sequence of current live entries,
including their final committed sources and directory versions. Logical cleanup
and existing capture rules provide the completeness evidence.

1. Accumulate one sixteen-ID leaf. On a range transition, finish that leaf.
2. Find the previous tree's page at the same level/prefix. Compare canonical
   encoded contents, including child references/counts for indexes.
3. If contents are identical, reuse the old addressed reference. Otherwise append
   the changed immutable page.
4. Accumulate child links in a bounded stack of fifteen index frames. Range
   transitions finish the affected lower frames; `finish` closes the remaining
   path and returns the complete root/count.
5. Publish that root with the captured application/relocation cuts and identity
   frontiers after all new pages are durable.

Omitting a formerly present object removes its slot from the completed new tree.
Empty subtrees are pruned. Since ranges are keyed by identity, insertion/deletion
does not shift unrelated entries between pages. Repeated application updates
to an object are already represented by its final current directory entry.

This approach reads the current entries to compare complete contents while
persisting only changed pages. It needs no heap-sized dirty-ID set and no
additional durable change journal. A later optimization may consume exact log
changes to reduce reads; that is not needed for this write-reduction contract.

## Resource contract

Construction owns one current leaf, fifteen index frames, fixed comparison/read
scratch, and scalar progress. Its reservation fits within the existing 128 KiB
builder allowance. The marking collector remains released while the builder
and cut builder run in separate phases.

One input step can finish at most a leaf and fifteen index pages. The maximum encoded append burst is 24,448 bytes: one 2,128-byte leaf and
fifteen maximally populated 1,488-byte indexes. A one-child compact index is
168 encoded bytes, instead of the original fixed 1,488 bytes. This fits the existing 64 KiB capture ceiling.
Capture breaks its input loop after an append burst, retaining its source/cursor
for the next slice. Failed writes poison the builder.

Identity and rank lookups descend at most sixteen pages after format dispatch.
Previous-page comparison may repeat bounded descents; total reads still grow
with the current directory's size. `slice_work` counts declared logical steps,
not individual device reads. Source span validation keeps its separate cursor.

## Readers, membership, and retirement

- Preserve the existing `DirectoryRoot { root, count }` interface, with explicit
  format dispatch for validation, raw lookup, ordinal reads, and iteration.
- Raw operations do not dereference object bytes. Runtime materialization still
  selects overlays before superseded base sources.
- Recovery validates complete ordering/count coverage before negative lookup
  results can authorize reclamation.
- Metadata membership decodes a known candidate's level/prefix and compares its
  exact addressed reference with the page on the current root's corresponding
  path. Epoch or semantic payload equality alone is insufficient.
- Shared unchanged pages remain pinned by the new root. Aborted attempts do not
  acquire authority merely by reusing the same generation.
- Known positional directory pages can be retired after a version-two replacement
  covers them and surviving log dependencies are discharged. Cut-page membership
  remains a separate exact lookup. Unknown candidate formats remain conservatively
  retained; oversized unknown candidates must not force unbounded reads.

## Required evidence

Before runtime implementation, check multiple shared generations, changed leaves,
insertions/deletions, incomplete capture, staged-but-unpublished pages, dependency
ordering, uncertain outcomes, crashes, and retirement in the new finite model.
Named negative controls must expose removed safeguards.

The compact index follow-up changes page framing only. It preserves the gated
stable-key ranges, counts, exact immutable links, dependency publication order,
and retirement protocol. The finite model abstracts page encoding; it does not
prove either decoder. Runtime framing, legacy-reader, corruption and byte-count
tests are required for the new encoding before its measured acceptance.

Then verify the real Store path:

- An unchanged directory produces zero replacement directory pages, while new
  cut/manifest writes are accounted separately.
- A fixed small update changes a bounded number of leaves/paths as unrelated
  heap size grows; insertion/deletion does not cause positional shifting.
- Empty transitions, sparse high IDs, page boundaries, aliases, and logical
  versions survive reopening and repeated checkpoints.
- Shared pages survive retirement; obsolete pages from aborted attempts can be
  retired; missing/corrupt required pages fail closed.
- Lost acknowledgements and failed-before-publication retries keep the established
  admission and version-preservation behavior.
- Measured builder scratch and append bursts respect their declared limits.
