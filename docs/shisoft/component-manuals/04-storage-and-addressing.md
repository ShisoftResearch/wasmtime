> Part of the [component interface manual](00-overview.md). Describes commit `51100ce5e6`; passages marked **changing** are affected by the freeze changes listed in the overview (0.5).

# 4. Storage backends, durable region layout, and addressing

This section describes the storage layer under the transactional runtime. It
covers four interfaces:

1. The **storage backend** component: how bytes reach durable media.
2. The **durable region layout**: the on-media image format shared by the
   persistent backends.
3. The **addressing** component: how a persistent reference names an object.
4. The **public storage API** on `Store`.

Source state: worktree `logging-schemes-2026-11-14`, commit `51100ce5e6`.
Code is the authority. Design notes are cited only where they agree with code.

Path convention. Unless a path starts with `crates/`, `docs/` or `tests/`, it is
relative to `crates/wasmtime/src/runtime/`. Two prefixes are shortened:

- `tm/` = `vm/memory/tmemory/`
- `br.rs` = `vm/memory/tmemory/block_region.rs`

---

## 4.1 Storage backend component

### Purpose

A storage backend maps a durable file (or anonymous memory) and offers byte
writes, an aligned atomic word store, a cache-line flush, and an ordering
fence. Everything above it (log streams, commit protocol, GC, recovery) is
written against these primitives. Backends differ in how they qualify the
medium and in what `flush` and `fence` actually do.

### Layers and key types

The backend is not one trait. It is a stack of four layers.

| Layer | Trait / type | Location | Role |
|---|---|---|---|
| Media policy | `PersistentStorageBackend` (enum) | `transaction/storage/mod.rs:19` | Selects FileBacked, OptanePmem or CxlPmem; qualifies paths; supplies the recovery identity and `PersistenceMode`. |
| Mapped bytes | `DurableMappedBytes` (trait) | `br.rs:2273` | Byte-level persistence primitives over one mapping. |
| Persist engine | `PersistEngine`, `PersistenceMode` | `br.rs:3967`, `br.rs:200` | CLWB/SFENCE, or no-op in research mode. |
| Block region | `BlockRegionBackend` (trait) | `br.rs:4381` | Chunk allocation and block metadata over a region image. |
| GC view | `PersistentGcRegion` (trait) | `br.rs:4645` | Block-metadata access and retirement for the persistent collector. |
| Log storage | `DurableRegionStorage` (trait) | `transaction/persist.rs:1202` | Streams, appends, commit marking, recovery snapshot. |
| Log backend | `TxDurableLogBackend` (trait) | `transaction/persist.rs:824` | What `TxDurableLog` calls; implemented by `DurableRegionLog<R>` for any `R: DurableRegionStorage`. |
| Linear memory | `TMemoryBackendStorage` (trait) | `vm/memory/tmemory.rs:55` | Byte view for transactional linear memory (`tmemory`). |

Concrete implementations:

| Type | Location | Implements |
|---|---|---|
| `FileBackedMapping` | `br.rs:332` | `DurableMappedBytes` (`br.rs:2292`), `MappedRegionSource` (`br.rs:2426`) |
| `DaxPmemMapping` | `br.rs:2550` | `DurableMappedBytes` (`br.rs:2846`); wraps a `FileBackedMapping` plus a `PersistEngine` |
| `VMemoryBlockRegion` | `br.rs:5504` | `BlockRegionBackend` (`br.rs:6421`); volatile |
| `DaxPmemBlockRegion` | `br.rs:6488` | `BlockRegionBackend` (`br.rs:8611`), `PersistentGcRegion` (`br.rs:8565`), `DurableRegionStorage` (`persist.rs:2859`) |
| `FileBackedMemoryBlockRegion` | `br.rs:8682` | `BlockRegionBackend` (`br.rs:10355`), `PersistentGcRegion` (`br.rs:10309`), `DurableRegionStorage` (`persist.rs:2568`) |
| `InMemoryTxDurableLog` | `transaction/persist.rs:1374` | `TxDurableLogBackend` (`persist.rs:2209`); volatile |
| `VMemory`, `DaxPmemMemory`, `FileBackedMemory` | `vm/memory/tmemory.rs:758`, `:1077`, `:1415` | `TMemoryBackendStorage` |

The Optane and CXL backends are **not** separate region types. Both use
`DaxPmemBlockRegion` with a `DaxPmemMapping`. Only the media policy, the
`PersistenceMode`, the recovery identity and the cleanup identity differ
(`transaction/persist.rs:1719`).

### `DurableMappedBytes`: the persistence primitives

```rust
// br.rs:2273
pub(crate) trait DurableMappedBytes: core::fmt::Debug {
    fn len(&self) -> usize;
    fn with_mapped_slice(&self, offset: usize, len: usize,
                         f: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>;
    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>>;
    fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()>;
    fn store_atomic_word(&mut self, offset: usize, bytes: [u8; 8]) -> Result<()>;
    fn flush(&self, offset: usize, len: usize) -> Result<()>;
    fn fence(&self) -> Result<()>;
    fn remap_len(&mut self, new_len: usize) -> Result<()>;
}
```

Contracts, as implemented:

| Method | Contract | File-backed (`br.rs:1924`–`2260`) | DAX (`br.rs:2846`–`2914`) |
|---|---|---|---|
| `write` | Copies bytes into the mapping. Visible to readers. **Not durable.** Marks the touched lines dirty. Bounds-checked. Takes the native mutation guard, which enforces execution ownership. | `copy_nonoverlapping` into the `MAP_SHARED` mapping (`br.rs:1928`). | Same copy, through the wrapped mapping, into a `MAP_SHARED_VALIDATE \| MAP_SYNC` mapping. |
| `store_atomic_word` | One naturally aligned 8-byte `AtomicU64` store with `Release` ordering (`br.rs:1993`). Unaligned offsets are rejected. Used for the TRG5 metadata gate. Not durable until flushed and fenced. | Same. | Same. |
| `flush` | Initiates write-back of `[offset, offset+len)`. Durable only after a later `fence`. | `msync(MS_SYNC)` over the page-aligned range (`br.rs:3764`). Dirty-line set is consumed; on error it is re-marked so a retry still writes back. | CLWB of every **dirty** 64-byte line in the range, not every line (`br.rs:2874`). Clean lines are skipped. |
| `fence` | Orders and completes all earlier flushes. After it returns, flushed bytes are durable under the backend's persistence model. | `File::sync_data` (fdatasync) (`br.rs:2092`). | `SFENCE` (`br.rs:4070`). |
| `remap_len` | Grows the backing file and remaps. Shrinking a fixed window is refused. Invalidates every handle's allocator image. | `set_len`, remap, unmap old, then `sync_all` (`br.rs:2154`). | Same, plus explicit zero-fill and `sync_data` of the new range (`prezero_sync_dax_range`, `br.rs:3334`), then re-check the DAX inode attribute (`br.rs:2910`). |

