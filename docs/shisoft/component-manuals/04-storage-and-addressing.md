> Part of the [component interface manual](00-overview.md). Describes commit `9da5ed8d16`; the log-backend dispatch (4.1, 4.4) describes `refactor/dispatch-audit-2026-11-21`; 4.5 describes `refactor/addressing-rehome-2026-11-21` (merged at `977da07280`); 4.5, 4.9 and 4.11 describe `refactor/review-pass-2026-11-22`; the reference word (4.5, 4.10) describes `refactor/ref-word-2026-11-22`; the `!` placeholders (4.1, 4.5, 4.10, 4.11) describe `refactor/never-type-2026-11-22`; the trait objects beside the log backend (4.4) describe `refactor/dispatch-leftovers-2026-11-23`; the flat log traits (4.1) and 4.7 describe the interface reduction (M00 0.8); names, counts and file references throughout were rechecked against `5460f25b17` (2026-11-25); the object record format (4.2), `PersistentIndex` (4.5, 4.9 item 14) and the count in 4.10 step 7 describe `63e339de08`.

# 4. Storage backends, durable region layout, and addressing

This section describes the storage layer under the transactional runtime. It
covers four interfaces:

1. The **storage backend** component: how bytes reach durable media.
2. The **durable region layout**: the on-media image format shared by the
   persistent backends.
3. The **addressing** component: how a persistent reference names an object.
4. The **public storage API** on `Store`.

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
| Media policy | `PersistentStorageBackend` (enum) | `transaction/storage/mod.rs` | Selects FileBacked, OptanePmem or CxlPmem; qualifies paths; supplies the recovery identity and `PersistenceMode`. |
| Mapped bytes | `DurableMappedBytes` (trait) | `br.rs` | Byte-level persistence primitives over one mapping. |
| Persist engine | `PersistEngine`, `PersistenceMode` | `br.rs`, `br.rs` | CLWB/SFENCE, or no-op in research mode. |
| Block region | `BlockRegionBackend` (trait) | `br.rs` | Chunk allocation and block metadata over a region image. |
| GC view | `PersistentGcRegion` (trait) | `br.rs` | Block-metadata access and retirement for the persistent collector. |
| Log storage | `DurableRegionStorage` (trait, 13 sections below) | `transaction/persist.rs` | Streams, appends, commit marking, recovery snapshot. |
| Log backend | `TxDurableLogBackend` (trait, 13 sections below) | `transaction/persist.rs` | What `TxDurableLog` calls, through a trait object (4.4); implemented by `DurableRegionLog<R>` for any `R: DurableRegionStorage` and by `MultiRegionDurableLogBackend<R>` for region sets. |
| Linear memory | `TMemoryBackendStorage` (trait) | `vm/memory/tmemory.rs` | Byte view for transactional linear memory (`tmemory`). |

Concrete implementations:

| Type | Location | Implements |
|---|---|---|
| `FileBackedMapping` | `br.rs` | `DurableMappedBytes` (`br.rs`), `MappedRegionSource` (`br.rs`) |
| `DaxPmemMapping` | `br.rs` | `DurableMappedBytes` (`br.rs`); wraps a `FileBackedMapping` plus a `PersistEngine` |
| `VMemoryBlockRegion` | `br.rs` | `BlockRegionBackend` (`br.rs`); volatile |
| `DaxPmemBlockRegion` | `br.rs` | `BlockRegionBackend` (`br.rs`), `PersistentGcRegion` (`br.rs`), `DurableRegionStorage` (`persist.rs`) |
| `FileBackedMemoryBlockRegion` | `br.rs` | `BlockRegionBackend` (`br.rs`), `PersistentGcRegion` (`br.rs`), `DurableRegionStorage` (`persist.rs`) |
| `InMemoryTxDurableLog` | `transaction/persist.rs` | `TxDurableLogBackend` (`persist.rs`); volatile |
| `MultiRegionDurableLogBackend<R>` | `transaction/persist_region_set.rs` | `TxDurableLogBackend`; routes a bound publication to one `DurableRegionLog<R>` of the set |
| `VMemory`, `DaxPmemMemory`, `FileBackedMemory` | `vm/memory/tmemory.rs` | `TMemoryBackendStorage` |

The two native regions share every member whose body is the same in both,
through `macro_rules!` in `br.rs`: `native_persistent_gc_region!` (the whole
`PersistentGcRegion` impl), `native_backend_shared_members!` (eight
`BlockRegionBackend` members) and `native_region_shared_methods!` (33
inherent methods), next to the older `image_refresh_methods!` (`br.rs`),
`direct_methods!` (`tm/block_region/direct_append.rs`), `raw_copy_methods!`
(`tm/block_region/gc_copy.rs`) and `reserved_native_io!`
(`tm/block_region/control_reservation.rs`). The three `native_*` macros
were filled on 2026-11-24 (`ff2daf127d`) with the members both types had
with the same text, moved unchanged apart from rustfmt re-wrapping. A member
that differs (flush, fence, growth, the mapping clone) stays in each type's
own impl.

**Sections of the log traits.** Each log trait is one trait whose members
are grouped by capability into `// ----` sections, each with its contract
as a comment (`persist.rs`): `TxDurableLogBackend` is the one object-safe
type the log holds (4.4), so its trait object has one vtable;
`DurableRegionStorage` is the one bound `DurableRegionLog<R>` and the GC
helpers take. `DurableRegionLog<R>` implements a log section over the
region section of the same name. Sections in their order (members; a
`#[cfg(test)]` member is in test builds only):

| Capability | `TxDurableLogBackend` section (members) | `DurableRegionStorage` section (members) |
|---|---|---|
| Whether flushes are synchronous | Flush ordering (1) | in Append (`flush_is_synchronous`) |
| In-place object homes and image logs (Undo, Redo) | Object homes (5, one `#[cfg(test)]`) | Object homes (4, one `#[cfg(test)]`) |
| Direct records (persistent offsets, moving GC) | Direct records (3) | Direct records (2) |
| Control records of a control publication | Control records (6) | Control records (4) |
| Publication binding, execution ownership | Publication (6) | Publication (4, append-policy slots) |
| Appends, the commit point, flushes, fence; linear-undo retirement | Append (9) | Append (10, with stream cursors) |
| Type-layout metadata | Type layouts (2, one `#[cfg(test)]`) | Type layouts (2) |
| Recovery snapshot | Recovery (4) | Recovery (2) |
| GC record stream | GC stream (8, one `#[cfg(test)]`) | GC stream (2) |
| GC pages and manifests (`gc_pages.rs`) | GC pages (5, one `#[cfg(test)]`) | – (read through `DurableRegionStorage::view`) |
| GC object scans, validation and copies | GC copy (10, one `#[cfg(test)]`) | GC copy (4, raw copies) |
| GC retirement | GC retirement (4) | GC retirement (2) |
| Test hooks | Test hooks (10, all `#[cfg(test)]`) | Test hooks (1, `#[cfg(test)]`) |
| Arenas and commit admission | – | Arenas (4) |
| Storage identity and the mapped image | – | Image (4) |

Each implementer has one `impl` block of a log trait, laid out in the same
sections. The two native regions share theirs: `native_region_storage!`
(`persist.rs`) forwards every `DurableRegionStorage` member to the region's
inherent method, and differs per region only in its arguments (the
`ControlReservationRegion`/`ControlRegionWriter` variant, the preparation
binder, the recovery function, and `flush_is_synchronous` for the
file-backed region: `cfg!(target_os = "linux")`, since only Linux's
`msync(MS_SYNC)` is the range's `fdatasync`; elsewhere the commit path keeps
its fence after the log flush). The log traits were split into 13 chained supertraits
each until 2026-11-24; the flat traits have the same members, defaults and
overrides.

The Optane and CXL backends are **not** separate region types. Both use
`DaxPmemBlockRegion` with a `DaxPmemMapping`. Only the media policy, the
`PersistenceMode`, the recovery identity and the cleanup identity differ
(`transaction/persist.rs`).

### `DurableMappedBytes`: the persistence primitives

```rust
// br.rs
pub(crate) trait DurableMappedBytes: core::fmt::Debug {
    fn len(&self) -> usize;
    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>>;
    fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()>;
    fn store_atomic_word(&mut self, offset: usize, bytes: [u8; 8]) -> Result<()>;
    fn flush(&self, offset: usize, len: usize) -> Result<()>;
    fn fence(&self) -> Result<()>;
    fn remap_len(&mut self, new_len: usize) -> Result<()>;
}
```

Contracts, as implemented:

