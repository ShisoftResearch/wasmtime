# Crash-safe DAX linear memory growth (2026-11-18)

Since `15aac94081` (TRG5 atomic metadata gates), growing a live DAX PMEM
linear payload failed with "durable DAX live payload growth requires a
crash-safe growth protocol". Growth from zero capacity still worked. This note
records the protocol that replaces the refusal and how recovery completes or
undoes an interrupted growth. Code: `DaxPmemBlockRegion::grow_linear_payload_to_blocks`,
`repair_interrupted_linear_payload_growth` and `existing_image_block_count` in
`crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs`.

## Why the old growth was unsafe

A linear payload is one Active `ObjectData` chunk that starts right after the
reserved metadata blocks. Every block's 32-byte descriptor records the chunk
start and `chunk_blocks`. Growing from N to M blocks rewrote every old
descriptor body, wrote new descriptors, extended the file and rewrote the
region header. Only the first 8 bytes of a descriptor (the TRG5 gate) are
published atomically, and none of these writes was ordered against the others.
Two failures followed:

- A torn or mixed set of descriptors (some old blocks with N, some with M) that
  recovery rejected as malformed.
- A file longer than the header's block count, which open rejected with
  "region image length does not match header". The 2026-10-26 write ledger
  (W14) already asked for a crash contract covering this disagreement.

## Layout facts the protocol relies on

- Descriptor bytes 16..24 hold `chunk_blocks` (u32) and four zero padding bytes.
  The word is 8-byte aligned in the block table, so changing `chunk_blocks`
  alone is one atomic store. Owner and chunk start (bytes 8..16) do not change
  during growth.
- Region header bytes 8..16 hold `num_blocks` and `block_table_start_block`.
  Growth already refuses any layout change that would move the metadata table,
  descriptor table or type-layout block, so only `num_blocks` changes, again in
  one atomic store.
- Descriptors beyond the header's `num_blocks` are never loaded.

## Protocol (N → M payload blocks; each step ends with a fence)

1. **Extend the file.** `remap_len` sets the new length, pre-zeroes the range
   and syncs it, so the size and zero contents are durable. The header still
   names the old block count. If an earlier interrupted growth left a long
   enough tail, it is reused without remapping, and the layout change is still
   counted for other handles.
2. **Stage the extension.** Blocks `[N, M)` become Active `ObjectData` with
   `chunk_blocks = M` through the TRG5 writer (body, fence, gate). They lie
   beyond the old header or are Free blocks, so recovery ignores or rolls them
   back. When N = 0 the first payload block is left for step 4.
3. **Publish the block count:** one atomic header word.
4. **Commit:** one atomic store of the first payload block's `chunk_blocks`
   (N → M). For N = 0 this is the first block's gate, written last.
5. **Finish:** rewrite `chunk_blocks` of old blocks `[1, N)`, one atomic word
   each.

## Recovery

- **Open.** The header's `num_blocks` is authoritative when the file is longer.
  The tail is not truncated, since another process may still map it.
  `bytes_len()` reports the region, not the file.
- **Linear-payload load,** before the payload chunk is restored and the image
  rebuilt: let K be the first payload block's `chunk_blocks` (0 if it is
  Free).
  - Blocks inside `[start, start+K)` that are Active payload blocks recording a
    smaller extent that still contains them are rolled forward to K (step 5 not
    finished).
  - Active payload blocks at or beyond `start+K` whose recorded extent reaches
    them are set back to a Free gate at their generation (growth never reached
    step 4).
- Every repair is one atomic word that this rule accepts again, so a crash
  during repair recovers the same way.

The outcome is all-or-nothing at the commit word. Growth returns only after
step 5, so a recovered image has either N blocks (old data intact) or M blocks
(old data intact, new pages zero). Under Wasm semantics the grown pages read as
zero either way.

## Evidence

- `block_region/dax_growth_tests.rs::dax_linear_payload_growth_survives_a_cut_before_every_durable_store`
  cuts growth before each durable metadata store for 0→2, 1→3 and 3→6 blocks
  (3, 4 and 7 cut points). For each cut it reopens through the production
  load-and-repair path and checks:
  - the payload is the old or the new size, both occur, and a completed growth
    is always the new size;
  - the old data is intact and grown pages read zero;
  - the recovered image grows again and survives a second reopen.

  Cuts are prefixes of the store sequence. The stores within a step go to
  distinct words that recovery judges one at a time, so prefixes cover the
  per-word outcomes.
- `dax_reopen_takes_the_header_block_count_over_a_longer_file` checks the
  file/header window directly, and that a later growth reuses the tail.
- On real fsdax (Optane, `/mnt/wasmtime-optane-gc`),
  `tmemory::tests::dax_pmem_fsdax_growth_survives_reopen` grows a live
  1-page memory to 9 pages, commits into the new page, reopens and reads both
  ranges. This was its form before `41d8c1fb96`.

## Limits

- Growth never relocates the metadata tables; a growth that would needs them
  moved fails with "DAX PMEM payload grow would require metadata table
  relocation". One table block holds 16,384 descriptors (8 GiB of 512 KiB
  blocks), so a wasm32 linear memory (at most 4 GiB) never reaches it.
- `grow_to_blocks` (non-payload DAX regions) writes its new Free descriptors
  beyond the old header, fences, then publishes the block count with the same
  atomic header word. It needs no commit word: until the header word lands,
  the new blocks are not part of the region.