`FileBackedMapping` also has `fence_all` (`sync_all`, `br.rs:2123`). It is used
after file creation and remap, where file-size metadata must be durable.

`PersistEngine::for_mode` (`br.rs:3973`) maps a mode to a flush kind:

| `PersistenceMode` (`br.rs:200`) | Flush kind | `flush` | `fence` |
|---|---|---|---|
| `ResearchPretendDaxPmem` | `NoopResearch` | no-op | no-op |
| `RequireDaxPmem` | `X86Clwb` (needs CPUID.7.EBX bit 24) | `clwb` loop (`br.rs:4037`) | `sfence` |
| `RequireCxlPmem` | `X86Clwb`; also needs feature `transaction-storage-cxl` | `clwb` loop | `sfence` |

Non-x86_64 targets fail with "DAX PMEM is unsupported on this target"
(`br.rs:4023`). There is no `clflushopt` or ARM fallback.

Note the two "persistence mode" enums. `TMemoryPersistenceMode`
(`transaction/config.rs:148`) has only `ResearchPretendDaxPmem` and
`RequireDaxPmem`; it configures linear memory. `PersistenceMode` (`br.rs:200`)
adds `RequireCxlPmem`; it configures the mapping engine.

### `BlockRegionBackend`

```rust
// br.rs:4381 (abridged)
pub(crate) trait BlockRegionBackend: Sync {
    fn volatile_replay_incarnation(&self) -> Option<StorageIncarnation> { None }
    fn block_size(&self) -> usize;
    fn num_blocks(&self) -> usize;
    fn bytes_len(&self) -> usize;
    fn line_mark_count(&self) -> usize;
    fn alloc_chunk(&mut self, block_count: usize) -> Result<RegionChunk>;
    fn block_meta(&self, block: u32) -> Result<BlockMeta>;            // default: bail
    fn block_metas(&self) -> Result<Vec<BlockMeta>>;                   // default: per block
    fn with_mapped_slice(&self, offset: usize, len: usize,
                         f: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>;
    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>>;
    fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()>;
    fn flush(&self, offset: usize, len: usize) -> Result<()>;
    fn fence(&self) -> Result<()>;
    fn resize_bytes(&mut self, new_len: usize) -> Result<()>;          // default: bail
    fn mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>>;
    fn storage_backing_pins(&self) -> Result<Vec<Arc<StorageBackingPin>>>;
    fn grow_to_blocks(&mut self, new_block_count: usize) -> Result<Option<RegionChunk>>;
    fn grow_linear_payload_to_blocks(&mut self, n: usize) -> Result<Option<RegionChunk>>;
}
```

Rules from the code:

- A persistent backend must return `None` from `volatile_replay_incarnation`.
  A corrupt header must not opt into volatile replay (`br.rs:4382`).
- `alloc_chunk` returns a contiguous run of blocks whose metadata is durably
  `Active` before it returns (see TRG5 below).
- `grow_*` default to an error. Only regions that support growth override them.

### `PersistentGcRegion`

```rust
// br.rs:4645 (required methods)
fn gc_view(&self) -> BlockRegionBackendView<'_>;
fn gc_num_blocks(&self) -> usize;
fn gc_block_meta(&self, block: u32) -> Result<BlockMeta>;   // physical, not cached
fn gc_mark_block_large_free(&mut self, block: usize) -> Result<()>;
fn gc_write_block_meta(&mut self, block: usize, meta: BlockMeta) -> Result<()>;
fn gc_flush_block_meta_range(&self, start: usize, count: usize) -> Result<()>;
fn gc_fence(&self) -> Result<()>;
fn gc_current_log_block(&self, stream: u32) -> Option<u32>;
fn gc_current_data_chunk(&self, stream: u32) -> Option<u32>;
```

Provided methods include `gc_retire_generation` (`br.rs:4672`). It retires a
chunk only if the metadata is Active or Sealed, the generation and kind match,
the block is the chunk start, and the chunk is not the current writable tail of
its stream. Otherwise it returns `Ok(false)`. Retirement authority must come
from a durable replacement; callers must never match by address after reuse.

### Media qualification (Optane, CXL)

`PersistentStorageBackend` methods (`transaction/storage/mod.rs`):

```rust
pub(crate) fn tag(self) -> u8;                                   // :26  0/1/2
pub(crate) fn validate_available(self) -> Result<()>;            // :33  feature + Linux
pub(crate) fn preflight_path(self, path: &Path) -> Result<()>;   // :57  topology of nearest existing ancestor
pub(crate) fn validate_mapping(self, file: &File, path: &Path) -> Result<()>; // :73 actual opened FD
pub(crate) fn create_recovery_identity(self, path: &Path) -> Result<Vec<u8>>; // :84
pub(crate) fn verify_recovery_identity(self, path: &Path, baseline: &[u8]) -> Result<()>; // :95
pub(crate) fn persistence_mode(self) -> Result<PersistenceMode>; // :103 FileBacked => error
```

What each policy checks:

- **All native policies.** The opened file must carry the `STATX_ATTR_DAX`
  attribute (`ensure_fsdax_file`, `br.rs:3795`; `statx`, `br.rs:3821`). The
  writable mapping must accept `MAP_SHARED_VALIDATE | MAP_SYNC`
  (`FileMappingPolicy::SyncDax`, `br.rs:364`). There is no fallback to a plain
  shared mapping. The policy survives clones and remaps.
- **Optane** (`transaction/storage/optane.rs`). Sysfs topology for the FD's
  device must have provider `ACPI.NFIT`, persistence domain `memory_controller`
  or `cpu_cache`, and every DIMM must report NFIT vendor `0x8089` or `0x8086`
  with no `cxl` child (`transaction/storage/cxl_topology.rs:141`). Recovery
  identity is empty.
- **CXL** (`transaction/storage/cxl.rs`). Sysfs topology must show a CXL NVDIMM
  region with a protected `memory_controller` domain
  (`cxl_topology.rs:46`). The recovery identity binds the namespace UUID and,
  per mapped device, its stable serial and dirty-shutdown counter
  (`encode_identity`, `cxl.rs:33`). Missing UUID, missing or zero serial,
  missing counter, counter `>= u32::MAX`, or duplicate devices are errors. The
  identity is written into the module manifest at creation
  (`transaction/reopen.rs:190`). On open, a changed identity refuses recovery
  with "persistent storage identity or CXL dirty-shutdown count changed;
  recovery is refused" (`storage/mod.rs:95`).

### Execution ownership

Each actual backing file is owned by at most one execution runtime per process.

- `StorageCoordinationKey` (`br.rs:215`) identifies a backing by
  `(device, inode)` on Unix. Paths are locators, not identities.
- `StorageBackingPin` (`br.rs:282`) keeps a duplicated FD open as lifetime
  evidence. It grants no mutation rights.
- `StorageExecutionOwner` (`tm/block_region/execution_owner.rs:10`) holds pins.
  `claim(pins)` (`:55`) publishes ownership of all pins atomically in a
  process-global registry. It requires each backing's operation lock to be idle;
  claim before opening or recovery.