| Method | Contract | File-backed (`br.rs`) | DAX (`br.rs`) |
|---|---|---|---|
| `write` | Copies bytes into the mapping. Visible to readers. **Not durable.** Marks the touched lines dirty (so does `store_atomic_word`; the rebuildable forward-cell stores of persistent offsets count as stores but mark nothing, since every open rebuilds the cells). Bounds-checked. Takes the native mutation guard, which enforces execution ownership. | `copy_nonoverlapping` into the `MAP_SHARED` mapping (`br.rs`). | Same copy, through the wrapped mapping, into a `MAP_SHARED_VALIDATE \| MAP_SYNC` mapping. |
| `store_atomic_word` | One naturally aligned 8-byte `AtomicU64` store with `Release` ordering (`br.rs`). Unaligned offsets are rejected. Used for the TRG5 metadata gate. Not durable until flushed and fenced. | Same. | Same. |
| `flush` | Initiates write-back of `[offset, offset+len)`. Durable only after a later `fence`. | `msync(MS_SYNC)` over the page-aligned range (`br.rs`). Dirty-line set is consumed; on error it is re-marked so a retry still writes back. | CLWB of every 64-byte line in the range that is **dirty** or **in flight for another thread** (taken by that thread's flush and not yet fenced by it), not every line (`br.rs`). Other clean lines are skipped. The dirty lines are taken and stay in flight until this thread's `fence`. |
| `fence` | Orders and completes all earlier flushes. After it returns, flushed bytes are durable under the backend's persistence model. | `File::sync_data` (fdatasync) (`br.rs`). | `SFENCE` (`br.rs`), which orders only the calling thread's CLWBs; the lines this thread took are then no longer in flight. |
| `remap_len` | Grows the backing file and remaps. Shrinking a fixed window is refused. Invalidates every handle's allocator image. | `set_len`, remap, unmap old, then `sync_all` (`br.rs`). | Same, plus explicit zero-fill and `sync_data` of the new range (`prezero_sync_dax_range`, `br.rs`), then re-check the DAX inode attribute (`br.rs`). |

`FileBackedMapping` also has `fence_all` (`sync_all`, `br.rs`). It is used
after file creation and remap, where file-size metadata must be durable.

**What the file-backed commit path calls.** `FileBackedMemoryBlockRegion`
calls `FileBackedMapping`'s inherent methods, not the trait:
`FileBackedMemoryBlockRegion::flush` checks the range and calls the inherent
`FileBackedMapping::flush`, and `fence` calls the inherent
`FileBackedMapping::fence_data` (`br.rs`), so the commit path's
`flush_data_chunk`, `flush_log_block` and `fence` reach `msync` and
`fdatasync` without the trait. `impl DurableMappedBytes for
FileBackedMapping` forwards each member to the same inherent method
(`flush` to `flush`, `fence` to `fence_data`), so the behaviour is the
table's either way; the trait is what the generic TRG5 helpers
(`stage_block_meta_body`, `prepare_retired_reuse`,
`write_persistent_block_meta`) and the shared growth helpers
(`existing_image_block_count`, `publish_region_block_count`) take.

**Write-back ownership (DAX).** The dirty-line set is shared by every thread
that stores into a backing, and a DAX write-back is two steps on one thread:
CLWB, then SFENCE, and SFENCE orders only the CLWBs of the thread that
issues it. A flush that takes a dirty line therefore owes that line a CLWB
and a fence. Until its thread has fenced, the line is clean in the set but
not durable: it is *in flight*. The rule is that a flush never relies on a
write-back another thread has not fenced:

- `DaxPmemMapping::flush` and `DaxPmemBlockRegion::flush_for_capture` take
  their lines with `NativeExclusion::take_dirty_for_write_back`
  (`tm/block_region/dirty_lines.rs`). It removes the dirty lines of the
  range and records them as in flight for the calling thread, and it also
  returns the lines of the range that another thread holds in flight. The
  flush writes back both.
- `PersistEngine::fence` advances the calling thread's fence count after the
  SFENCE (`dirty_lines::thread_fenced`). An in-flight entry taken before that
  fence is durable; the next flush that searches its shard drops it.
  Reading another thread's count there is a cache miss under the shard
  lock, so the dirty set keeps different committers in different shards
  where it can: the shard of a block is turned per arena
  (`ShardedDirtyLines::piece`), since block `i` of every arena used to share
  one shard and each committer writes the first blocks of its own arena.
- So after a thread's `flush` and `fence` of a range return, every line of
  the range that was stored to before the flush was written back by a CLWB
  that the thread's own fence, or a completed fence of another thread,
  ordered.

Without the rule (before 2026-11-26) a thread could lose a committed write
under Undo or Redo. Store T overwrites an object home in a data chunk that
store W appends to; W's `flush_data_chunk` takes T's dirty line before T's
flush; T's flush finds the line clean, T fences and acknowledges; a power
cut before W's CLWB leaves a committed transaction with an old or torn
home, which recovery does not repair. The same holds for any two flushes
whose ranges share a line. The file-backed flush is not affected: its
`msync` covers its whole range whatever the marks say and is synchronous.
A line in flight for a thread that never fences again stays in flight, and
later flushes of it by other threads write it back again; that costs one
CLWB per such line and is always safe. Test:
`dax_flush_writes_back_lines_another_thread_took_and_has_not_fenced`
(`br.rs`), `taken_lines_stay_in_flight_until_the_taker_fences`
(`tm/block_region/dirty_lines.rs`).

`PersistEngine::for_mode` (`br.rs`) maps a mode to a flush kind:

| `PersistenceMode` (`br.rs`) | Flush kind | `flush` | `fence` |
|---|---|---|---|
| `ResearchPretendDaxPmem` | `NoopResearch` | no-op | no-op |
| `RequireDaxPmem` | `X86Clwb` (needs CPUID.7.EBX bit 24) | `clwb` loop (`br.rs`) | `sfence` |
| `RequireCxlPmem` | `X86Clwb`; also needs feature `transaction-storage-cxl` | `clwb` loop | `sfence` |

Non-x86_64 targets fail with "DAX PMEM is unsupported on this target"
(`br.rs`). There is no `clflushopt` or ARM fallback.

Note the two "persistence mode" enums. `TMemoryPersistenceMode`
(`transaction/config.rs`) has only `ResearchPretendDaxPmem` and
`RequireDaxPmem`; it configures linear memory. `PersistenceMode` (`br.rs`)
adds `RequireCxlPmem`; it configures the mapping engine.

### `BlockRegionBackend`

```rust
// br.rs (abridged)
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
  A corrupt header must not opt into volatile replay (`br.rs`).
- `alloc_chunk` returns a contiguous run of blocks whose metadata is durably
  `Active` before it returns (see TRG5 below).
- `grow_*` default to an error. Only regions that support growth override them.

### `PersistentGcRegion`

```rust
// br.rs (required methods)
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

Provided methods include `gc_retire_generation` (`br.rs`). It retires a
chunk only if the metadata is Active or Sealed, the generation and kind match,
the block is the chunk start, and the chunk is not the current writable tail of
its stream. Otherwise it returns `Ok(false)`. Retirement authority must come
from a durable replacement; callers must never match by address after reuse.

### Media qualification (Optane, CXL)

`PersistentStorageBackend` methods (`transaction/storage/mod.rs`):

```rust
pub(crate) fn tag(self) -> u8;                                   // 0/1/2
pub(crate) fn validate_available(self) -> Result<()>;            // feature + Linux
pub(crate) fn preflight_path(self, path: &Path) -> Result<()>;   // topology of the path, else its immediate parent
pub(crate) fn validate_mapping(self, file: &File, path: &Path) -> Result<()>; // actual opened FD
pub(crate) fn create_recovery_identity(self, path: &Path) -> Result<Vec<u8>>;
pub(crate) fn verify_recovery_identity(self, path: &Path, baseline: &[u8]) -> Result<()>;
pub(crate) fn persistence_mode(self) -> Result<PersistenceMode>; // FileBacked => error
```

Each native policy implements the private `PmemPolicy` trait (`AVAILABLE`,
`preflight_path`, `validate_mapping`, `recovery_identity`) in its own module
(`storage/optane.rs`, `storage/cxl.rs`), each gated once on its `mod` line.
`SelectedOptane` and `SelectedCxl` (one `cfg_select!` each) name the policy,
or `!` (`impl PmemPolicy for !`), which refuses every check, where the feature is off; the methods above dispatch on
the enum to those aliases and carry no cfg.

What each policy checks:

- **All native policies.** The opened file must carry the `STATX_ATTR_DAX`
  attribute (`ensure_fsdax_file`, `br.rs`; `statx`, `br.rs`). The
  writable mapping must accept `MAP_SHARED_VALIDATE | MAP_SYNC`
  (`FileMappingPolicy::SyncDax`, `br.rs`). There is no fallback to a plain
  shared mapping. The policy survives clones and remaps.
- **Optane** (`transaction/storage/optane.rs`). Sysfs topology for the FD's
  device must have provider `ACPI.NFIT`, persistence domain `memory_controller`
  or `cpu_cache`, and every DIMM must report NFIT vendor `0x8089` or `0x8086`
  with no `cxl` child (`transaction/storage/cxl_topology.rs`). Recovery
  identity is empty.
- **CXL** (`transaction/storage/cxl.rs`). Sysfs topology must show a CXL NVDIMM
  region with a protected `memory_controller` domain
  (`cxl_topology.rs`). The recovery identity binds the namespace UUID and,
  per mapped device, its stable serial and dirty-shutdown counter
  (`encode_identity`, `cxl.rs`). It is read through `validate_cxl_path`,
  the one check that walks up to the nearest existing ancestor of a missing
  path. Missing UUID, missing or zero serial,
  missing counter, counter `>= u32::MAX`, or duplicate devices are errors. The
  identity is written into the module manifest at creation
  (`transaction/reopen.rs`). On open, a changed identity refuses recovery
  with "persistent storage identity or CXL dirty-shutdown count changed;
  recovery is refused" (`storage/mod.rs`).

### Execution ownership

Each actual backing file is owned by at most one execution runtime per process.

- `StorageCoordinationKey` (`br.rs`) identifies a backing by
  `(device, inode)` on Unix. Paths are locators, not identities.
- `StorageBackingPin` (`br.rs`) keeps a duplicated FD open as lifetime
  evidence. It grants no mutation rights.
- `StorageExecutionOwner` (`tm/block_region/execution_owner.rs`) holds pins.
  `claim(pins)` publishes ownership of all pins atomically in a
  process-global registry. It requires each backing's operation lock to be idle;
  claim before opening or recovery.
- `check_storage_execution_owner` runs in the native mutation guard. If
  another live owner holds the key, mutation fails with **"storage belongs to
  another execution runtime; use its shared runtime"**. Pure mapped reads need no
  ownership.

The fix for this error is to share the runtime that already owns the storage,
not to open the file a second time. Tests: `vm/memory/tmemory.rs`,
`transaction/persist_region_set/tests/linear_execution_owner_tests.rs`.

---

## 4.2 Durable region layout

### Purpose

All persistent backends (FileBacked, DAX research, DAX fsdax, Optane, CXL) use
one region image format for the transaction log. DAX linear memory uses the
same format with one payload chunk. File-backed linear memory does **not**: it
is a raw byte file (`FileBackedLinearRegion`, `tm/linear_region.rs`).

### Version and magic

```rust
// tm/durable_log.rs
pub(crate) const REGION_MAGIC: u32 = 0x5452_4735;   // "TRG5"
pub(crate) const LOG_BLOCK_MAGIC: u32 = 0x544c_4f47;
pub(crate) const DATA_CHUNK_MAGIC: u32 = 0x5444_4154;
```

The magic is the format version. The comment at `durable_log.rs` states
the rule: TRG5 images only. TRG4 assumed an atomic 32-byte metadata write; it and
older images are rejected. There is no migration path.

A second format switch is `REDO_FORMAT` (`durable_log.rs`). Log role 3, data
role 4 and `BlockKind::RedoLog = 5` are valid only in a build with
`transaction-logging-redo`. Other builds fail closed on them.

### Image geometry

`BLOCK_SIZE` is 512 KiB (`br.rs`). The image is an array of blocks.

| Block(s) | Content | Source |
|---|---|---|
| 0 | `RegionHeader` (48 bytes) | `tm/metadata.rs` `REGION_HEADER_BLOCK` |
| 1 .. 1+T | Block metadata table, 32 bytes per block. `T = ceil(num_blocks*32 / 512 KiB)`, at least 1. | `metadata.rs` |
| next 1 | Metadata descriptor table (one `MetaDataDesc`, 32 bytes) | `metadata.rs` |
| next 1 | Type-layout metadata block (4-byte length + `TypeLayoutRegistry` encoding) | `metadata.rs` |
| rest | Payload: log blocks and data chunks | |

`reserved_metadata_blocks(n)` (`metadata.rs`) returns the count of reserved
blocks. With one table block, that is 4. One table block covers 16,384 blocks
(8 GiB). A region with no blocks beyond the reserved ones is refused ("has no
data capacity", `br.rs`).

### `RegionHeader`

```rust
// tm/durable_log.rs   (little-endian, 48 bytes)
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

`StorageIncarnation` (`durable_log.rs`) is a random 128-bit identity created
at initialization (`fresh_storage_incarnation`, `br.rs`). Deferred cleanup
and allocator coordination bind to it, not to the path. Validation on open
(`validate_region_header`, `br.rs`) checks magic, nonzero incarnation,
block size, canonical table geometry, `num_blocks` equal to the mapping
length, and exactly one type-layout descriptor. In offset builds,
`validate_direct_region_geometry` (`br.rs`) applies the same canonical
geometry for the direct user reader.

`PWRegionHeader`, `BlockEntry`, `ChunkHeader` and `LineMark` (`br.rs`)
are Wizard-style in-RAM allocator structures. `BlockEntry` and `LineMark` are
kept per block and per 256-byte Immix line in RAM. They are not part of the
TRG5 on-media header; `PWRegionHeader` and `ChunkHeader` are not used at
all (4.9).

### `BlockMeta`: the 32-byte descriptor

```rust
// tm/durable_log.rs   (repr(C), little-endian on media)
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

`BlockState` (`durable_log.rs`): `Free = 0`, `Active = 1`, `Sealed = 2`,
`Retired = 3`.

`BlockKind` (`durable_log.rs`): `Free = 0`, `Log = 1`, `ObjectData = 2`,
`LinearUndo = 3`, `Metadata = 4`, `RedoLog = 5` (Redo builds only).

Every block of a chunk carries the same descriptor. `chunk_start` and
`chunk_blocks` name the chunk. `owner_thread` holds the stream id for log and
data chunks (`alloc_log_block` passes `stream_id`, `br.rs`).

Decoding rules (`BlockMeta::from_bytes`, `durable_log.rs`):

- If the gate says `Free`, kind must be `Free`. The body is **ignored** and
  the result is `free()` with the gate's generation. The generation is never
  reset on recovery.
- Otherwise padding and `reserved1` must be zero, kind must not be `Free`,
  `chunk_start != NO_NEXT_BLOCK`, and `chunk_blocks > 0`.

### TRG5 persistence rules

The helpers are at `br.rs`. The first 8-byte word is the only
authority gate. Bytes 8..32 may change only while the gate is durably `Free`.

| Rule | Code | Statement |
|---|---|---|
| R1. Gate is atomic | `block_meta_gate`, `write_persistent_block_meta` | State changes are one `store_atomic_word` on bytes 0..8. A 32-byte write is never assumed atomic. |
| R2. Free gate ignores body | `BlockMeta::from_bytes` | A Free gate makes any old/new mix of body bytes harmless. Moving to Free never clears the body. |
| R3. Body before Active | `stage_block_meta_body` (`br.rs`) | Write bytes 8..32 of every block, flush, fence. Only then store the Active gate. |
| R4. Live body is immutable | `write_persistent_block_meta` (`br.rs`) | Changing a body under a non-Free gate fails: "cannot change live metadata body; stage through durable Free first". Seal and retire change only the gate. |
| R5. Retired reuse | `prepare_retired_reuse` (`br.rs`) | A Retired block at generation g is first gated `Free` at g+1, flushed and fenced, **before** the old chunk header or body is touched. |
| R6. Same geometry for reuse | `reusable_chunk_generation` (`br.rs`) | A Retired span is reusable only as the identical chunk (same start and length). Mixed Free/Retired spans or mixed generations are not reused. |
| R7. Empty framing before Active | `alloc_chunk_for_kind_with_initializer` (`br.rs`) | The new empty log or data header is written, flushed and fenced before the Active gates. |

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
(`MAX_DATA_BLOCK_GENERATION`, `durable_log.rs`). In offset builds the
limit is 13 bits (`MAX_DIRECT_GENERATION`). Exhaustion is permanent for that
span: it is never wrapped or reset, and every allocator's first-fit scan
skips a Retired span at the last generation in both builds
(`reusable_chunk_generation`, `br.rs`; until 2026-11-27 an object-table
build failed the allocation instead).

### Log blocks, data chunks, and stream chains

| Header | Location | Fields |
|---|---|---|
| `LogBlockHeader` (20 B) | `durable_log.rs` | `magic`, `stream_id`, `block_seq`, `next_block`, `entry_count` |
| `DataChunkHeader` (28 B) | `durable_log.rs` | `magic`, `stream_id`, `chunk_seq`, `next_chunk`, `chunk_blocks`, `tail_block_delta`, `tail_in_block` |
| `TxLogEntry` (32 B, align 32) | `durable_log.rs` | `logical_id`, `version`, `tx_meta`, `data_block`, `data_offset`, `crc32`, `entry_meta` |

- A **log block** is a one-block chunk of kind `Log`. Fixed 32-byte
  `TxLogEntry` records follow the 20-byte header, at `20 + 32 * i`: an
  entry is half a cache line long, but the header offsets the array, so
  every second entry straddles two 64-byte lines.
- A **data chunk** is a multi-block chunk of kind `ObjectData`, `LinearUndo` or
  `RedoLog`. Variable-length data records follow the header. The tail is
  `(tail_block_delta, tail_in_block)`.
- A **stream** is a singly linked chain per `stream_id`: log blocks via
  `next_block` with increasing `block_seq`, data chunks via `next_chunk` with
  increasing `chunk_seq`. `NO_NEXT_BLOCK = u32::MAX` ends a chain. The links
  are hints: recovery orders a stream by sequence numbers. A link is stored
  into the previous tail when the stream rolls over, and the native regions
  flush that header line at once (no fence of its own), since no later
  flush of the stream covers the old tail; otherwise its dirty line would
  stay in the dirty-line set for good (`tm/block_region/dirty_lines.rs`,
  "Keeping the set bounded"; test `tm/block_region/dirty_bound_tests.rs`).
- Log entries point to records by `(data_block, data_offset)` and carry the
  data block's generation in `entry_meta` (`TxEntryMeta`, bits 2–31; `tx_meta`
  is the txid and the commit bit). Recovery uses the generation to reject
  entries that point into a reused chunk.

Commit points, roles and recovery are covered in the logging and recovery
sections of this manual.

### Object records

Line numbers in this subsection are at `63e339de08`; `T/` is
`transaction/`. Every integer is little-endian.

An object publication is a data record of role `TObjectPub` (role 0) in an
`ObjectData` chunk. The data record starts with a 24-byte
`TxDataRecordHeader` (`tm/durable_log.rs:710`), and its payload is one object
record. When a mapped record is admitted,
`validate_mapped_persistent_record_from_source` (`T/object_heap.rs:803`)
checks the data header against the object's identity, record version, kind,
role and type layout, and its `payload_len` against `record_len` (`:855`).

| Part | Location | Bytes |
|---|---|---|
| `TxObjectHeader` (32 B) | `T/object_heap.rs:137` | 0 `record_len` u64, 8 `object_id` u64 (`ObjectId.object_index`), 16 `version` u32, 20 `kind` u16 (`ObjectKind`: `Struct` 0, `Array` 1; `T/object_value.rs:30`), 22 `flags` u16, 24 `type_layout_id` u32, 28–31 zero |
| `TxArrayHeader` (40 B, arrays only) | `T/object_heap.rs:178` | 0–31 the `TxObjectHeader`, 32 `length` u32, 36–39 zero |
| value slot (20 B each) | `T/object_heap.rs:37`, `:1963` | 0 `tag` u32, 4 `low` u64, 12 `high` u64 |

- The three on-media sizes are compile-time asserts:
  `size_of::<TxObjectHeader>() == 32` and `size_of::<TxArrayHeader>() == 40`
  (`T/object_heap.rs`, after `TxArrayHeader`), and
  `size_of::<TxDataRecordHeader>() == 24` with `BYTE_LEN == 24`
  (`tm/durable_log.rs`). A layout change fails the build instead of
  changing the format.
- `TxObjectHeader::as_bytes` (`T/object_heap.rs:149`) writes 28 bytes of
  fields into a buffer of `size_of::<TxObjectHeader>()`, which is 32
  (`repr(C)`, 8-byte alignment), so bytes 28–31 are zero.
  `serialize_record` (`T/object_heap.rs:1924`) pads an array header to
  `size_of::<TxArrayHeader>()` = 40 the same way. Readers take the fields
  at those offsets (`read_from_prefix`, `T/object_heap.rs:160`; the array
  length, `decode_record_metadata`, `T/object_heap.rs:1854`).
- The slots start at byte 32 for a struct and 40 for an array
  (`payload_offset`, `T/object_heap.rs:1824`): one per field, or `length`
  for an array, so `record_len` = header + 20 × slots. A slot is the
  serialized `ObjectValueAbi` (`T/object_value.rs:148`) with no padding;
  the in-memory `repr(C)` struct is 24 bytes, and the record never holds
  that form.
- **Array length limit.** A record must fit every storage's record length:
  a data record's `payload_len` is a `u32`, and an offset store's native
  record holds the 24-byte outer header, the record and the 80-byte
  auxiliary version frame under one `u32` length. The stricter bound,
  `MAX_PERSISTENT_OBJECT_RECORD_BYTES` = 2^32 − 1 − 24 − 80 bytes
  (`T/object_heap.rs`), allows 214,748,357 array elements. Every
  transactional array constructor (`tarray.new`, `tarray.new_default`, their
  constant-expression variants, `new_fixed`, `new_data`, `new_elem`) admits
  the guest length against it and against the heap's configured limits
  (`ObjectHeapLimits::admit_array_record`: `max_volatile_bytes`,
  `max_owned_payload_bytes`, `max_transient_bytes`) before anything is
  allocated, and reserves the values fallibly
  (`ObjectTable::reserve_array_values`, `try_reserve_exact`): a refused
  length traps with "object heap array record limit reached", and an
  allocator refusal is an error, not an abort. Before 2026-11-27 the
  constructors built `vec![value; len]` from the guest's `u32` first.

Slot tags (`T/object_value.rs:127-136`), checked on decode by
`ObjectValueAbi::from_parts` (`T/object_value.rs:155`):

| Tag | Value | `low` | `high` |
|---|---|---|---|
| 0 `I32` | `i32` | the value as `u32`, zero-extended | 0 |
| 1 `I64` | `i64` | the bits | 0 |
| 2 `F32` | `f32` bits | zero-extended | 0 |
| 3 `F64` | `f64` bits | the bits | 0 |
| 4 `V128` | `v128` | bytes 0–7 | bytes 8–15 |
| 5 `REF` | object reference, object table | 0 for null, else `object_index + 1` | 0 |
| 6 `FUNCREF` | durable funcref | module fingerprint | function index (bits 0–31), type layout id (bits 32–63, non-zero) |
| 7 `EXTERNREF` | durable externref | handle | namespace (bits 0–31), type layout id (bits 32–63, non-zero) |
| 8 `I31` | `i31` | the 31-bit value | 0 |
| 9 `DIRECT_REF` | reference, persistent offsets (`transaction-address-offset` only) | `DirectRef` word | 0 for null and i31, else `object_index + 1` |

How a reference is stored:

- **Object table.** Tag 5, `low` = `ObjectId.object_index + 1`, 0 for null
  (`PersistentObjectRefRaw`, `T/object_value.rs:61`). The record names no
  location: the table maps the id to the current record (4.5).
- **Persistent offsets.** When a commit's records are placed,
  `T/persist/direct_graph.rs:210-241` sets `DIRECT_OBJECT_RECORD_FLAG`
  (0x8000, `T/direct_address.rs:15`) in the header's `flags` and rewrites
  every reference slot to tag 9. `low` is the `DirectRef` word: 0 for null,
  `(value << 1) | 1` for an i31, and for an object
  `PersistentDirectRef::as_raw` (`T/direct_address.rs:48`),
  `generation << 51 | file_offset | 2`. `high` is the target's identity
  metadata, `object_index + 1`. `DirectRef::decode_durable`
  (`T/direct_address.rs:118`) accepts only null, i31 and persistent words
  in a record and refuses a volatile or extern handle ("process-local
  direct reference in persistent record"); `from_parts` also requires
  `high != 0` for an object and `high == 0` for null and i31.

`ObjectRecordLocation` (`T/object_heap.rs:127`) is RAM state with no
encoding: `chunk_start_block`, `chunk_blocks`, `data_block`, `data_offset`
(`u32` each) and `record_len` (`u64`). `(data_block, data_offset)` is where
the record's data record starts, as a log entry names it (above), and
`absolute_offset` (`T/object_heap.rs:1770`) is
`data_block × BLOCK_SIZE + data_offset`. A record mapped from a recovered
winner sets `chunk_start_block` to `data_block` and `chunk_blocks` to 0
(`T/object_heap.rs:743`); a volatile record keeps a location only in test
builds.

Two version widths. `ObjectTableSlot.version` (`T/object_table.rs:54`) is
`u64`: the object table's version of the object, from the `u64` counter
`next_version` (`T/object_table.rs:201`, `bump_object_version` at `:2929`).
`TxObjectHeader.version` (`T/object_heap.rs:140`) is `u32`: the record
version, from the `u32` counter `next_record_version`
(`T/object_table.rs:202`, `bump_record_version` at `:2937`), which the data
record header and the log entry also carry as `u32`. They are separate
counters, not one value narrowed. The record counter fails with "object
record version overflow" instead of wrapping.

### Metadata tables (`tm/metadata.rs`)

- `TYPE_LAYOUT_META_KIND = 0x5459_5045_4c41_594f` ("TYPELAYO") is the
  only descriptor kind written. `MetaDataDesc` (`br.rs`) is 32 bytes:
  `kind`, `fixed_bytes`, `unit_size`, `bytes_per_unit`, zero padding, `offset`.
- The type-layout block holds a 4-byte payload length and the encoded
  registry. `append_type_layout_to_block` appends one layout, is a
  no-op if an equal layout exists, and fails when the block is full ("type
  layout metadata block is full").
- There is no line-mark descriptor kind: the image has no line-mark table.

---

## 4.3 Growth

| Operation | Location | Behavior |
|---|---|---|
| Transaction log growth | `store.rs` | Not automatic. Capacity is fixed by `tx_log_blocks` at creation. |
| `DaxPmemBlockRegion::grow_to_blocks` | `br.rs` | Remaps, writes Free gates for new blocks, rewrites the header, flushes, fences. Refused if the block table, descriptor or type-layout blocks would move. |
| `FileBackedMemoryBlockRegion::grow_to_blocks` | `br.rs` | The same refusals and the same protocol as DAX (since 2026-11-27): remaps unless the file is already long enough (the new file length is durable first), writes Free gates for the new blocks, flushes and fences them, then publishes the block count as one atomic header word (`publish_region_block_count`, shared), flushes and fences. Open takes the header's count over a longer file (`existing_image_block_count`, shared), so a cut anywhere reopens at the old or the new count. Before, the gates and a whole-header rewrite shared one fence, and open required the file length to equal the header's count: a cut after the remap left an image that failed to open. Test: `file_backed_growth_cuts_reopen_at_the_old_or_the_new_block_count` (`tm/block_region/persistence_sim/tests.rs`; the simulator models a growth as durable at once). |
| `DaxPmemBlockRegion::grow_linear_payload_to_blocks` | `br.rs` | Crash-safe live growth of a DAX linear payload from N to M blocks, each step ending with a fence: extend and zero the file; stage blocks `[N, M)` as Active payload blocks recording M; publish the header's block count (one atomic word); commit by storing the first payload block's `chunk_blocks` (one atomic word); then finish the old blocks' `chunk_blocks`. |
| Recovery of an interrupted growth | `br.rs` (`repair_interrupted_linear_payload_growth`, `existing_image_block_count`) | Open trusts the header's block count over a longer file (both native regions); the DAX payload load completes a committed growth or undoes an uncommitted one. Design: `docs/shisoft/2026-11-18-dax-live-growth.md`. |
| File-backed linear memory | `tm/linear_region.rs` | `remap_len` on the raw file; no region metadata. |

---

## 4.4 Backend selection

Selection happens at two levels.

**Compile time (Cargo features, `crates/wasmtime/Cargo.toml`).**

- `transaction-storage-optane` enables `OptanePmem`.
- `transaction-storage-cxl` enables `CxlPmem` and `PersistenceMode::RequireCxlPmem`.
- Both may be enabled. FileBacked and Volatile are always available.

**Run time (public API).** The embedder chooses a variant of
`TransactionStorageConfig` (`transaction/components.rs`):

```rust
pub enum TransactionStorageConfig {
    Volatile,
    FileBacked { memory_path: PathBuf, log_path: PathBuf, mode: TransactionStorageMode },
    OptanePmem { memory_path: PathBuf, log_path: PathBuf, mode: TransactionStorageMode },
    CxlPmem    { memory_path: PathBuf, log_path: PathBuf, mode: TransactionStorageMode },
}
pub enum TransactionStorageMode { Create { log_blocks: u32 }, Open }
```

`persistent_parts()` (`components.rs`) maps it to the private
`PersistentStorageBackend`. If the feature is missing, `validate_available`
fails; there is no silent substitution (test
`native_storage_features_fail_explicitly_without_substitution`,
`components/tests.rs`).

Inside the store, the backend chooses the internal `TransactionConfig`
(`store.rs`):

- FileBacked → `TransactionConfig::with_file_backed_tmemory_path` /
  `_existing_path`.
- Optane, CXL → `TransactionConfig::with_dax_pmem_fsdax_path` /
  `with_dax_pmem_existing_fsdax_path`.

The log itself is created by `TxDurableLog::create_persistent_for_execution`
(`transaction/persist.rs`). FileBacked builds a
`FileBackedMemoryBlockRegion`. Native policies build
`DaxPmemBlockRegion::create_persistent_log_for_execution` (`br.rs`) and
tag the cleanup identity `DaxPmem` (Optane) or `CxlPmem` (CXL)
(`persist.rs`).

**Dispatch.** `TxDurableLog` holds its backend as
`Box<dyn TxDurableLogBackend>` (`TxDurableLog::with_backend`): volatile
(`InMemoryTxDurableLog`), one file-backed or DAX region
(`DurableRegionLog<FileBackedMemoryBlockRegion>`,
`DurableRegionLog<DaxPmemBlockRegion>`), or a region set
(`MultiRegionDurableLogBackend<_>`, also used for a retained cohort adopted
by `from_pending_native_regions`). The sink's `publication_backend` returns
the bound region as `&mut dyn TxDurableLogBackend`. Below the trait the calls
are static (`DurableRegionLog<R>` is generic). The medium is chosen per Store
at run time, so the state is not generic over it. A closed enum over these
five backends was measured on Selene and not adopted: it does not reduce
retired indirect branches (each `match` is a jump table) and its release A/B
is up to 6.1% slower on Zero offset reads that make no backend call (M00
0.1.2). Per Zero transaction the box costs about 66 backend method calls per
offset write commit (43 on the object table), 3 per offset read-only
transaction and none per read.

Two more trait objects sit beside the box (M00 0.1.2). The readers outside
the log's lock hold their bytes as `Arc<dyn MappedRegionSource>`; the source
is chosen per record at run time (`FileBackedMapping` for one file or DAX
region, `CompositeMappedRegionSource` for a region set, `RecordBytesSource`
for a retained view), so it stays a trait object: removing the vtable from
the per-read identity check (`ObjectHeap::record_matches_mapped_source`)
saves at most 0.2% of a table read's instructions and none of an offset
read's. `TxDurableLog` caches its offset direct reader in a typed slot,
`Mutex<Option<DirectUserAddressSpace>>` (the type is compiled in every
build). It replaced a `Box<dyn ErasedReaderCache>` slot downcast once per
direct-mutator segment (2026-11-24; the 2026-11-23 measurement of a typed
slot is in `docs/shisoft/2026-11-23-dispatch-leftovers.md`).

### Internal `TransactionConfig` constructors (`transaction/config.rs`)

These are `pub(crate)`. They configure transactional linear memory, not the log.

| Constructor | Backend | Persistence mode |
|---|---|---|
| `default()` | `VMemory` | `ResearchPretendDaxPmem` (unused) |
| `with_tmemory_backend(DaxPmem)` | `DaxPmem` + `ResearchTemp` | `ResearchPretendDaxPmem` |
| `with_file_backed_tmemory_temp()` | `FileBackedMemory` temp file | n/a |
| `with_dax_pmem_fsdax_path(path)` | `DaxPmem` + `FsDaxPath` | `RequireDaxPmem` |
| `with_dax_pmem_existing_fsdax_path(path)` | `DaxPmem` + `ExistingFsDaxPath` | `RequireDaxPmem` |
| `with_file_backed_tmemory_path(path)` / `_existing_path` | `FileBackedMemory` | n/a |
| `with_dax_pmem_fsdax_regions(regions)` / `_existing_` | multi-region DAX, fixed address windows | `RequireDaxPmem` |
| `with_file_backed_tmemory_regions(regions)` / `_existing_` | multi-region file | n/a |

`set_dax_pmem_backing` derives the mode: only `ResearchTemp` is
research mode; every path-backed DAX backing is `RequireDaxPmem`.
`DaxPmemMemory::new_with_execution_owner` (`vm/memory/tmemory.rs`)
rejects any other mode/backing pair. Multi-region configurations take a
`TMemoryRegionConfig` (`config.rs`: path, address base, reserved length)
and are validated through `RegionSetDescriptor` (`tm/region.rs`). A region
set takes appends in its selected region, region 0 in every production
constructor (tests move it with `select_region_for_test`); there is no
per-thread or NUMA placement. The two-region recovery figure of
`docs/shisoft/2026-06-22-dax-object-only-recovery-performance-report.md`
(6.956 s, 8 workers per region) was measured with NUMA-pinned recovery
workers, removed in `63841d5063`; the last tree with them is
`63841d5063~1`.

### Backend comparison

| | Volatile | FileBacked | DAX research | DAX fsdax (internal) | OptanePmem | CxlPmem |
|---|---|---|---|---|---|---|
| Public selection | `Volatile` | `FileBacked`, or `Store::create/open_transaction_storage` | internal / tests | internal / tests | `OptanePmem` | `CxlPmem` |
| Feature | — | — | — | — | `transaction-storage-optane` | `transaction-storage-cxl` |
| OS / arch | any | Unix mmap | any (temp file) | Linux, x86_64 | Linux, x86_64 | Linux, x86_64 |
| Log type | `InMemoryTxDurableLog` | `FileBackedMemoryBlockRegion` | `DaxPmemBlockRegion` | `DaxPmemBlockRegion` | `DaxPmemBlockRegion` | `DaxPmemBlockRegion` |
| Mapping | anon | `MAP_SHARED` | `MAP_SHARED` temp | `MAP_SHARED_VALIDATE\|MAP_SYNC` | same | same |
| `flush` / `fence` | — | `msync` / `fdatasync` | no-op / no-op | CLWB dirty and in-flight lines / SFENCE | same | same |
| Media check | — | regular file, no symlink | none | DAX inode attribute | + NFIT topology, Intel vendor | + CXL region, memory-controller domain |
| Recovery identity in manifest | — | empty | — | — | empty | namespace UUID + per-device serial and shutdown count |
| Manifest tag | — | 0 | — | — | 1 | 2 |
| Transactional linear memory | yes (`VMemory`) | yes (raw file) | yes | yes | **rejected** | **rejected** |
| Restart recovery | no | yes | no power-loss claim | yes | yes | yes |

The rejection of linear memory for native backends is in
`CheckedModule::with_storage_backend` (`transaction/reopen.rs`): "native
persistent object storage does not support transactional linear memory".
Under FileBacked, transactional linear memory persists: `memory_path` is the
raw byte file (`with_file_backed_tmemory_path` on create, `_existing_path` on
open), and `Store::open_transaction_storage` reconciles it with the log, rolling
back the undo images of a commit that did not complete and restoring the
committed size (`TMemory::reconcile_capture_rollbacks`, `store.rs`). The public
`TransactionStorageConfig::FileBacked` doc says the same.

---

## 4.5 Addressing component

### Purpose

The addressing mode decides what a persistent reference word contains and how a
read finds the object's bytes. A build selects one mode at compile time (the
Cargo feature). Inside the runtime the mode is a type parameter.

```rust
// transaction/components.rs
pub enum TransactionAddressingMode {
    ObjectTable,       // stable names resolved through the object table
    PersistentOffset,  // physical offsets + separate identity metadata
}
```

`TransactionBuildComponents::compiled()` (`components.rs`) reports
`PersistentOffset` exactly when `transaction-address-offset` is enabled.
`validate()` rejects a request for the other mode. The feature also
enables `wasmtime-environ` and `wasmtime-cranelift` support for the 64-bit
reference ABI (`Cargo.toml`).

### Generic structure: the `Addressing` trait

`transaction/addressing.rs` models the mode as a type:

```rust
pub(crate) trait Addressing: 'static + Sized + Send + Sync + Debug {
    const KIND: TransactionAddressingMode;
    const MUTABLE_HOMES: bool;         // records may be overwritten in place (true for both modes);
                                       // read by the compatibility matrix for Undo/Redo (rule 2)
    const OUT_OF_PLACE_HISTORY_IN_RECORDS: bool; // an out-of-place version keeps the old one as a
                                       // superseded record snapshots read (offset; equals GC_CHAIN_MEMBERS)
    const ROOT_SLOT_BYTES: usize;      // 8 table, 16 offset

    type Components: TransactionComponents<Addressing = Self>;
                                       // the bundle the hooks run in: BuildComponents<Self>
                                       // (M00 0.1.1); every hook takes
                                       // TransactionStateG<Self::Components>. The bundle
                                       // bounds its mode by MutatorAddressing, which generic
                                       // state code (state/mutator.rs) calls
    type Ref: RefWord;                 // the mode's reference word (below): TableRef (table),
                                       // OffsetRef (offset); every reference hook takes it
    type Mutator;                      // per-Store mutator state (offset: direct mutator)
    type StateExt;                     // extra fields of TransactionStateG<K>
    type Commit: CommitStaging<Addressing = Self> + VisibilityCommitStaging;
                                       // the commit pipeline (below): NoCommitStaging<Self>
                                       // (table), DirectCommitStaging (offset)
    type Recovery: RecoveryStaging<Addressing = Self>;
                                       // scan-recovery staging (below): NoRecoveryStaging<Self>
                                       // (table), DirectRecoveryStaging (offset)
    type Gc: GcRecordFormat;           // the durable GC record format (below):
                                       // ObjectTableGcFormat, or the offsets' format of
                                       // this build (SelectedOffsetGcFormat)
    type MovingEpoch: GcMovingEpoch;   // the GC moving epoch (below): ! (none),
                                       // or OffsetMovingEpoch with transaction-gc-offset-moving
}
// The reference word: one #[repr(transparent)] newtype per mode over its
// reference ABI word. Generated code, Cranelift and wasmtime_environ keep the
// machine word (TransactionRefBits); the runtime converts at the hook call.
pub(crate) trait RefWord: Copy + Eq + Debug + Send + Sync + 'static {
    type Bits: Copy + Eq + Debug;      // u32 table, u64 offset
    const NAMES_PERSISTENT: bool;      // a word can name a persistent object by
                                       // location (RefClass::Persistent): offsets only
    const TAGS_EXTERN_BRIDGE: bool;    // a Store extern bridge has a word of its own
                                       // (RefClass::Extern): offsets only
    fn from_bits(bits: Self::Bits) -> Self;
    fn bits(self) -> Self::Bits;
}
pub(crate) struct TableRef(u32);       // addressing.rs: neither fact
pub(crate) struct OffsetRef(u64);      // offset.rs: a DirectRef word, both facts
pub(crate) type SelectedRef = <SelectedAddressing as Addressing>::Ref;
const _: () = assert_reference_abi::<SelectedAddressing>(); // Ref::Bits == TransactionRefBits
// The durable GC record format (`T/addressing/gc_format.rs`): a provided type
// of the mode. The GC reads the selected one, `SelectedGcFormat =
// <SelectedAddressing as Addressing>::Gc`. Every format type is compiled into
// every build; a const assert checks that no two share a magic or digest domain.
pub(crate) trait GcRecordFormat: 'static {
    const GC_SEAL_MAGIC: &'static [u8; 8]; // durable format bytes, per format
    const GC_CARRIER_MAGIC: &'static [u8; 8];
    const GC_CLOSURE_TAG: &'static [u8];
    const CONTROL_CLASS_COUNT: usize;   // 7 table, 12 offset
    const GC_WITNESSES_SURVIVORS: bool; // the seal can certify a survivor where it lies (GCIP1): both modes
    const GC_COPIES_SURVIVORS: bool;    // compacting cycles copy survivors (GCRL2): object table only
    const GC_CHAIN_MEMBERS: bool;       // the seal carries physical version-chain members: offsets only
    const GC_MOVING_EPOCH: bool;        // offsets with transaction-gc-offset-moving only
    fn validate_survivor_witness(record: &GcObjectRecordRef) -> Result<()>;
                                        // GCIP1 framing; default Ok (table); both offset
                                        // formats: one region, a PersistentDirectRef
}
pub(crate) struct ObjectTableGcFormat;   // GCSL0004 / GCCR0004 / closure v4
pub(crate) struct OffsetGcFormat;        // GCSL0008 / GCCR0008 / closure v8-chain-members
pub(crate) struct OffsetMovingGcFormat;  // GCSL0009 / GCCR0009 / closure v9-normalized-members
pub(crate) type SelectedOffsetGcFormat = /* cfg_select! on transaction-gc-offset-moving */;
// PersistentOffset: type Gc = SelectedOffsetGcFormat; offsets relocate objects
//                   exactly when it has the moving epoch (GC_MOVING_EPOCH);
//                   type MovingEpoch = SelectedOffsetMovingEpoch (one cfg_select!
//                   in T/moving_epoch.rs: OffsetMovingEpoch or !)
// The GC moving epoch (`T/moving_epoch.rs`). Shared GC code reaches the
// epoch's control records and its capture moves only through these types;
// `!` (no epoch: object table, offsets without the feature) has records
// with no value (`NoMovingControl`, an empty enum) and a capture with no
// moves (`NoCaptureMoves`, zero-sized), so its code is the non-moving path.
// The records stay an empty enum rather than `!`: their values reach the
// shared codec's moving arms, where rustc reports a use of a `!` expression
// as unreachable code (ten `unreachable_code` warnings per non-moving build).
pub(crate) trait GcMovingEpoch {
    type Control: MovingControlRecords;  // wire classes 7..=10; codec hooks used by
                                         // persist/gc_control.rs and gc_control/ranged.rs
    type CaptureMoves: CaptureMoves;     // control initialization -> capture -> finalization
}
// A hook group is a provided type (an associated type naming another
// trait's impl) where a mode can take a shared implementation: commit and
// recovery staging, with `NoCommitStaging<A>` and `NoRecoveryStaging<A>` for a
// mode that stages nothing. The staging traits name their mode as an
// associated type (`type Addressing`), not a trait parameter: with a
// parameter, `SelectedCommitStaging::prepare_commit(state, ..)` cannot pick
// the impl (E0283), because the state it takes is a projection.
pub(crate) trait CommitStaging: 'static {   // T/addressing/commit_staging.rs
    type Addressing: Addressing;
    type Prepared; type Admission; type Targets; type PublicationPlan;
    // prepare_commit, acquire_commit_admission, validate_pending_commit,
    // validate_commit, retain_quarantined_admission, relocation_targets,
    // publish_relocated (closure over the mode's TransactionStateG),
    // prepare_publication_plan, publish_object_publications,
    // settle_publication, after_commit_lp, finish_outcome, abort_outcome,
    // preserve_commit_stack_roots; every state argument is
    // TransactionStateG<<Self::Addressing as Addressing>::Components>
}
pub(crate) struct NoCommitStaging<A>(PhantomData<fn() -> A>); // () types, no-op hooks,
                                       // the ordinary stream publication; no relocation
                                       // targets, so its publish_relocated is unreachable
                                       // and refuses (bail!)
pub(crate) trait RecoveryStaging: 'static { // T/addressing/recovery_staging.rs
    type Addressing: Addressing;
    type Install: Send;
    // prepare_recovered_install, install_recovered_staging
}
pub(crate) struct NoRecoveryStaging<A>(PhantomData<fn() -> A>);
// Otherwise the hooks stay sub-traits that every mode implements, split by
// owner (statically dispatched):
pub(crate) trait ReferenceAddressing: Addressing {
    // every word argument and result is Self::Ref.
    // the word: classify_ref, is_persistent_ref, names_no_object,
    // encode_volatile, encode_extern, extern_bridge_handle,
    // detached_volatile_handle, decode_root_slot (a durable root slot,
    // ROOT_SLOT_BYTES wide); against state: cached_identity,
    // persistent_reference_for_object, object_id_for_ref, live_ref_value.
    // Provided: is_persistent_ref and names_no_object (they read the word's
    // facts first); cached_identity, persistent_reference_for_object and
    // live_ref_value for a word without NAMES_PERSISTENT (a const assertion
    // fails the build for a word with it)
}
pub(crate) trait ExternAddressing: Addressing {
    const EXCEPTION_PAYLOAD_CONVERTS: bool; // false table, true offset (below)
    // every hook takes the Store: extern_ref_value, extern_raw_for_identity,
    // refresh_extern_bindings, prune_extern_roots, extern_native_raw,
    // register_durable_extern, exception_payload_word, exception_payload_ref;
    // word arguments and results are Self::Ref
}
pub(crate) trait MutatorAddressing: Addressing {
    // set_mutator_enabled, suppress_mutator, suspend/resume/retain segment,
    // invalidate / reset / bump workspace, read backoff,
    // and two #[cfg(test)] hooks (4.10 step 1)
    //   (take/restore_read_backoff carry ReadBackoffOf<Self::Components>:
    //   the visibility's flag type, M01 1.5)
}
// Implemented only by the selected mode: its bodies run that build's state
// read paths (`addressing/offset.rs`; the object table's in
// `state/table_mutator.rs`, module `object_access`, declared for table builds).
// Implementing it for both modes would compile the unselected mode's read
// paths (the table record cache, or every offset chain module) into every
// build, so it stays selected-only.
pub(crate) trait ObjectAccessAddressing: Addressing {
    // the word each hook reads or writes through is Self::Ref.
    // prepare_write_source (offsets: copy the visible source into the write
    //   workspace; object table: nothing), read_field -> ObjectFieldRead
    //   { Abi | Value }, read_array_len, copy_array_range,
    // read_cached_object (the object table's bounded record cache ahead of the
    //   canonical read in read_object_request; offsets: None)
}
pub(crate) trait HomeAddressing: Addressing {
    type Key: HomeKey;                 // version-store key: ObjectId (table),
                                       // DirectHomeKey, the home record's location (offset)
    // writes_home_in_place (which committed writes overwrite a home),
    // validate_home_frame (the mode's own check of a home overwrite),
    // finalize_home_updates
}
// The checklist of a compiled mode, as one bound (no hooks, no code).
// `VisibilityAddressing` is `MvccExternAddressing` in MVCC builds and an
// empty, blanket-implemented trait otherwise; likewise
// `VisibilityCommitStaging` (`MvccCommitStaging`), which the
// `Addressing::Commit` bound requires of the staging.
#[diagnostic::on_unimplemented(message = "`{Self}` is not a complete addressing mode", ...)]
pub(crate) trait CompleteAddressing: Addressing + ReferenceAddressing
    + ExternAddressing + MutatorAddressing + HomeAddressing
    + VisibilityAddressing {}