- `check_storage_execution_owner` (`:34`) runs in the native mutation guard. If
  another live owner holds the key, mutation fails with **"storage belongs to
  another execution runtime; use its shared runtime"**. Pure mapped reads need no
  ownership.

The fix for this error is to share the runtime that already owns the storage,
not to open the file a second time. Tests: `vm/memory/tmemory.rs:2269`–`2342`,
`transaction/persist_region_set/tests/linear_execution_owner_tests.rs:76`.

---

## 4.2 Durable region layout

### Purpose

All persistent backends (FileBacked, DAX research, DAX fsdax, Optane, CXL) use
one region image format for the transaction log. DAX linear memory uses the
same format with one payload chunk. File-backed linear memory does **not**: it
is a raw byte file (`FileBackedLinearRegion`, `tm/linear_region.rs:469`).

### Version and magic

```rust
// tm/durable_log.rs:15
pub(crate) const REGION_MAGIC: u32 = 0x5452_4735;   // "TRG5"
pub(crate) const LOG_BLOCK_MAGIC: u32 = 0x544c_4f47;
pub(crate) const DATA_CHUNK_MAGIC: u32 = 0x5444_4154;
```

The magic is the format version. The comment at `durable_log.rs:8`–`14` states
the rule: TRG5 images only. TRG4 assumed an atomic 32-byte metadata write; it and
older images are rejected. There is no migration path.

A second format switch is `REDO_FORMAT` (`durable_log.rs:43`). Log role 3, data
role 4 and `BlockKind::RedoLog = 5` are valid only in a build with
`transaction-logging-redo`. Other builds fail closed on them.

### Image geometry

`BLOCK_SIZE` is 512 KiB (`br.rs:153`). The image is an array of blocks.

| Block(s) | Content | Source |
|---|---|---|
| 0 | `RegionHeader` (48 bytes) | `tm/metadata.rs:11` `REGION_HEADER_BLOCK` |
| 1 .. 1+T | Block metadata table, 32 bytes per block. `T = ceil(num_blocks*32 / 512 KiB)`, at least 1. | `metadata.rs:19` |
| next 1 | Metadata descriptor table (one `MetaDataDesc`, 32 bytes) | `metadata.rs:27` |
| next 1 | Type-layout metadata block (4-byte length + `TypeLayoutRegistry` encoding) | `metadata.rs:33`, `:39` |
| rest | Payload: log blocks and data chunks | |