impl<A: /* the same bounds */> CompleteAddressing for A {}
pub(crate) const fn assert_complete_addressing<A: CompleteAddressing>() {}
pub(crate) const fn assert_selected_addressing<A: CompleteAddressing + ObjectAccessAddressing>() {}
const _: () = assert_complete_addressing::<ObjectTableAddressing>(); // offset.rs: ::<PersistentOffset>
const _: () = assert_selected_addressing::<SelectedAddressing>();
// Shared, generic over the facts above (no cfg, no mode branch):
pub(crate) const fn survivor_proof<A: Addressing>(r: TransactionGcReclamation) -> SurvivorProof;
//   Witness if A::Gc's GC_WITNESSES_SURVIVORS && (!GC_COPIES_SURVIVORS || r == NonMoving), else Copy
// transaction-mvcc only (addressing/mvcc.rs, one gated module):
pub(crate) trait MvccCommitStaging: CommitStaging {
    // publishes_native_graph, committed_targets,
    // rewrite_committed_table_value, quarantined_owner,
    // stage_native_commit_history (no-ops for NoCommitStaging<A>)
}
pub(crate) trait MvccExternAddressing: ExternAddressing {
    // extern_durable_identity_for_native, extern_native_for_durable_identity
    // (their Store functions are MVCC-only, store/direct_extern_roots.rs)
}
pub(crate) struct ObjectTableAddressing;  // stable ObjectId names; Ref = TableRef,
                                          // Commit = NoCommitStaging<Self>,
                                          // Recovery = NoRecoveryStaging<Self>
pub(crate) struct PersistentOffset;       // DirectRef words; Ref = OffsetRef,
                                          // Commit = DirectCommitStaging,
                                          // Recovery = DirectRecoveryStaging (offset.rs)
pub(crate) type SelectedAddressing = /* by Cargo feature */;
pub(crate) type SelectedCommitStaging = <SelectedAddressing as Addressing>::Commit;
pub(crate) type SelectedRecoveryStaging = <SelectedAddressing as Addressing>::Recovery;
pub(crate) type SelectedHomeKey = <SelectedAddressing as HomeAddressing>::Key;
pub(crate) type TransactionState = TransactionStateG<SelectedComponents>; // state.rs
```

These go through `A::...`:
- the commit path and publication (`A::Commit`, through
  `SelectedCommitStaging`), the recovery install (`A::Recovery`, through
  `SelectedRecoveryStaging`), reference classification and the GC format
  bytes;
- the GC record format (`A::Gc`, through `SelectedGcFormat`): the control
  records' identifiers and envelope size (`persist/gc_control.rs`) and the
  survivor-proof, chain-member and moving-epoch facts in the items below;
- the collector contract (`collector.rs` reads `KIND` of `SelectedAddressing`
  and `GC_MOVING_EPOCH` and `GC_COPIES_SURVIVORS` of its format, and derives
  `MOVING`, `MOVING_EPOCH` and the manifest code from them, `manifest_code`;
  the mode's former `RELOCATION` fact, read only there, was removed on
  2026-11-22: offsets relocate exactly when their format has the moving epoch,
  and the object table's relocation never changed a manifest code);
- the compatibility matrix (`MUTABLE_HOMES`, rule 2; `GC_WITNESSES_SURVIVORS`
  and `GC_MOVING_EPOCH`, rule 5), through the `TransactionAddressingMode`
  mirrors;
- the survivor proofs of a GC cycle (`survivor_proof`): the control capture
  (`state/control_capture.rs`), the mixed cleaner (`MixedChunkCleaner::for_reclamation`),
  the certificate kinds (`GcCopyCertificate::validate`, GCRL2 only where
  `GC_COPIES_SURVIVORS`, GCIP1 only where `GC_WITNESSES_SURVIVORS`), the standalone
  relocation publisher and its recovery readers (copies only), and the seal's
  chain-member class (`GC_CHAIN_MEMBERS`);
- step 7 (`OUT_OF_PLACE_HISTORY_IN_RECORDS`, through the derived
  `components::derived::IMMUTABLE_VERSION_RECORDS`, in
  `RECLAIM_NEEDS_QUIESCENCE`);
- the native exception payload conversion (`ExternAddressing::EXCEPTION_PAYLOAD_CONVERTS`,
  the two `exception_payload_*` hooks); codegen reads the mirror
  `wasmtime_environ::TransactionAddressing::exception_payload_converts`, and
  a const assertion in `addressing.rs` ties both to `KIND`;
- the derived in-place facts of `transaction/components/derived.rs`
  (`HOMES_NEED_IN_PLACE_LOG`, `IN_PLACE_COMPACTION` from `GC_COPIES_SURVIVORS`,
  `CONTROL_CAPTURE_RUNS` from `GC_CONTROL_CAPTURE` and `GC_CHAIN_MEMBERS`,
  `GC_CERTIFIES_PAYLOAD`, `IMMUTABLE_VERSION_RECORDS`, `MOVE_NEEDS_DRAINED_HOMES`),
  each pinned to a feature expression; for Zero each is false or unchanged;
- the version store's key (`HomeAddressing::Key`, M06 6.2);
- the object builtins of `vm/libcalls.rs` (`struct.get/set`, `array.get/set/
  fill/copy/len/init_*`) through `ObjectAccessAddressing`, and volatile
  handles through `encode_volatile`;
- the whole-dead step of a paged cycle (`GC_CHAIN_MEMBERS`: chain-member modes
  end it in the control capture) and explicit object compaction
  (`GC_COPIES_SURVIVORS`), both in `state.rs`.

Not everything mode-specific does yet: shared state code still has
`cfg(feature = "transaction-address-offset")` gates and `SELECTED_IS_OFFSET`
branches (below).

The durable format bytes are pinned by golden tests in both builds.

### Who owns each member

`Addressing` is documented as what a persistent reference word denotes and
how a read resolves it; in practice it also carries everything else that
differs between a table and an offset build. The table says, for each
member of the interface (`addressing.rs` and its submodules
`commit_staging.rs`, `recovery_staging.rs`, `gc_format.rs` and `mvcc.rs`),
whether it is about the word itself or belongs to a neighbouring protocol
that the mode only parameterises, and where it lives. A third mode
implements every row; the owner column says where to look for the contract,
and which consumer calls the member. Source: the addressing interface study
(`docs/shisoft/2026-11-21-addressing-interface-study/README.md`, 1.3 and
1.4), re-homed as decided by its design review (branch
`refactor/addressing-rehome-2026-11-21`).

The rule: a hook group became a provided type only where a mode can take a
shared implementation (commit and recovery staging: the object table names
`NoCommitStaging<Self>` and `NoRecoveryStaging<Self>` and writes none of
those hooks); otherwise it stays a sub-trait on the mode, split by owner
(the Store's extern bridge, in-place homes).

| Owner | Members | Count | Consumers | Where it lives |
| --- | --- | --- | --- | --- |
| **Addressing proper: facts about the word** | `KIND`, `MUTABLE_HOMES`, `OUT_OF_PLACE_HISTORY_IN_RECORDS`, `ROOT_SLOT_BYTES`; the word's own facts `NAMES_PERSISTENT`, `TAGS_EXTERN_BRIDGE` | 4 consts, 2 on the word | `components.rs` mirrors, compatibility matrix, recovery root decoding; the provided reference and extern hooks, `mvcc/domains.rs` | `Addressing`; `RefWord` |
| **Addressing proper: the word** | type `Ref` (`RefWord`: type `Bits`, `from_bits`, `bits`): `TableRef(u32)`, `OffsetRef(u64)`, `#[repr(transparent)]` | 1 type (1 type, 2 fns on the word) | every reference hook's argument and result; shared code converts its ABI word (`wasmtime_environ::TransactionRefBits`) at the call through `SelectedRef` | `Addressing::Ref` |
| **Addressing proper: stateless codec** | `classify_ref`, `is_persistent_ref`, `names_no_object`, `encode_volatile`, `encode_extern`, `extern_bridge_handle`, `detached_volatile_handle`, `decode_root_slot` | 8 fns | `vm/libcalls.rs`, recovery (`vm/memory/tmemory/recovery.rs`, `recovery/nonobject_metadata/validation.rs`) | `ReferenceAddressing` |
| **Addressing proper: resolving a word against state** | `cached_identity`, `persistent_reference_for_object`, `object_id_for_ref`, `live_ref_value` | 4 fns | `vm/libcalls.rs`, `state.rs`, `promotion.rs` | `ReferenceAddressing`; all but `object_id_for_ref` provided for a word without `NAMES_PERSISTENT` |
| **Addressing proper: reads and writes through a word** | all of `ObjectAccessAddressing` (selected mode only) | 5 fns | object builtins in `vm/libcalls.rs` | `ObjectAccessAddressing` |
| **Per-mode state** | types `Components`, `Mutator`, `StateExt` | 3 types | `TransactionStateG<K>` (M00 0.1.1) | `Addressing` |
| **Mutator** | `MutatorAddressing` (two of its hooks serve `Visibility::ReadBackoff`) | 12 fns | `state/mutator.rs` | `MutatorAddressing` |
| **Commit pipeline: the mode's staging** | the 14 hooks and the types `Prepared`, `Admission`, `Targets`, `PublicationPlan` of `CommitStaging`; in MVCC builds the 5 hooks of `MvccCommitStaging` (`publishes_native_graph`, `committed_targets`, `rewrite_committed_table_value`, `quarantined_owner`, `stage_native_commit_history`) | 19 fns, 4 types | every commit: `vm/libcalls.rs`, `vm/libcalls/single_version_commit.rs`, `vm/libcalls/mvcc_commit.rs`, `state.rs` publish path, `state/mvcc_commit.rs` | provided type `type Commit: CommitStaging<Addressing = Self> + VisibilityCommitStaging`: `NoCommitStaging<Self>` (object table), `DirectCommitStaging` (offsets, `offset.rs`; MVCC hooks in `mvcc.rs`) |
| **Store extern bridge and exception payloads** | the 8 hooks that take `&mut StoreOpaque`, and `EXCEPTION_PAYLOAD_CONVERTS`; in MVCC builds `extern_durable_identity_for_native`, `extern_native_for_durable_identity` | 10 fns, 1 const | `vm/libcalls.rs`, `vm/libcalls/mvcc_commit.rs`, `store.rs`, `store/gc.rs` | sub-traits `ExternAddressing` and `MvccExternAddressing` (both modes write every hook; the object table bails from `extern_ref_value` and `extern_native_raw`, which read a bridge word its `TableRef` cannot tag) |
| **GC durable record format** | type `Gc` (`GcRecordFormat`: `GC_SEAL_MAGIC`, `GC_CARRIER_MAGIC`, `GC_CLOSURE_TAG`, `CONTROL_CLASS_COUNT`, `GC_WITNESSES_SURVIVORS`, `GC_COPIES_SURVIVORS`, `GC_CHAIN_MEMBERS`, `GC_MOVING_EPOCH`, `validate_survivor_witness`); type `MovingEpoch` | 2 types (8 consts and 1 fn on the format) | `persist/gc_control.rs`, `persist/gc_copy/`, `collector.rs`, `components/derived.rs`, `state/control_capture*.rs`, `direct_gc.rs` | provided types `type Gc: GcRecordFormat`, `type MovingEpoch: GcMovingEpoch` |
| **In-place homes** | `writes_home_in_place`, `validate_home_frame`, `finalize_home_updates`; type `Key` | 3 fns, 1 type | version store (M06), commit paths under Undo/Redo | sub-trait `HomeAddressing` |
| **Recovery staging** | `prepare_recovered_install`, `install_recovered_staging`; type `Install` | 2 fns, 1 type | `store.rs` (open, recovery) | provided type `type Recovery: RecoveryStaging<Addressing = Self>`: `NoRecoveryStaging<Self>` (object table), `DirectRecoveryStaging` (offsets, `offset.rs`) |

Each step of the re-homing was checked against its base by a per-function
disassembly comparison of the release (CGU 16) Zero builds (the
offset-read-cost harness for table and offset, with and without MVCC, and
the CLI in both modes) and by the `.cwasm` of the transactional test modules
(branch evidence). The table builds' machine code is unchanged. Moving
`validate_survivor_witness` to the GC format moved the offsets' witness
check out of the offset module's codegen unit, which regrouped two cold
functions of the offset+MVCC harness and the offset CLI
(`GcCopyContext::note_committed`, `RangedCarrierScanCursor::new`: register
assignment and store order only); the Selene A/B on Zero measured it. The
object table wrote 39 hook bodies instead of 60 after the re-homing, and one
`= ()` associated type (`StateExt`) instead of six; with the reference word
(below) it writes 34.

### Reference words

Each mode has its own reference word, `Addressing::Ref: RefWord`:
`TableRef(u32)` for the object table and `OffsetRef(u64)` for offsets
(`addressing.rs`, `addressing/offset.rs`), both `#[repr(transparent)]`
newtypes with `Copy + Eq + Debug`. Every reference hook of
`ReferenceAddressing`, `ExternAddressing` and `ObjectAccessAddressing`
takes and returns `Self::Ref`, so a word of one mode cannot reach a hook of
the other. Before, the hooks took raw words (`u64`, or the cfg alias
`TransactionRefBits`), and the object table, compiled into offset builds
too, received 64-bit words there and narrowed them.

The newtype stays inside the runtime. Generated code, Cranelift,
`wasmtime_environ`, the libcall ABI and the `.cwasm` files keep the machine
word `TransactionRefBits`; shared code converts at the hook call
(`SelectedRef::from_bits(raw)`, `word.bits()`), and
`assert_reference_abi::<SelectedAddressing>()` pins the selected word's
`Bits` to `TransactionRefBits`.

The word carries two facts, `NAMES_PERSISTENT` (a word can name a
persistent object by its location) and `TAGS_EXTERN_BRIDGE` (a Store extern
bridge handle has a word of its own). `TableRef` has neither, `OffsetRef`
both. They replace the object table's stubs for these offset-only concepts:
- the inline resolution hooks about persistent words (`cached_identity`,
  `persistent_reference_for_object`, `live_ref_value`) are provided by
  `ReferenceAddressing` for a word without `NAMES_PERSISTENT`. Each provided
  body holds a `const` assertion on the fact: a mode whose word names
  persistent objects and leaves the hook out fails the build where the hook
  is called (checked by removing the offsets' `cached_identity`;
  `cargo check` does not evaluate the assertion, `cargo build` does);