`reserved_metadata_blocks(n)` (`metadata.rs:39`) returns the count of reserved
blocks. With one table block, that is 4. One table block covers 16,384 blocks
(8 GiB). A region with no blocks beyond the reserved ones is refused ("has no
data capacity", `br.rs:6537`).

### `RegionHeader`

```rust
// tm/durable_log.rs:245   (little-endian, 48 bytes)
pub(crate) struct RegionHeader {
    pub(crate) magic: u32,                       // REGION_MAGIC
    pub(crate) block_size: u32,                  // 512 KiB
    pub(crate) num_blocks: u32,
    pub(crate) block_table_start_block: u32,     // 1
    pub(crate) block_table_block_count: u32,
    pub(crate) metadata_descs_start_block: u32,
    pub(crate) metadata_descs_block_count: u32,  // 1
    pub(crate) num_descs: u32,                   // 1
    pub(crate) storage_incarnation: StorageIncarnation, // 16 bytes, nonzero
}
```

`StorageIncarnation` (`durable_log.rs:306`) is a random 128-bit identity created
at initialization (`fresh_storage_incarnation`, `br.rs:161`). Deferred cleanup
and allocator coordination bind to it, not to the path. Validation on open
(`validate_region_header`, `br.rs:8460`) checks magic, nonzero incarnation,
block size, canonical table geometry, `num_blocks` equal to the mapping
length, and exactly one type-layout descriptor. In offset builds,
`validate_direct_region_geometry` (`br.rs:4524`) applies the same canonical
geometry for the direct user reader.

`PWRegionHeader`, `BlockEntry`, `ChunkHeader` and `LineMark` (`br.rs:4086`–`4184`)
are Wizard-style in-RAM allocator structures. `BlockEntry` and `LineMark` are
kept per block and per 256-byte Immix line in RAM. They are not part of the
TRG5 on-media header (see Open questions).

### `BlockMeta`: the 32-byte descriptor

```rust
// tm/durable_log.rs:75   (repr(C), little-endian on media)
pub(crate) struct BlockMeta {
    pub(crate) state: u8,          // byte 0      ┐
    pub(crate) kind: u8,           // byte 1      │ 8-byte atomic gate
    pub(crate) reserved0: u16,     // bytes 2..4  │
    pub(crate) generation: u32,    // bytes 4..8  ┘
    pub(crate) owner_thread: u32,  // bytes 8..12  ┐
    pub(crate) chunk_start: u32,   // bytes 12..16 │ body
    pub(crate) chunk_blocks: u32,  // bytes 16..20 │ (padding 20..24 = 0)
    pub(crate) reserved1: u64,     // bytes 24..32 ┘
}
```

`BlockState` (`durable_log.rs:21`): `Free = 0`, `Active = 1`, `Sealed = 2`,
`Retired = 3`.

`BlockKind` (`durable_log.rs:47`): `Free = 0`, `Log = 1`, `ObjectData = 2`,
`LinearUndo = 3`, `Metadata = 4`, `RedoLog = 5` (Redo builds only).

Every block of a chunk carries the same descriptor. `chunk_start` and
`chunk_blocks` name the chunk. `owner_thread` holds the stream id for log and
data chunks (`alloc_log_block` passes `stream_id`, `br.rs:7450`).

Decoding rules (`BlockMeta::from_bytes`, `durable_log.rs:155`):

- If the gate says `Free`, kind must be `Free`. The body is **ignored** and
  the result is `free()` with the gate's generation. The generation is never
  reset on recovery.
- Otherwise padding and `reserved1` must be zero, kind must not be `Free`,
  `chunk_start != NO_NEXT_BLOCK`, and `chunk_blocks > 0`.

### TRG5 persistence rules

The helpers are at `br.rs:5254`–`5339`. The first 8-byte word is the only
authority gate. Bytes 8..32 may change only while the gate is durably `Free`.

| Rule | Code | Statement |
|---|---|---|
| R1. Gate is atomic | `block_meta_gate`, `write_persistent_block_meta` | State changes are one `store_atomic_word` on bytes 0..8. A 32-byte write is never assumed atomic. |
| R2. Free gate ignores body | `BlockMeta::from_bytes` | A Free gate makes any old/new mix of body bytes harmless. Moving to Free never clears the body. |
| R3. Body before Active | `stage_block_meta_body` (`br.rs:5265`) | Write bytes 8..32 of every block, flush, fence. Only then store the Active gate. |
| R4. Live body is immutable | `write_persistent_block_meta` (`br.rs:5314`) | Changing a body under a non-Free gate fails: "cannot change live metadata body; stage through durable Free first". Seal and retire change only the gate. |
| R5. Retired reuse | `prepare_retired_reuse` (`br.rs:5282`) | A Retired block at generation g is first gated `Free` at g+1, flushed and fenced, **before** the old chunk header or body is touched. |
| R6. Same geometry for reuse | `reusable_chunk_generation` (`br.rs:5341`) | A Retired span is reusable only as the identical chunk (same start and length). Mixed Free/Retired spans or mixed generations are not reused. |
| R7. Empty framing before Active | `alloc_chunk_for_kind_with_initializer` (`br.rs:6973`) | The new empty log or data header is written, flushed and fenced before the Active gates. |

The full allocation order for a chunk is therefore:

1. Check the durable preimage of every block matches the RAM cache
   ("allocation preimage is stale; refresh before allocation").
2. R5: Retired → Free(g+1); flush; fence.
3. R7: write empty header; flush; fence.
4. R3: stage body for all blocks; flush; fence.
5. R1: Active gate for each block; flush the table range; fence.

A failure at any step invalidates the arenas involved so every handle re-reads
them.

Generation limits. `TxEntryMeta` stores a 30-bit data block generation
(`MAX_DATA_BLOCK_GENERATION`, `durable_log.rs:431`). In offset builds the
limit is 13 bits (`MAX_DIRECT_GENERATION`). Exhaustion is permanent for that
span: it is never wrapped or reset (`br.rs:5369`–`5380`).

### Log blocks, data chunks, and stream chains

| Header | Location | Fields |
|---|---|---|
| `LogBlockHeader` (20 B) | `durable_log.rs:319` | `magic`, `stream_id`, `block_seq`, `next_block`, `entry_count` |
| `DataChunkHeader` (28 B) | `durable_log.rs:358` | `magic`, `stream_id`, `chunk_seq`, `next_chunk`, `chunk_blocks`, `tail_block_delta`, `tail_in_block` |
| `TxLogEntry` (32 B, align 32) | `durable_log.rs:406` | `logical_id`, `version`, `tx_meta`, `data_block`, `data_offset`, `crc32`, `entry_meta` |

- A **log block** is a one-block chunk of kind `Log`. Fixed 32-byte
  `TxLogEntry` records follow the header. Two entries share one 64-byte cache
  line.
- A **data chunk** is a multi-block chunk of kind `ObjectData`, `LinearUndo` or
  `RedoLog`. Variable-length data records follow the header. The tail is
  `(tail_block_delta, tail_in_block)`.
- A **stream** is a singly linked chain per `stream_id`: log blocks via
  `next_block` with increasing `block_seq`, data chunks via `next_chunk` with
  increasing `chunk_seq`. `NO_NEXT_BLOCK = u32::MAX` ends a chain.
- Log entries point to records by `(data_block, data_offset)` and carry the
  data block's generation in `tx_meta`. Recovery uses the generation to reject
  entries that point into a reused chunk.

Commit points, roles and recovery are covered in the logging and recovery
sections of this manual.

### Metadata tables (`tm/metadata.rs`)

- `TYPE_LAYOUT_META_KIND = 0x5459_5045_4c41_594f` ("TYPELAYO", `:10`) is the
  only descriptor kind written. `MetaDataDesc` (`br.rs:4098`) is 32 bytes:
  `kind`, `fixed_bytes`, `unit_size`, `bytes_per_unit`, zero padding, `offset`.
- The type-layout block holds a 4-byte payload length and the encoded
  registry. `append_type_layout_to_block` (`:73`) appends one layout, is a
  no-op if an equal layout exists, and fails when the block is full ("type
  layout metadata block is full").
- `IMMIX_LINE_MARK_META_KIND` (`br.rs:4185`) exists but no such descriptor is
  written to the image in this commit.

---

## 4.3 Growth (changing)

> **Changing.** A crash-safe live-growth protocol for DAX linear memory is being
> added on a separate branch. This subsection describes commit `51100ce5e6`
> only.

| Operation | Location | Behavior in this commit |
|---|---|---|
| Transaction log growth | `store.rs:1030` | Not automatic. Capacity is fixed by `tx_log_blocks` at creation. |
| `DaxPmemBlockRegion::grow_to_blocks` | `br.rs:7752` | Remaps, writes Free gates for new blocks, rewrites the header, flushes, fences. Refused if the block table, descriptor or type-layout blocks would move. |
| `FileBackedMemoryBlockRegion::grow_to_blocks` | `br.rs:9715` | Same steps on the file-backed region. |
| `DaxPmemBlockRegion::grow_linear_payload_to_blocks` | `br.rs:7812` | From zero payload: initializes the image and allocates the payload chunk. Extending a **live** payload under `RequireDaxPmem` fails before any mutation with "durable DAX live payload growth requires a crash-safe growth protocol" (`br.rs:7871`). Under `ResearchPretendDaxPmem` it rewrites the live body and gate in place, which makes no power-loss claim. |
| File-backed linear memory | `tm/linear_region.rs:609` | `remap_len` on the raw file; no region metadata. |

The live-growth refusal is tested by
`dax_pmem_fsdax_live_growth_is_refused_before_mutation`
(`vm/memory/tmemory.rs:2875`, ignored, needs real PMEM).

---

## 4.4 Backend selection

Selection happens at two levels.

**Compile time (Cargo features, `crates/wasmtime/Cargo.toml:180`–`181`).**

- `transaction-storage-optane` enables `OptanePmem`.
- `transaction-storage-cxl` enables `CxlPmem` and `PersistenceMode::RequireCxlPmem`.
- Both may be enabled. FileBacked and Volatile are always available.

**Run time (public API).** The embedder chooses a variant of
`TransactionStorageConfig` (`transaction/components.rs:103`):

```rust
pub enum TransactionStorageConfig {
    Volatile,
    FileBacked { memory_path: PathBuf, log_path: PathBuf, mode: TransactionStorageMode },
    OptanePmem { memory_path: PathBuf, log_path: PathBuf, mode: TransactionStorageMode },
    CxlPmem    { memory_path: PathBuf, log_path: PathBuf, mode: TransactionStorageMode },
}
pub enum TransactionStorageMode { Create { log_blocks: u32 }, Open }
```

`persistent_parts()` (`components.rs:139`) maps it to the private
`PersistentStorageBackend`. If the feature is missing, `validate_available`
fails; there is no silent substitution (test
`native_storage_features_fail_explicitly_without_substitution`,
`components/tests.rs:270`).

Inside the store, the backend chooses the internal `TransactionConfig`
(`store.rs:2216`, `:2269`):

- FileBacked → `TransactionConfig::with_file_backed_tmemory_path` /
  `_existing_path`.
- Optane, CXL → `TransactionConfig::with_dax_pmem_fsdax_path` /
  `with_dax_pmem_existing_fsdax_path`.

The log itself is created by `TxDurableLog::create_persistent_for_execution`
(`transaction/persist.rs:1696`). FileBacked builds a
`FileBackedMemoryBlockRegion`. Native policies build
`DaxPmemBlockRegion::create_persistent_log_for_execution` (`br.rs:6530`) and
tag the cleanup identity `DaxPmem` (Optane) or `CxlPmem` (CXL)
(`persist.rs:1719`).

### Internal `TransactionConfig` constructors (`transaction/config.rs`)

These are `pub(crate)`. They configure transactional linear memory, not the log.

| Constructor | Line | Backend | Persistence mode |
|---|---|---|---|
| `default()` | `:348` | `VMemory` | `ResearchPretendDaxPmem` (unused) |
| `with_tmemory_backend(DaxPmem)` | `:364` | `DaxPmem` + `ResearchTemp` | `ResearchPretendDaxPmem` |
| `with_file_backed_tmemory_temp()` | `:370` | `FileBackedMemory` temp file | n/a |
| `with_dax_pmem_fsdax_path(path)` | `:376` | `DaxPmem` + `FsDaxPath` | `RequireDaxPmem` |
| `with_dax_pmem_existing_fsdax_path(path)` | `:386` | `DaxPmem` + `ExistingFsDaxPath` | `RequireDaxPmem` |
| `with_file_backed_tmemory_path(path)` / `_existing_path` | `:396`, `:406` | `FileBackedMemory` | n/a |
| `with_dax_pmem_fsdax_regions(regions)` / `_existing_` | `:416`, `:427` | multi-region DAX, fixed address windows | `RequireDaxPmem` |
| `with_file_backed_tmemory_regions(regions)` / `_existing_` | `:440`, `:453` | multi-region file | n/a |

`set_dax_pmem_backing` (`:602`) derives the mode: only `ResearchTemp` is
research mode; every path-backed DAX backing is `RequireDaxPmem`.
`DaxPmemMemory::new_with_execution_owner` (`vm/memory/tmemory.rs:1111`)
rejects any other mode/backing pair. Multi-region configurations take a
`TMemoryRegionConfig` (`config.rs:154`: path, address base, reserved length,
optional NUMA node) and are validated through `RegionSetDescriptor`
(`tm/region.rs`).

### Backend comparison

| | Volatile | FileBacked | DAX research | DAX fsdax (internal) | OptanePmem | CxlPmem |
|---|---|---|---|---|---|---|
| Public selection | `Volatile` | `FileBacked`, or `Store::create/open_transaction_storage` | internal / tests | internal / tests | `OptanePmem` | `CxlPmem` |
| Feature | — | — | — | — | `transaction-storage-optane` | `transaction-storage-cxl` |
| OS / arch | any | Unix mmap | any (temp file) | Linux, x86_64 | Linux, x86_64 | Linux, x86_64 |
| Log type | `InMemoryTxDurableLog` | `FileBackedMemoryBlockRegion` | `DaxPmemBlockRegion` | `DaxPmemBlockRegion` | `DaxPmemBlockRegion` | `DaxPmemBlockRegion` |
| Mapping | anon | `MAP_SHARED` | `MAP_SHARED` temp | `MAP_SHARED_VALIDATE\|MAP_SYNC` | same | same |
| `flush` / `fence` | — | `msync` / `fdatasync` | no-op / no-op | CLWB dirty lines / SFENCE | same | same |
| Media check | — | regular file, no symlink | none | DAX inode attribute | + NFIT topology, Intel vendor | + CXL region, memory-controller domain |
| Recovery identity in manifest | — | empty | — | — | empty | namespace UUID + per-device serial and shutdown count |
| Manifest tag | — | 0 | — | — | 1 | 2 |
| Transactional linear memory | yes (`VMemory`) | yes (raw file) | yes | yes | **rejected** | **rejected** |
| Restart recovery | no | yes | no power-loss claim | yes | yes | yes |

The rejection of linear memory for native backends is in
`CheckedModule::with_storage_backend` (`transaction/reopen.rs:85`): "native
persistent object storage does not support transactional linear memory".

---

## 4.5 Addressing component

### Purpose

The addressing mode decides what a persistent reference word contains and how a
read finds the object's bytes. A build selects one mode at compile time (the
Cargo feature). Inside the runtime the mode is a type parameter.

```rust
// transaction/components.rs:20
pub enum TransactionAddressingMode {
    ObjectTable,       // stable names resolved through the object table
    PersistentOffset,  // physical offsets + separate identity metadata
}
```

`TransactionBuildComponents::compiled()` (`components.rs:44`) reports
`PersistentOffset` exactly when `transaction-address-offset` is enabled.
`validate()` (`:62`) rejects a request for the other mode. The feature also
enables `wasmtime-environ` and `wasmtime-cranelift` support for the 64-bit
reference ABI (`Cargo.toml:196`).

### Generic structure: the `Addressing` trait

`transaction/addressing.rs` models the mode as a type:

```rust
pub(crate) trait Addressing: 'static + Sized + Send + Sync {
    const KIND: TransactionAddressingMode;  // MODE remains as a former name
    const RELOCATION: bool;            // GC may move objects (offset: only with gc-offset-moving)
    const MUTABLE_HOMES: bool;         // records may be overwritten in place (object table only);
                                       // read by the compatibility matrix for Undo/Redo
    const GC_SELECTION_MAGIC: &'static [u8; 8]; // durable format bytes, per mode
    const GC_CERTIFICATE_MAGIC: &'static [u8; 8];
    const GC_CLOSURE_TAG: &'static [u8];
    const CONTROL_CLASS_COUNT: usize;  // 7 table, 12 offset
    const GC_IN_PLACE_SURVIVORS: bool; // nonmoving survivors (offset)
    const ROOT_SLOT_BYTES: usize;      // 8 table, 16 offset

    type RefBits;
    type Mutator;                      // per-Store mutator state (offset: direct mutator)
    type StateExt;                     // extra fields of TransactionStateG<A>
    type PreparedCommit; type CommitAdmission; type Targets;
    type PublicationPlan; type RecoveredInstall;

}
// The hooks, statically dispatched, are grouped into sub-traits that every
// mode implements (audit B6):
pub(crate) trait CommitAddressing: Addressing {
    // prepare_commit, acquire_commit_admission, validate_pending_commit,
    // validate_commit, retain_quarantined_admission, relocation_targets,
    // publish_relocated (closure over TransactionStateG<Self>),
    // prepare_publication_plan, publish_object_publications,
    // settle_publication, after_commit_lp, finish_outcome, abort_outcome,
    // preserve_commit_stack_roots
}
pub(crate) trait ReferenceAddressing: Addressing {
    // classify_ref, is_persistent_ref, names_no_object, encode_volatile,
    // encode_extern, extern_bridge_handle, cached_identity,
    // persistent_reference_for_object, object_id_for_ref,
    // detached_volatile_handle, live_ref_value, extern_* bridges
}
pub(crate) trait MutatorAddressing: Addressing {
    // set_mutator_enabled, suspend/resume/retain segment,
    // invalidate / reset / bump workspace, read backoff
}
pub(crate) trait RecoveryAddressing: Addressing {
    // decode_root_slot, prepare_recovered_install, install_recovered_staging
}
// transaction-mvcc only (addressing/mvcc.rs):
pub(crate) trait MvccAddressing: CommitAddressing + ReferenceAddressing {
    // publishes_native_graph, committed_targets,
    // rewrite_committed_table_value, quarantined_owner,
    // extern_durable_identity_for_native, extern_native_for_durable_identity,
    // stage_native_commit_history
}
pub(crate) struct ObjectTableAddressing;  // stable ObjectId names
pub(crate) struct PersistentOffset;       // DirectRef words
pub(crate) type SelectedAddressing = /* by Cargo feature */;
pub(crate) type TransactionState = TransactionStateG<SelectedAddressing>; // state.rs
```

These go through `A::...`:
- the commit path, publication, recovery install, reference classification and
  the GC format bytes;
- the collector contract (`collector.rs` reads `A::KIND` and `A::RELOCATION`,
  and derives `MOVING` and the manifest code from them, `manifest_code`).

Not everything mode-specific does yet: shared state code still has
`cfg(feature = "transaction-address-offset")` gates and `SELECTED_IS_OFFSET`
branches (below).

The durable format bytes are pinned by golden tests in both builds.

Codegen does not read the Cargo feature. `Tunables::transaction_addressing`
(`environ/src/tunables.rs:465`) carries the mode:
- `Config::validate` sets it from the build (`config.rs:2767`);
- a serialized module records it;
- loading a module compiled for the other mode fails with "module was compiled
  for ... addressing (transaction reference ABI)"
  (`engine/serialization.rs:289`).

**Where the generic structure stops.** One build compiles one implementation as
`SelectedAddressing`.

What type-checks in every build:
- `ObjectTableAddressing`;
- the shared generic code;
- the offset modules under `persist/` (`direct_address`, `direct_graph`,
  `direct_chain_recovery`);
- recovery `object_metadata/direct_chain`;
- `region_runtime/direct_chain_install`;
- the direct block-metadata exports.

So a change in shared code that breaks these modules fails the default build
too.

What stays offset-gated:
- the `impl Addressing for PersistentOffset`;
- the `state/direct_*` modules;
- the store root scanners (`direct_extern_roots`, `transaction_stack_roots`);
- the moving-offset GC.

They are written against the `TransactionState` alias. The alias's
~8,000-line inherent `impl` block (`state.rs`) is not generic over `A`. Making
it generic spreads into object GC, the collector traits and the logging scheme,
and a P14 attempt was reverted after 30–45 remaining errors.

Compiling both modes into one binary, so that each Store picks its own mode, is
therefore future work. It needs three things:
- that impl block made generic;
- the table layout (`vm/table.rs`) chosen by `A::KIND`;
- the shared test fixtures parameterised over `A`.

None of it changes behaviour or generated code. The libcall ABI unification
(always-`u64` `txref`) is a separate, generated-code-changing step and is
deliberately not done.

About 595 `transaction-address-offset` cfg sites remain in `crates/wasmtime`,
most of them in that alias-typed state code and in tests (attributes and
`cfg!` sites, one multi-line attribute counted once; the interface audit's
Appendix A script counted 603 at `1cac460b8e`, 206 of them outside tests).

### Object table (default)

- A persistent reference is a stable `ObjectId`. The `ObjectTable`
  (`transaction/object_table.rs:181`) maps it to an `ObjectTableSlot`
  (`:49`): kind, version, type layout, persistence flags and the current record
  handle.
- A read resolves the slot, then the record.
- Recovery rebuilds the table from recovered object winners
  (`ObjectIndexPersistencePolicy::RebuildOnRecovery`, `config.rs:331`).
  `PersistentIndex` is declared but rejected as not implemented.
- GC may move objects. Relocation updates the table, so references need no
  rewrite. All three collectors support moving in this mode
  (`collector.rs:105`).
- Undo and Redo logging **require** this mode (`Addressing::MUTABLE_HOMES`,
  rule 2 of `transaction/components/compatibility.rs`).

### Persistent offsets (`transaction-address-offset`)

The reference word is a 64-bit `DirectRef` (`transaction/direct_address.rs`):

```text
Persistent: bits 63..51 generation (13 bits) | bits 50..2 byte offset | bits 1..0 = 0b10
I31:        low bit 1
Volatile:   bit 63 tag, handle << 2, low bits 00
Extern:     bit 62 tag, handle << 2, low bits 00
Null:       0
```

```rust
pub(crate) const MAX_DIRECT_GENERATION: u32 = (1 << 13) - 1;   // :10
pub(crate) const MAX_DIRECT_FILE_OFFSET: u64 = (1 << 51) - 4;  // :11
impl PersistentDirectRef { pub(crate) fn new(file_offset: u64, generation: u32) -> Result<Self>; } // :24
impl DirectRef {
    pub(crate) fn decode(raw: u64) -> Result<Self>;          // low bits classified first
    pub(crate) fn as_raw(self) -> Result<u64>;
    pub(crate) fn decode_durable(raw: u64) -> Result<Self>;  // :116 rejects Volatile/Extern
}
```

Contracts:

- The offset is relative to one admitted storage image. A word is not portable
  between stores or backings.
- Offsets are 4-byte aligned.
- The generation is the block-metadata generation of the addressed chunk. A
  read validates framing, bounds and generation under source admission. A
  chunk reused at generation g+1 cannot satisfy a stale reference to g.
- `decode_durable` refuses process-local handles inside persistent records.
- The allocator never hands out a span whose generation would not fit 13 bits
  (`br.rs:5373`). Exhaustion permanently removes that span.

Implications:

| Concern | Object table | Persistent offset |
|---|---|---|
| Read path | slot lookup, then record | direct mapped record; no table lookup for payload |
| Object metadata | table | table still kept for CC, visibility, identity, layout, inventory |
| Moving GC | yes (copying, GCRL2 certificates) | nonmoving by default (GCIP1 in-place witness); moving only with `transaction-gc-offset-moving` + `RetainedGraph` (`collector.rs:105`) |
| GC recovery format byte | 1 / 4 / 6 | 2 or 3 / 5 / 7 (`collector.rs:60`) |
| Logging schemes | Zero, Undo, Redo | Zero only |
| Generation width | 30 bits (log entry) | 13 bits (reference word) |
| Space | old versions reclaimed by moving GC | nonmoving GC keeps any chunk holding a version of a live object |

The measured trade-off (offsets write about one third of the GC bytes, but end
2.56x more occupied after repeated updates) is in
`docs/shisoft/2026-11-14-nonmoving-offset-vs-moving-table-gc.md`. Integration
scope and restrictions are in
`docs/shisoft/2026-11-10-offset-addressing-integration.md`.

---

## 4.6 Public storage API on `Store`

All are behind `feature = "transaction"`.

```rust
// store.rs:1052
pub fn create_transaction_storage(
    &mut self, module: &Module,
    memory_path: impl AsRef<Path>, log_path: impl AsRef<Path>,
    tx_log_blocks: u32,
) -> Result<()>;

// store.rs:1158
pub fn open_transaction_storage(
    &mut self, module: &Module,
    memory_path: impl AsRef<Path>, log_path: impl AsRef<Path>,
) -> Result<()>;

// store.rs:974
pub fn configure_transaction_components(
    &mut self, module: &Module, config: &TransactionComponentConfig,
) -> Result<()>;
```

`create_transaction_storage` and `open_transaction_storage` always use the
FileBacked backend and the default collector. Use
`configure_transaction_components` with `TransactionComponentConfig::new(storage)`
(`components.rs:194`) to choose Optane, CXL or Volatile.

Preconditions (`ensure_transaction_storage_unconfigured`, `store.rs:1227`):

- storage not already configured on this store or its region runtime;
- no instances created;
- no active transaction.

Create sequence (`store.rs:1088`):

1. Check module, collector, logging scheme and backend
   (`CheckedModule::with_storage_backend`).
2. Validate the two paths are distinct regular paths, not symlinks.
3. `tx_log_blocks > 0`; neither file exists.
4. `preflight_path` on the log path.
5. Write `<log_path>.module` manifest: magic, backend tag, format byte
   (collector and logging bits), recovery identity, exact Wasm bytes; `fsync`
   file and parent directory (`reopen.rs:190`).
6. Create the region image and claim execution ownership.

Open sequence (`store.rs:1190`, `:2269`):

1. Verify the manifest **before** touching the log: backend tag, logging
   scheme, collector, module bytes, recovery identity (`reopen.rs:216`).
2. `preflight_path`.
3. Compute `tx_log_blocks` from the file length.
4. Detect and resume any pending publication cohort; it requires a fresh store
   and the same backend and linear backings.
5. Claim ownership of the log and every existing linear backing.
6. Recover; it never falls back to creation.

Error behavior:

- Preflight failures on open leave the store retryable.
- Failures after preflight require discarding the store.
- Creation is not atomic across files. Inspect partial files before retrying.
- Wrong backend on open: "persistent storage backend mismatch"
  (`reopen.rs:239`); test `manifest_backend_mismatch_rejected_before_log_recovery`
  (`components/tests.rs:476`).
- Second runtime on the same files: "storage belongs to another execution
  runtime".

Limits stated in the API docs: one module instance per store, exact module bytes
on reopen, no schema migration, and the caller must ensure exclusive file
access across processes.

---

## 4.7 How to add a backend

There are two cases.

### Case A: a new qualified PMEM medium on the existing DAX format

This is how CXL was added (`docs/shisoft/2026-11-13-cxl-native-backend.md`).

1. Add a Cargo feature in `crates/wasmtime/Cargo.toml` next to
   `transaction-storage-cxl`.
2. Add a variant to `PersistentStorageBackend` (`storage/mod.rs:19`) with a new
   `tag()`. Never reuse a tag; the manifest stores it.
3. Implement, in a new `storage/<name>.rs`, `preflight_path` (nearest existing
   ancestor) and `validate_mapping` (the actual opened FD). Extend
   `validate_available`.
4. If the medium has health or identity evidence, return it from
   `create_recovery_identity`. It is compared byte-for-byte on reopen.
5. Return a `PersistenceMode` from `persistence_mode()`. Add a variant to
   `PersistenceMode` (`br.rs:200`) and a flush kind to `PersistEngine::for_mode`
   if the flush or fence differs.
6. Add a `TransactionStorageConfig` variant and map it in `persistent_parts`.
7. Map the backend to a `DurableLogCleanupBackend` in `from_native_pmem_backend`
   (`persist.rs:1719`). Add a new cleanup variant if reclaim authority must not
   cross media.
8. Extend `components/tests.rs` (feature-absent rejection, shared runtime
   retention, manifest mismatch) and add an ignored real-hardware test.

### Case B: a new mapping or region implementation

1. Implement `DurableMappedBytes` with the contracts in §4.1. `store_atomic_word`
   must be a single aligned 8-byte store; `flush` plus `fence` must make data
   durable; a failed flush must leave the range dirty.
2. Build a region on it that keeps the TRG5 image and rules (§4.2). The safest
   route is to reuse `DaxPmemBlockRegion` by wrapping the new mapping.
3. Otherwise implement `BlockRegionBackend`, `PersistentGcRegion` and
   `DurableRegionStorage`. `DurableRegionLog<R>` then provides
   `TxDurableLogBackend` for free (`persist.rs:3365`).
4. Pin the backing with `StorageBackingPin` and route every mutation through the
   native mutation guard so execution ownership is enforced.

---

## 4.8 Tests and models

### Always-run tests (no hardware)

| Area | Test(s) | Location |
|---|---|---|
| Component selection | `requirements_reject_other_builds_without_silent_substitution`, `native_storage_features_fail_explicitly_without_substitution`, `shared_native_configuration_retains_backend_and_cohort_locks` | `transaction/components/tests.rs:4`, `:270`, `:322` |
| Native embedding (skip when the backend is unavailable) | `native_linear_module_rejected_before_storage_creation`, `native_ordinary_filesystem_rejection_leaves_setup_retryable`, `manifest_backend_mismatch_rejected_before_log_recovery` | `components/tests.rs:430`, `:451`, `:476` |
| CXL identity | `recovery_identity_binds_counter_device_and_namespace_not_sysfs_names`, `missing_or_untrustworthy_shutdown_health_is_not_clean` | `transaction/storage/cxl.rs:96` |
| Non-DAX rejection | `dax_pmem_fsdax_path_rejects_non_dax_storage` | `vm/memory/tmemory.rs:2775` |
| Execution ownership | owner tests | `vm/memory/tmemory.rs:2269`–`2342`; `persist_region_set/tests/linear_execution_owner_tests.rs` |
| Crash cuts on file-backed log | production log/GC cut tests using `persistence_sim` | `transaction/cxl_failure_tests.rs`; simulator `tm/block_region/persistence_sim.rs` |
| Direct reference codec | `persistent_generation_high_bits_are_not_handle_tags`, `canonical_words_round_trip_and_reject_truncation` | `transaction/direct_address.rs:127` |

`persistence_sim` is a test-only shadow of what survives a cut. It decides
durability from flush and fence events only. It rejects `remap_len`.

### Ignored tests that need real PMEM

| Test | Location | Environment |
|---|---|---|
| `dax_pmem_mapping_accepts_real_fsdax_path` | `br.rs:13427` | `WASMTIME_TEST_REAL_PMEM` set; `WASMTIME_TEST_DAX_PMEM_DIR` (default `/pmem0/wasmtime-dcpmm`) |
| `dax_pmem_fsdax_commit_survives_reopen` | `vm/memory/tmemory.rs:2836` | same |
| `dax_pmem_fsdax_live_growth_is_refused_before_mutation` | `vm/memory/tmemory.rs:2875` | same |
| `dax_pmem_fsdax_zero_capacity_grows_after_reopen` | `vm/memory/tmemory.rs:2909` | same |
| `dax_pmem_fsdax_durable_log_reuses_retired_object_chunk_after_reopen` | `transaction/persist.rs:7870` | same |
| `dax_pmem_fsdax_persistent_data_stress` | `transaction/persist.rs:7988` | `WASMTIME_TEST_REAL_PMEM=1` (exactly `1`), `WASMTIME_DAX_STRESS_BYTES` (per-root budget); optional `WASMTIME_DAX_STRESS_DIRS` (comma list), `WASMTIME_DAX_STRESS_SEED`, `WASMTIME_DAX_STRESS_KEEP_FILES=1`, `WASMTIME_DAX_STRESS_OBJECT_ONLY=1` |
| `optane_object_update_rolls_back_when_crashed_before_commit_point`, `optane_object_update_survives_crash_after_commit_point` | `transaction/optane_home_recovery_tests.rs:112`, `:123` | `WASMTIME_TX_PMEM_TEST_DIR` (a `dax=always` directory); feature `transaction-storage-optane`. Spawns the ignored child `optane_home_recovery_child`, which uses `WASMTIME_OPTANE_HOME_DIRECTORY`, `WASMTIME_OPTANE_HOME_MODE`, and `WASMTIME_TX_CRASH_BEFORE_COMMIT_LP` / `_AFTER_COMMIT_LP` (exit 77). |
| `cxl_native_guest_fixture` | `transaction/cxl_failure_tests.rs:262` | `CXL_GUEST_STORE_DIR` (absolute), `CXL_GUEST_ACTION=seed\|update\|read\|gc`; optional `CXL_GUEST_BACKEND=cxl\|optane\|file`, `CXL_GUEST_TMEMORY=1` (file only), `CXL_GUEST_HOLD=1`, `WASMTIME_STORAGE_FIXTURE_WAIT_FOR_GO=1` |
| `optane_pmem_commit_profile` (profiling) | `transaction/benchmark/storage.rs:596` | `WASMTIME_TRANSACTION_BENCH_PMEM_DIR`; optional `WASMTIME_TX_PROFILE_WAITS` |

Most real-PMEM tests return early with a message when the variable is missing,
so a run without it passes silently. Check the output for "set
WASMTIME_TEST_REAL_PMEM=1".

### Models

| Model | Location | Covers |
|---|---|---|
| Allocation / header / LP publication | `tests/transaction_gc_tla/scan_allocation_publication/` | Gate ordering, header-before-Active, retired reuse, cross-kind and cross-owner reuse; 138 checks incl. negative controls (`SkipSpanFence`, `ActiveBeforeHeader`, `ReuseBeforeCleanupFence`) |
| Retirement repair | `tests/transaction_gc_tla/scan_retirement_repair/` | Span metadata repair after cut |
| CXL persistence | `tests/transaction_cxl/model/` (`CxlPersistence.tla`, `WritebackOrder.tla`, `Concurrency.tla`, `Metadata.tla`) | Body before marker, out-of-order write-back, 8-byte word persistence, CAS, two crashes |
| CXL simulator | `tests/transaction_cxl/` (`sim/`, `qemu/`, `guest/`) | QEMU-routed CLWB/SFENCE to a durable shadow; results in `docs/shisoft/2026-11-13-cxl-failure-simulation-results.md` |
| Offset addressing | `tests/transaction_gc_tla/offset_*` | Direct-reference read/write/shortening protocols |

---

## 4.9 Known limits

1. The transaction log does not grow. Size it with `tx_log_blocks` at creation.
2. Region growth cannot move the reserved metadata blocks. One block-table block
   covers 16,384 blocks (8 GiB); growth past that boundary is refused.
3. Live DAX linear-memory growth under `RequireDaxPmem` is refused
   (**changing**, §4.3).
4. Optane and CXL backends reject modules with transactional linear memory.
5. Native PMEM needs Linux fsdax, `MAP_SYNC`, and x86_64 with CLWB. No other
   architecture is supported.
6. `ResearchPretendDaxPmem` flush and fence are no-ops. It makes no power-loss
   claim.
7. CXL health is a probe-time dirty-shutdown count. In-session resets,
   hot-plug and reconfiguration are outside the check.
8. Creation is not atomic across the manifest, log and memory files.
9. One module instance per store; exact module bytes on reopen; no migration of
   TRG4 or older images, or of older manifests.
10. Cross-process exclusion is the caller's job. Execution ownership is
    process-local.
11. Offset addressing: 13-bit generations; Zero logging only; nonmoving GC
    unless `transaction-gc-offset-moving`; words are not portable between images.
12. `ObjectIndexPersistencePolicy::PersistentIndex` is not implemented.
13. `persistence_sim` cannot model resize.

---

## Open questions

1. **`PWRegionHeader` and friends.** `PWRegionHeader`, `ChunkHeader`, `BlockEntry`
   and `ListKind` (`br.rs:4086`–`4171`) look like Wizard-era structures. The code
   writes `RegionHeader` to block 0, not `PWRegionHeader`. Confirm whether
   `PWRegionHeader` is still read anywhere or is dead.
2. **Tmemory mode for native backends.** Optane and CXL stores set the tmemory
   config through `with_dax_pmem_fsdax_path`, which yields `RequireDaxPmem`,
   even for CXL. Because linear memory is rejected for native backends this has
   no effect today. Should it become `RequireCxlPmem` when linear memory is
   allowed?
3. **Interleaved GC with offsets.** The 2026-11-10 integration note says
   `supports_interleaved_marking()` is false in the offset build. In this commit
   it equals `supports_incremental_collection()` (`collector.rs:99`), and the
   `RetainedGraph` doc says interleaving works "with either addressing policy".
   The note appears stale; confirm.
4. **Region header durability on creation.** `initialize_region_image`
   (`br.rs:7978`) writes the header, table and type-layout block, then does one
   flush and fence. A cut before that fence leaves a partial image. Is the
   expected recovery "reject and recreate", as the non-atomic creation docs
   imply?
5. **`IMMIX_LINE_MARK_META_KIND`.** Declared (`br.rs:4185`) but the image has
   exactly one descriptor (type layout). Is a line-mark table planned?
6. **Multi-region logs and in-place homes.** `DurableRegionLog<R>` reports
   `supports_in_place_object_homes() == true` for both the FileBacked and DAX
   regions (`transaction/persist.rs:3784`); the trait default is `false`
   (`:831`), and `TxDurableLog` also requires non-volatile publication
   (`:1496`). This section did not trace whether multi-region
   (`MultiRegionDurableLogBackend`) logs are reachable with Undo/Redo; see the
   logging section.