- `is_persistent_ref` and `names_no_object` read the facts before decoding,
  so the object table's `false` and `true` overrides are gone;
- `TableRef` is 32 bits wide, so the object table's narrowing conversions
  are gone (`classify_ref`'s "object handle does not fit u32" error, the
  `u32::try_from` in `object_id_for_ref`, `detached_volatile_handle`,
  `extern_bridge_handle` and `exception_payload_word`).

Three stubs stay: the object table's bailing `decode_root_slot`,
`extern_ref_value` and `extern_native_raw`. They are out of line, so offset
builds compile them as well. Making them provided hooks too (with the same
`const` assertions) removed them from offset builds; the offset machine code
then differed in two cold functions only, but `.rodata` was 128 bytes
shorter and every later function moved, and the Selene A/B measured the
warm offset reads 6-8% slower (offset+MVCC up to 8%). That variant is on
`experiment/ref-word-stub-defaults-2026-11-22`; with the three bodies kept,
every Zero case of the branch tip measured within 3% of the base (worst:
table `scalar_cast` +2.2%, offset cold +1.9%; Selene A/B, cold 3 x 20 and
warm 3 x 6 with an A/A control, branch evidence).

One assertion checks nothing in table builds and says so:
`TransactionExternalizedRefHostData::new` (`durable_ref.rs`) asserts that a
word cached without a root cell names no object, but `names_no_object` is
true for every `TableRef` (it cannot tell a bridge from an object handle).
Table builds rely on the caller instead (`transaction_textern_convert_tany`
roots every word that resolves to a known object), and a table word is an
identity name that no relocation rewrites.

The facts also replace five `transaction-address-offset` gate pairs:
`validate_transaction_snapshot_word` (`mvcc/domains.rs`) and four test
helpers or assertions (M00 0.2).

Codegen does not read the Cargo feature. `Tunables::transaction_addressing`
(`environ/src/tunables.rs`) carries the mode:
- `Config::validate` sets it from the build (`config.rs`);
- a serialized module records it;
- loading a module compiled for the other mode fails with "module was compiled
  for ... addressing (transaction reference ABI)"
  (`engine/serialization.rs`).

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

608 `transaction-address-offset` cfg sites remain in `crates/wasmtime` at
`9da5ed8d16`, 207 of them outside tests, most in that alias-typed state code
(attributes and `cfg!` sites, one multi-line attribute counted once, by the
interface audit's Appendix A script). That count is historical and uses the
audit's method; the current gate count (262 non-test lines on 2026-11-25) and
its method are in M00 0.2.

### Object table (default)

- A persistent reference is a stable `ObjectId`. The `ObjectTable`
  (`transaction/object_table.rs`) maps it to an `ObjectTableSlot`:
  kind, version, type layout, persistence flags and the current record
  handle.
- A read resolves the slot, then the record.
- Recovery rebuilds the table from recovered object winners
  (`ObjectIndexPersistencePolicy::RebuildOnRecovery`, `config.rs`).
  `PersistentIndex` exists only in test builds (`#[cfg(test)]` on the
  variant and on `set_object_index_persistence_policy`, since
  `cc0d82b6cb`), where the setter rejects it as not implemented; a
  non-test build has only `RebuildOnRecovery`.
- GC may move objects. Relocation updates the table, so references need no
  rewrite. All three collectors support moving in this mode
  (`collector.rs`).
- Undo and Redo logging run in this mode, and under offsets, with every
  visibility and policy (rule 2 of `transaction/components/compatibility.rs`;
  rule 7, which staged offsets by phase, is retired).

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
pub(crate) const MAX_DIRECT_GENERATION: u32 = (1 << 13) - 1;
pub(crate) const MAX_DIRECT_FILE_OFFSET: u64 = (1 << 51) - 4;
impl PersistentDirectRef { pub(crate) fn new(file_offset: u64, generation: u32) -> Result<Self>; }
impl DirectRef {
    pub(crate) fn decode(raw: u64) -> Result<Self>;          // low bits classified first
    pub(crate) fn as_raw(self) -> Result<u64>;
    pub(crate) fn decode_durable(raw: u64) -> Result<Self>;  // rejects Volatile/Extern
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
- An aborted direct publication (for example a commit cut after its object
  bodies and before its first log entry) stays registered across nonmoving
  checkpoints: an old member can still route an alias. The moving epoch's
  normalized checkpoint rewrites every alias, so it drops an aborted
  publication whose stream the selected bundle abandons; that bundle's
  retirement discharges the bodies. Pending, committed or undischarged
  uncovered publications still refuse the move.
- Chain publication admission (since `feat/zero-offset-gate-2026-11-28`,
  `docs/shisoft/2026-11-28-zero-offset-gate.md`): a commit that only appends
  versions to existing objects takes the gates of the objects it writes
  (`region_runtime/direct_object_gates.rs`, ascending order) under a shared
  hold of the region-wide direct-chain gate; a birth, a relocation of local
  handles or a root change holds the region-wide gate exclusively. Chain
  timestamps are reserved (single-version `DirectChain::reserve_timestamp`,
  MVCC coordinator reservations), unique, and restart at the durable floor
  on recovery. A record's word for an object its commit does not write names
  a decided member (`DirectAddressSpace::tail_before_pending`).
- An aborted *birth* (an uncommitted member with no predecessor and no
  successor) is not kept: the in-process abort forgets it from the registry
  and recovery drops it from the topology (rule B, M02 2.3.6), so the object
  can be promoted again as a new root.
- The allocator never hands out a span whose generation would not fit 13 bits
  (`br.rs`). Exhaustion permanently removes that span.
- A word is one alias of an object, not its name. Forward-chain publication
  appends a new record and never relocates a persistent word, so existing
  aliases stay valid. Single-version pglobals hold the guest's word. MVCC
  pglobal and ttable versions hold the object identity (snapshots are shared
  across Stores; `mvcc_snapshot_prepare_rejects_physical_object_words_before_history_install`),
  and each read names the newest committed record. Two reads of an unchanged
  root can therefore return different words. `tref.eq` compares identities
  (`transaction_ref_eq`), so Wasm cannot tell them apart
  (`native_wasm_cyclic_direct_graph_survives_updates_and_cold_recovery`).
- An MVCC pglobal read turns the identity its snapshot selected into a word
  in two steps (`direct_persistent_reference_for_object`): the object
  table's record source names the Store's current record of the object
  (possibly newer than the snapshot: every read through a word selects the
  snapshot's version from the chain member it names), then the word of that
  record comes from a frame the live segment authenticated at that record
  offset for that object (`cached_direct_reference_for_record`), or from a
  resolution that caches the frame. Since 2026-11-23 the read returns that
  word as it is (`Visibility::global_version_is_identity`); it used to
  resolve it back to an identity only to validate it and discard the result,
  166 instructions per read on Zero offset + MVCC. A word built from a
  stored version (single-version pglobals, staged volatile handles) is still
  resolved. The record lookup stays: a root hit must return the word the
  leased path would compute (`RootMatchesSlowPath`,
  `tests/transaction_gc_tla/offset_segment_retention`). Looking the identity
  up in the receiver frames instead would save about 230 more instructions,
  but would hand out whichever alias the segment met first, possibly a
  superseded record, which is then held across host calls and polls where
  only the snapshot and the alias's own source keep it alive; that argument
  is outside the model and was not adopted (design note 2026-11-23 in
  `docs/shisoft/2026-11-13-direct-offset-optimization-handoff.md`). Tests:
  `transaction/global_read_tests.rs`.
- A native exception payload field never holds an offset word. The commit's
  reference inventory (frame stack maps, host roots, workspaces) does not see
  into exception objects on the ordinary GC heap, so a word stored there would
  go stale at the next promoting commit or moving epoch. A payload field holds
  the reference's object-table name instead: the 32-bit transaction ref handle
  (or null, an i31 immediate, a Store extern bridge handle). That is exactly
  the object-table build's payload word, so `EXCEPTION_PAYLOAD_CONVERTS` is
  false there and its hooks are the identity. Offset codegen calls
  `transaction_exception_payload_word` per transactional `any`-hierarchy field
  at `throw` and `transaction_exception_payload_ref` per field in a `catch` /
  `catch_ref` landing pad (`func_environ/gc.rs`); the latter materialises the
  object's current word as MVCC pglobal reads do
  (`transaction_ref_handle_for_object_id_avoiding`). `throw_ref` passes the
  exception object unchanged. The handle, not the `ObjectId`, is the name
  because a transaction-local object gets a new `ObjectId` when its commit
  retains it, while finalization re-associates its handle; handles are never
  reused once retired. In every mode the `throw_ref` libcall marks the
  transaction-local objects a payload names as escaping, so a commit retains
  an object that only a held exception names
  (`preserve_exception_payload_objects`, `vm/libcalls.rs`). Design and
  measurements: `docs/shisoft/2026-11-20-offset-exception-payload-disclosure.md`;
  tests `transaction/exception_payload_tests.rs`.

Implications:

| Concern | Object table | Persistent offset |
|---|---|---|
| Read path | slot lookup, then record | direct mapped record; no table lookup for payload |
| Object metadata | table | table still kept for CC, visibility, identity, layout, inventory |
| Moving GC | `Compacting` (default): yes (copying, GCRL2 certificates); `NonMoving`: no, Zero's control capture witnesses survivors in place (GCIP1) | nonmoving by default (GCIP1 in-place witness); moving only with `transaction-gc-offset-moving` + a collector with `OFFSET_RELOCATION` (`RetainedGraph`, `ParallelSnapshot`; `PersistentCollector::MOVING_EPOCH`, `collector.rs`) |
| GC recovery format byte | 1 / 4 / 6 | 2 or 3 / 5 / 7 (`collector.rs`) |
| Logging schemes | Zero, Undo, Redo | Zero, Undo, Redo (in-place: one home record per object, with or without the moving epoch, design 2026-11-20, complete) |
| Snapshot history (MVCC) | Zero: RAM domains; Undo/Redo: domains and the home version store | Zero: superseded records (the forward chain); Undo/Redo: the home version store only, keyed by the home; a read checks the home's birth stamp before it asks the store |
| Generation width | 30 bits (log entry) | 13 bits (reference word) |
| Space | `Compacting`: old versions reclaimed by moving GC; `NonMoving`: a chunk holding a live record stays (chunks of only dead or superseded records retire) | nonmoving GC keeps any chunk holding a version of a live object |

The measured trade-off (offsets write about one third of the GC bytes, but end
2.56x more occupied after repeated updates) is in
`docs/shisoft/2026-11-14-nonmoving-offset-vs-moving-table-gc.md`. Integration
scope and restrictions are in
`docs/shisoft/2026-11-10-offset-addressing-integration.md`.

### In-place homes on offsets (Undo, Redo)

Design: `docs/shisoft/2026-11-20-inplace-offset-design.md`.

- **One home per object (D1).** Under Undo and Redo an existing persistent
  object is never published out of place, not even by a commit that
  promotes objects (`HomeAddressing::writes_home_in_place`). Its creation or
  promotion record is its home: a singleton version chain whose aux metadata
  keeps its birth stamp and whose forward cell stays null. Every committed
  write overwrites the record's object frame in place; each overwrite checks
  the singleton frame (`HomeAddressing::validate_home_frame`). Home images
  are encoded with direct words once the commit's publications have theirs
  (`HomeAddressing::finalize_home_updates`, single-version and MVCC commit
  drivers alike).
- **The version store is keyed by the home** (`DirectHomeKey`, the home's
  record offset; M06 6.2).
- **Reads.** The managed caches are off (`IMMUTABLE_VERSION_RECORDS` false); every read
  of a word takes the checked path, `read_selected_direct_request` in
  `transaction/state/direct_chain_read.rs`. It selects the record visible at
  the reader's snapshot (the home if born at or before it), then
  `read_in_place_home` asks the home version store where the build's facts
  say it may hold a version the home lacks (`HOME_OVERLAY`): an MVCC snapshot
  takes the store's version at the snapshot, else the home
  (`Visibility::read_home_version`); a single-version read that does not
  exclude a committer takes the store's validated current read
  (`VALIDATED_HOME_READS`); a lock-based Redo read takes an uninstalled image
  (`CURRENT_IN_STORE`). A home born after the snapshot is read from the RAM
  history only (`Visibility::read_object_history`: the volatile period before
  the first promotion), never from the store. Zero builds keep no store
  (`HOME_OVERLAY` false).
- **GC.** The offset control path with frame witnesses
  (`GC_CERTIFIES_PAYLOAD` false), no in-place compaction
  (`IN_PLACE_COMPACTION` false), and under Redo every image installed before
  a control seal (M03 3.4.7).
- **Moving epoch** (`transaction-gc-offset-moving`, phase 4). It copies
  every live home to a fresh location and rewrites every word, as for Zero
  offsets, and only with the home version store drained and every image
  body of this runtime retired; otherwise it is skipped after the completed
  cycle and tried again by the next (M03 3.4.7). Copies keep their record
  version; the moving seal's cut keeps recovery from replaying an image
  logged before the move into a moved home. Later commits overwrite the
  copies in place: the moving carriers certify each copy's frame, so reopen
  validation of the seal checks frames, not payloads (risk R8).
- **Counters** (`HomeStoreCounters`, in the benchmark reports' `in_place`
  block and `scripts/transaction_cc_bench_report.py`): `homes_written_in_place`,
  the epoch's `moving_epochs_skipped_*` by cause and
  `moving_bootstraps_deferred`, beside the store's own `preimage_*`,
  `installs*` and `redo_groups_retained*`. Zero builds keep no store and
  count none of them (`count_in_place` compiles out). Rule B's
  `aborted_births_forgotten` and `orphan_births_dropped` are the direct-chain
  registry's (`DirectChainCounters`, since 2026-11-23), counted in every
  scheme on offsets, Zero included, and reported in the same `in_place`
  totals (M06 6.7).

---

## 4.6 Public storage API on `Store`

All are behind `feature = "transaction"`.

```rust
// store.rs
pub fn create_transaction_storage(
    &mut self, module: &Module,
    memory_path: impl AsRef<Path>, log_path: impl AsRef<Path>,
    tx_log_blocks: u32,
) -> Result<()>;

// store.rs
pub fn open_transaction_storage(
    &mut self, module: &Module,
    memory_path: impl AsRef<Path>, log_path: impl AsRef<Path>,
) -> Result<()>;

// store.rs
pub fn configure_transaction_components(
    &mut self, module: &Module, config: &TransactionComponentConfig,
) -> Result<()>;
```

`create_transaction_storage` and `open_transaction_storage` always use the
FileBacked backend and the default collector. Use
`configure_transaction_components` with `TransactionComponentConfig::new(storage)`
(`components.rs`) to choose Optane, CXL or Volatile.

Preconditions (`ensure_transaction_storage_unconfigured`, `store.rs`):

- storage not already configured on this store or its region runtime;
- no instances created;
- no active transaction.

Create sequence (`store.rs`):

1. Check module, collector, logging scheme and backend
   (`CheckedModule::with_storage_backend`).
2. Validate the two paths are distinct regular paths, not symlinks.
3. `tx_log_blocks > 0`; neither file exists.
4. `preflight_path` on the log path.
5. Write `<log_path>.module` manifest: magic, backend tag, format byte
   (collector and logging bits), recovery identity, exact Wasm bytes; `fsync`
   file and parent directory (`reopen.rs`).
6. Create the region image and claim execution ownership.

Open sequence (`store.rs`):

1. Verify the manifest **before** touching the log: backend tag, logging
   scheme, collector, module bytes, recovery identity (`reopen.rs`).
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
  (`reopen.rs`); test `manifest_backend_mismatch_rejected_before_log_recovery`
  (`components/tests.rs`).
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
The medium reuses `DaxPmemBlockRegion` and its `DaxPmemMapping`; only the
media policy differs. The file-by-file checklist is 4.11; in outline:

1. A unit type implementing the private `PmemPolicy` trait in a new
   `storage/<name>.rs`: `AVAILABLE`, `preflight_path` (the path, or its
   immediate parent when the path does not exist yet; a missing parent is an
   error), `validate_mapping` (the actual opened FD) and `recovery_identity`
   (health or identity evidence, compared byte for byte on reopen; empty if
   the medium has none). Its feature gates the `mod` line, and a
   `Selected<Name>` alias names the type or `!`. Only a medium whose arm of
   `create_recovery_identity` (step 2) calls its policy has an identity:
   today only CXL's does. Optane's arm returns an empty identity without
   asking `OptanePmem::recovery_identity` (also empty, never called), so a
   new medium with evidence must route its arm to its policy.
2. A `PersistentStorageBackend` variant (`storage/mod.rs`) with a new
   `tag()` (never reuse a tag; the manifest stores it) and its arms in
   `validate_available`, `preflight_path`, `validate_mapping`,
   `create_recovery_identity` and `persistence_mode`, which dispatch to the
   alias.
3. A `PersistenceMode` variant (`br.rs`) and a flush kind in
   `PersistEngine::for_mode`, if the flush or fence differs.
4. A `TransactionStorageConfig` variant, mapped in `persistent_parts`.
5. The cleanup identity: map the backend to a `DurableLogCleanupBackend` in
   `from_native_pmem_backend` (`persist.rs`) and the persistence mode back to
   it in `persist/pending_recovery.rs`. Add a cleanup variant if reclaim
   authority must not cross media.
6. The Cargo feature in `crates/wasmtime/Cargo.toml` and its passthrough in
   the root `Cargo.toml`.
7. Extend `components/tests.rs` (feature-absent rejection, shared runtime
   retention, manifest mismatch) and add an ignored real-hardware test.

### Case B: a new mapping or region implementation

1. Implement `DurableMappedBytes` with the contracts in §4.1. `store_atomic_word`
   must be a single aligned 8-byte store; `flush` plus `fence` must make data
   durable; a failed flush must leave the range dirty. If `flush` skips
   clean lines and its write-back completes only at `fence`, it must not rely
   on a write-back another thread has not fenced (§4.1, write-back
   ownership).
2. Build a region on it that keeps the TRG5 image and rules (§4.2). The safest
   route is to reuse `DaxPmemBlockRegion` by wrapping the new mapping.
3. Otherwise implement `BlockRegionBackend`, `PersistentGcRegion` and
   `DurableRegionStorage`, one `impl` block each (4.1; provide the required
   members, and the defaults cover the sections the region does not have).
   The native regions' shared bodies are macros (`native_backend_shared_members!`,
   `native_persistent_gc_region!`, `native_region_shared_methods!` in `br.rs`;
   `native_region_storage!` in `persist.rs`). `native_region_storage!`
   forwards every `DurableRegionStorage` member to an inherent method of the
   same name, and also needs a `ControlReservationRegion` and
   `ControlRegionWriter` variant (`tm/block_region/control_reservation.rs`),
   a preparation binder and a `recover_*_region_snapshot` function.
   `DurableRegionLog<R>` then provides `TxDurableLogBackend` for free
   (`persist.rs`), and `TxDurableLog::with_backend` accepts it without a change
   to the log.
4. Reach it from the Store. Creating and reopening a single region is not
   generic: `TxDurableLog::create_persistent_for_execution`,
   `open_persistent_for_execution` and `open_persistent_transition_for_runtime`
   (`persist.rs`) name the two region types, and the reopen calls their
   concrete `recover_*_region_snapshot` functions and the free function
   `repair_object_homes` directly. The recovery members of the log traits
   (`recover_region_snapshot`, `with_recovered_region_snapshot`,
   `repair_object_homes`) serve the adopted retained cohort
   (`persist/pending_recovery.rs`), the test opener and the in-process
   snapshots of GC and recovery checks. A new region needs both: a branch in
   those constructors and the trait members (M02 2.4).
5. Pin the backing with `StorageBackingPin` and route every mutation through the
   native mutation guard so execution ownership is enforced.
6. Return the region's mapped source from
   `BlockRegionBackend::mapped_region_source` (the native regions return a
   `metadata_clone` of their `FileBackedMapping`, with a native backing
   identity and the forward-cell atomics). The default `None` is correct but
   slow: every caller that reads outside the region's lock
   (`BlockRegionBackendView::mapped_region_source`, the durable log's
   `cloned_mapped_region_source`, GC copy, direct moves, publication
   binding) then takes its locked fallback, and the GC reader
   (`MappedGcReadBackend::from_view`) refuses the region.

---

## 4.8 Tests and models

### Always-run tests (no hardware)

| Area | Test(s) | Location |
|---|---|---|
| Component selection | `requirements_reject_other_builds_without_silent_substitution`, `native_storage_features_fail_explicitly_without_substitution`, `shared_native_configuration_retains_backend_and_cohort_locks` | `transaction/components/tests.rs` |
| Native embedding (skip when the backend is unavailable) | `native_linear_module_rejected_before_storage_creation`, `native_ordinary_filesystem_rejection_leaves_setup_retryable`, `manifest_backend_mismatch_rejected_before_log_recovery` | `components/tests.rs` |
| CXL identity | `recovery_identity_binds_counter_device_and_namespace_not_sysfs_names`, `missing_or_untrustworthy_shutdown_health_is_not_clean` | `transaction/storage/cxl.rs` |
| Non-DAX rejection | `dax_pmem_fsdax_path_rejects_non_dax_storage` | `vm/memory/tmemory.rs` |
| Execution ownership | owner tests | `vm/memory/tmemory.rs`; `persist_region_set/tests/linear_execution_owner_tests.rs` |
| Live DAX growth cuts | growth cut before every durable store, then reopen | `tm/block_region/dax_growth_tests.rs` |
| Crash cuts on file-backed log | production log/GC cut tests using `persistence_sim`. Cuts inside a capture preparation keep a registry pin past Store drop and are left to process-isolated tests; under offset-moving the GC profile therefore bootstraps the moving control during seeding | `transaction/cxl_failure_tests.rs`; simulator `tm/block_region/persistence_sim.rs` |
| Direct reference codec | `persistent_generation_high_bits_are_not_handle_tags`, `canonical_words_round_trip_and_reject_truncation` | `transaction/direct_address.rs` |

`persistence_sim` is a test-only shadow of what survives a cut. It decides
durability from flush and fence events only. It rejects `remap_len`.

### Ignored tests that need real PMEM

| Test | Location | Environment |
|---|---|---|
| `dax_pmem_mapping_accepts_real_fsdax_path` | `br.rs` | `WASMTIME_TEST_REAL_PMEM` set; `WASMTIME_TEST_DAX_PMEM_DIR` (default `/pmem0/wasmtime-dcpmm`) |
| `dax_pmem_fsdax_commit_survives_reopen` | `vm/memory/tmemory.rs` | same |
| `dax_pmem_fsdax_growth_survives_reopen` | `vm/memory/tmemory.rs` | same |
| `dax_pmem_fsdax_zero_capacity_grows_after_reopen` | `vm/memory/tmemory.rs` | same |
| `dax_pmem_fsdax_durable_log_reuses_retired_object_chunk_after_reopen` | `transaction/persist.rs` | same |
| `dax_pmem_fsdax_persistent_data_stress` | `transaction/persist.rs` | `WASMTIME_TEST_REAL_PMEM=1` (exactly `1`), `WASMTIME_DAX_STRESS_BYTES` (per-root budget); optional `WASMTIME_DAX_STRESS_DIRS` (comma list), `WASMTIME_DAX_STRESS_SEED`, `WASMTIME_DAX_STRESS_KEEP_FILES=1`, `WASMTIME_DAX_STRESS_OBJECT_ONLY=1` |
| `optane_object_update_rolls_back_when_crashed_before_commit_point`, `optane_object_update_survives_crash_after_commit_point` | `transaction/optane_home_recovery_tests.rs` | `WASMTIME_TX_PMEM_TEST_DIR` (a `dax=always` directory); feature `transaction-storage-optane`. Spawns the ignored child `optane_home_recovery_child`, which uses `WASMTIME_OPTANE_HOME_DIRECTORY`, `WASMTIME_OPTANE_HOME_MODE`, and `WASMTIME_TX_CRASH_BEFORE_COMMIT_LP` / `_AFTER_COMMIT_LP` (exit 77). |
| `cxl_native_guest_fixture` | `transaction/cxl_failure_tests.rs` | `CXL_GUEST_STORE_DIR` (absolute), `CXL_GUEST_ACTION=seed\|update\|read\|gc`; optional `CXL_GUEST_BACKEND=cxl\|optane\|file`, `CXL_GUEST_TMEMORY=1` (file only), `CXL_GUEST_HOLD=1`, `WASMTIME_STORAGE_FIXTURE_WAIT_FOR_GO=1` |
| `optane_pmem_commit_profile` (profiling) | `transaction/benchmark/storage.rs` | `WASMTIME_TRANSACTION_BENCH_PMEM_DIR`; optional `WASMTIME_TX_PROFILE_WAITS` |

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
3. Live DAX linear-memory growth cannot move the reserved metadata blocks
   (§4.3); the transaction log does not grow.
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
11. Offset addressing: 13-bit generations; Zero, Undo or Redo logging (Undo
    and Redo with one home record per object, the offset moving epoch
    included); nonmoving GC unless `transaction-gc-offset-moving`; words
    are not portable between images.
12. Offset addressing relocates a publishing Store's live references at the
    commit only with exactly one attached Store: a second Store's object
    publication fails with "direct reference relocation requires exactly one
    attached Store" (`region_runtime.rs`; test
    `direct_reference_relocation_requires_one_store_and_excludes_another_guard`).
13. Offset addressing under MVCC: Zero snapshots read superseded durable
    records (`components::derived::IMMUTABLE_VERSION_RECORDS`, true for Zero
    offsets), so GC reclamation waits for no open snapshot at all
    (`RECLAIM_NEEDS_QUIESCENCE`, M06 6.6). Under Undo and Redo the history is
    in the home version store (`IMMUTABLE_VERSION_RECORDS` false), so
    reclamation waits only for snapshots older than E, as for the object
    table.
14. `ObjectIndexPersistencePolicy::PersistentIndex` is not implemented: the
    variant is `#[cfg(test)]`, and a test checks that the setter rejects it.
15. `persistence_sim` cannot model resize.
16. Fixed (2026-11-20): offset addressing used to reject modules whose
    exception tags carry transactional references ("... require heap root
    disclosure ..."). Payload fields now hold object-table names (4.5), and
    Kotlin guests load and run under offset addressing. What remains, in
    both modes: a payload name is not a root for the collectors that run at
    quiescent boundaries, so an object named only by an exception held across
    `transaction_gc` or persistent GC may be collected, after which a catch
    yields a stale handle that fails on use ("unknown transaction object ref
    handle") and names no other object (tests
    `exception_payload_is_not_a_*_gc_root_and_fails_closed`); `textern`
    payload fields are untraced native externrefs (pre-existing); the host
    cannot read transactional payload fields. Under offsets, a catch of a
    persistent object outside a transaction resolves its newest record under
    source admission (about 0.6 µs per field, measured in the design note
    `docs/shisoft/2026-11-20-offset-exception-payload-disclosure.md`).
17. Native PMEM stores configure transactional linear memory with
    `RequireDaxPmem` (`TransactionConfig::with_dax_pmem_fsdax_path`,
    `config.rs`), even on CXL, whose mapping engine uses `RequireCxlPmem`.
    No effect today, because native backends reject linear memory (item 4);
    allowing it would need the CXL mode there.
18. Region creation makes the image durable with one flush and fence at the
    end of `initialize_region_image` (`br.rs`). A crash before that fence can
    leave a partial image; such a store is recreated, not recovered
    (creation is not atomic, item 8).
19. The image has one metadata descriptor (the type layout) and no
    line-mark table.

Questions an earlier revision left open, checked against the code on
2026-11-22: the image starts with `RegionHeader`, and `PWRegionHeader` and
`ChunkHeader` (`br.rs`) are never written or read (both are `#[cfg(test)]`;
a test in `vm/memory/tmemory.rs` pins their sizes), while `BlockEntry`, `ListKind`
and `LineMark` are the in-RAM allocator's; interleaved marking
does not depend on the addressing (`PersistentCollector::INTERLEAVED_MARKING`
is `INCREMENTAL`, `collector.rs`), so the 2026-11-10 note that it is off in
offset builds is stale; multi-region logs (`MultiRegionDurableLogBackend`)
keep the default `supports_in_place_object_homes() == false`, so Undo and
Redo on a region set publish objects out of place (M02 2.2, fallback), and
under offsets such a commit fails (`derived::HOMES_NEED_IN_PLACE_LOG`).

---

## 4.10 Adding a variant: addressing mode

Every place a new addressing mode must be named or registered, in the order
that keeps the tree compiling. `T/` is `transaction/` (relative to
`crates/wasmtime/src/runtime/`). Addressing is selected by one boolean
feature (`transaction-address-offset`), and the mode fixes the reference ABI
of generated code, so a third mode also reaches the compiler crates and must
review the remaining `transaction-address-offset` gates (262 non-test gates
on 2026-11-25, M00 0.2). Steps marked *optional* are needed only for the reason given. The
contract of each item is in its `///` docs (`Addressing` and its
sub-traits).

1. **Mode type.** `T/addressing/<name>.rs`, declared in `T/addressing.rs`
   under the mode's feature with its `pub(crate) use` (as `offset.rs` is): a
   unit type implementing `Addressing` with every fact and associated type
   (`Components = BuildComponents<Self>`, `Ref`, `Mutator`, `StateExt`,
   `Commit`, `Recovery`, `Gc` (step 8), `MovingEpoch`), and the sub-traits
   `ReferenceAddressing`, `ExternAddressing`, `MutatorAddressing`,
   `HomeAddressing` (with its `Key`), `ObjectAccessAddressing` (only the
   selected mode implements it) and, for MVCC builds, `MvccExternAddressing`
   in `T/addressing/mvcc.rs`. *Staging:* a mode that stages nothing at the
   commit or in scan recovery names `Commit = NoCommitStaging<Self>` and
   `Recovery = NoRecoveryStaging<Self>` and writes none of those hooks; a mode
   that stages adds unit types in its own module implementing
   `CommitStaging` and `RecoveryStaging` (`T/addressing/commit_staging.rs`,
   `T/addressing/recovery_staging.rs`) with `type Addressing = NewMode`, as
   `DirectCommitStaging` and `DirectRecoveryStaging` do in `offset.rs`, and
   for MVCC builds `MvccCommitStaging` for its commit staging in
   `T/addressing/mvcc.rs`. *Reference word:* `Ref` is a
   `#[repr(transparent)]` newtype over the mode's reference ABI word
   implementing `RefWord` (`Bits`, `from_bits`, `bits`, and the facts
   `NAMES_PERSISTENT` and `TAGS_EXTERN_BRIDGE`). A word without persistent
   objects inherits the provided `cached_identity`,
   `persistent_reference_for_object` and `live_ref_value`; a word with them
   must implement those hooks, or the build fails at the call with the
   provided body's assertion. `MutatorAddressing` has two required
   `#[cfg(test)]` hooks, `mutator_segment_active_for_test` and
   `mutator_handoffs_for_test`: a mode that leaves them out builds, but its
   test build does not. Beside the `impl Addressing`, add the two per-mode
   asserts that every mode has: `const _: () =
   assert_complete_addressing::<NewMode>();` and the word's size
   (`const _: () = assert!(size_of::<NewRef>() == size_of::<the ABI word>())`,
   as `TableRef` has in `T/addressing.rs` and `OffsetRef` in
   `T/addressing/offset.rs`). The checklist trait `CompleteAddressing` then
   reports a missing sub-trait as
   "`NewMode` is not a complete addressing mode", with a note naming the
   trait and this step. A call to `ObjectAccessAddressing` on a mode that
   does not implement it reports "… has no object reads and writes
   (`ObjectAccessAddressing`) in this build" with the files where the impl
   goes.
2. **Mode state.** The `Mutator` type (as `state/table_mutator.rs`,
   `state/direct_mutator.rs`) and the `StateExt` type, reached through the
   `MutatorAddressing` hooks from `T/state/mutator.rs`; a `HomeKey` impl for
   `HomeAddressing::Key` (`T/home_versions.rs`: `ObjectId` names a home by identity,
   `DirectHomeKey` by its record); `!` (no moving epoch) or an epoch of its own
   (`T/moving_epoch.rs`, M03).
3. **Selection.** `T/addressing.rs`: an arm per mode in the `cfg_select!`
   that defines `SelectedAddressing` (with the mode's `mod` and `use`
   lines). First match wins, so a third mode also adds a first arm that
   rejects two mode features with `compile_error!`, beside the `build.rs`
   check of step 6. Each arm pins the selected type's `KIND` to the mode its
   feature names (`const _: () = assert!(matches!(<SelectedAddressing as
   Addressing>::KIND, TransactionAddressingMode::NewMode))`): this per-arm pin
   is what ties `KIND` to the cargo feature, since
   `TransactionBuildComponents::compiled().addressing` only reports `KIND`
   and cannot check it. The const asserts after the `cfg_select!` check the
   checklist with `ObjectAccessAddressing` (`assert_selected_addressing`),
   the word's `Bits` against `TransactionRefBits` (`assert_reference_abi`)
   and its size, each fact against its `TransactionAddressingMode` mirror
   (step 4), `OUT_OF_PLACE_HISTORY_IN_RECORDS == GC_CHAIN_MEMBERS`,
   `GC_WITNESSES_SURVIVORS || GC_COPIES_SURVIVORS`, and the exception-payload
   fact against the codegen mirror (for the selected mode, and for
   `ObjectTableAddressing`, which every build compiles). They need no edit.
   `SELECTED_IS_OFFSET` is `KIND == PersistentOffset`; shared code branches
   on it (step 7).
4. **Public identity.** `T/components.rs`: a `TransactionAddressingMode`
   variant and its arms in `mutable_homes`, `out_of_place_history_in_records`,
   `gc_witnesses_survivors`, `gc_moving_epoch` (read from the mode's GC
   format type, which every build compiles) and `reference_abi`.
   `TransactionBuildComponents::compiled` and `validate` read `KIND`: no
   edit.
5. **Reference ABI in the compiler.** `crates/environ/src/tunables.rs`: a
   `TransactionAddressing` variant, its `Display` arm and
   `exception_payload_converts`, and `Tunables::uses_persistent_offset`
   where it names the offset mode; `crates/environ/src/types.rs`
   (`TransactionRefBits` width, the `Bits` of the mode's `RefWord`); the lowering gates in
   `crates/cranelift/src/func_environ.rs` and `crates/environ/src/builtin.rs`.
   `crates/wasmtime/src/config.rs` derives the tunables from `KIND` and
   refuses an override ("transaction reference ABI must match"), and
   checks the mode's host requirements (64-bit, no Pulley, no Winch for
   offsets); `crates/wasmtime/src/engine/serialization.rs` refuses an
   artifact compiled for another ABI (its test lists the modes).
6. **Cargo features.** `crates/wasmtime/Cargo.toml` (forwarding to
   `wasmtime-environ` and `wasmtime-cranelift`), `crates/environ/Cargo.toml`,
   `crates/cranelift/Cargo.toml`, and the root `Cargo.toml` passthrough.
   *Required for a third mode:* a mutual-exclusion check in
   `crates/wasmtime/build.rs` (`check_transaction_component_selection`
   checks no addressing feature today).
7. **Const-assert pins and two-valued mode tests.** `OFFSET_FEATURE` and the
   pins of `T/components/derived.rs`; `RECLAIM_NEEDS_QUIESCENCE` (`T/gc_step.rs`);
   the addressing pin of `T/components/tests.rs` (`identity_pins`). Review
   every derived constant pinned to a feature expression: each pin
   (`T/components/derived.rs`, `T/version_store.rs`, `T/concurrency/mod.rs`)
   names the features of today's variants, so a new mode either extends the
   expression or fails the build there; decide which value the constant
   must take for the new mode, not only which expression compiles. Then
   review every two-valued addressing test, because each one sends a third
   mode silently into one branch: `SELECTED_IS_OFFSET` (97 lines in 20
   non-test files at `63e339de08`, as at `5460f25b17`, from
   `grep -rn SELECTED_IS_OFFSET crates --include='*.rs'` without test
   files), the `KIND == TransactionAddressingMode::PersistentOffset`
   comparisons (`vm/libcalls.rs`, `T/persist/gc_control.rs` wire class 11,
   `values.rs`, `T/read_cost_snapshot.rs`) and `is_object_table` in
   `T/collector.rs`, where every mode that is not the object table takes the
   offsets' recovery codes (`manifest_code`, step 8).
8. **Durable formats.** A GC record format type in
   `T/addressing/gc_format.rs` (`GcRecordFormat`, named as the mode's
   `Addressing::Gc`) whose identifiers (`GC_SEAL_MAGIC`,
   `GC_CARRIER_MAGIC`, `GC_CLOSURE_TAG`) no other format uses: add it to
   the distinctness assertion there. Its `CONTROL_CLASS_COUNT` covers every
   wire class its controls carry; `ROOT_SLOT_BYTES` (on `Addressing`) is a
   durable fact too. A mode with two formats selects one in one place, as
   `SelectedOffsetGcFormat` does;
   wire class 11 (chain members) is accepted only under the offset mode
   (`T/persist/gc_control.rs`, `ControlClass` decoding). Each collector needs
   a recovery code under the new mode: a column of `manifest_code`
   (`T/collector.rs`, durable codes, with its literal test table).
9. **Compatibility matrix.** Rules 2 and 5 read `MUTABLE_HOMES`,
   `GC_WITNESSES_SURVIVORS` and `GC_MOVING_EPOCH`
   (`T/components/compatibility.rs`): no edit unless the mode needs a new
   rule. Add the variant to `ADDRESSINGS` in
   `T/components/compatibility_golden.rs`, regenerate
   `compatibility_golden.txt`, and extend the addressing list of
   `requirements_reject_other_builds_without_silent_substitution`
   (`T/components/tests.rs`).
10. **Tests.** `T/tests.rs` declares `mod offset` under the offset feature
    (`T/tests/offset.rs`): add the mode's module. Mode-specific modules in
    `T/mod.rs` (`in_place_offset_tests`, `offset_repromotion_tests`) and
    root tests (`tests/transaction_offset_mutator.rs`,
    `tests/transaction_offset_forward_chain.rs`,
    `crates/wasmtime/tests/transaction_offset_refs.rs`) show the coverage a
    mode needs. *Optional:* the `offset`/`offsets` features of the crates
    under `experiments/transaction-components/`.
11. **Scripts.** `scripts/transaction-compile-policy-check.py`
    (`PROFILES`). *Optional:* rows of the build server's check list.
12. **Manual.** 4.5 and 4.9 of this manual, M00 0.1 and 0.3, M03 3.2.4
    (recovery codes).

## 4.11 Adding a variant: storage medium

A new qualified PMEM medium on the existing DAX format (4.7, case A; a new
mapping or region type is case B, against `DurableMappedBytes`). Media are
chosen at run time (`TransactionStorageConfig`), so a medium has a feature
but no `Selected*` component alias and no build-script check. Every place it
must be named:

1. **Policy.** `transaction/storage/<name>.rs`: a unit type implementing
   `PmemPolicy` (`AVAILABLE = true`, `preflight_path`, `validate_mapping`,
   `recovery_identity`; the last is called only if step 2's
   `create_recovery_identity` arm asks for it, which today only CXL's does,
   Optane's returning an empty identity), declared in `transaction/storage/mod.rs` under
   `transaction-storage-<name>`, with a `Selected<Name>` alias in its own
   `cfg_select!` (the type, or `!` in the `_` arm). *Optional:* add the
   feature to the `cxl_topology` `mod` gate if the policy reads sysfs
   topology through it.
2. **Backend enum.** `transaction/storage/mod.rs`: a
   `PersistentStorageBackend` variant and its arms in `tag()` (a new value,
   never reused: the checked manifest stores it), `validate_available`,
   `preflight_path`, `validate_mapping`, `create_recovery_identity` (an
   identity is compared byte for byte on reopen; dispatch to the policy's
   `recovery_identity` here, as the CXL arm does, or the medium has none)
   and `persistence_mode`.
3. **Persistence mode.** *Optional, if flush or fence differ:* a
   `PersistenceMode` variant (`br.rs`) and its arm in
   `PersistEngine::for_mode`.
4. **Public configuration.** `transaction/components.rs`: a
   `TransactionStorageConfig` variant (with doc lines) and its arm in
   `persistent_parts`.
5. **Cargo feature.** `crates/wasmtime/Cargo.toml`:
   `transaction-storage-<name> = ["transaction"]`; root `Cargo.toml`: the
   passthrough `transaction-storage-<name> = ["transaction", "wasmtime/transaction-storage-<name>"]`
   (as `-optane` and `-cxl` have).
6. **Durable log cleanup.** `transaction/persist.rs`,
   `from_native_pmem_backend`: map the backend to a
   `DurableLogCleanupBackend` (add a variant if reclaim authority must not
   cross media), and `transaction/persist/pending_recovery.rs`, which maps a
   `PersistenceMode` back to it.
7. **Setup paths.** `transaction/reopen.rs` checks the manifest's backend
   tag and rejects transactional linear memory on native media; `store.rs`
   creates and opens native storage through the DAX fsdax constructors
   (`transaction_create_persistent_storage`): no edit unless the medium needs
   another constructor.
8. **Tests.** `transaction/components/tests.rs`
   (`native_storage_features_fail_explicitly_without_substitution`, the
   native linear-memory rejection), the manifest tests in
   `transaction/reopen.rs`, and an ignored real-hardware test (as
   `transaction/optane_home_recovery_tests.rs`, declared in
   `transaction/mod.rs` under its feature, or `transaction/cxl_failure_tests.rs`).
9. **Benchmark and scripts.** *Optional, to benchmark the medium:* a
   `BackendKind` variant (`transaction/benchmark/config.rs`,
   `transaction/benchmark/storage.rs`), `OPTIONAL_BACKENDS` and
   `storage_features` in `scripts/transaction-cc-bench.py`, and `BACKENDS`
   in `scripts/transaction_cc_bench_report.py`.
10. **Manual.** 4.1 (media qualification), 4.4 and 4.8 of this manual, and
    M00 0.1.
