//! Linked persisted-image regressions for allocation repair.
//!
//! These write independent, fsync'ed complete file images and reopen production
//! storage/recovery. They do not reopen a live alias or inherit its quarantine.
//! The action script mirrors the reserved initializer, rather than instrumenting
//! its actual syscall trace. Each snapshot explicitly chooses which issued
//! metadata-record writes persisted; 32-byte metadata records and each header
//! are coherent old/new units here. No assertion proves byte-tear atomicity.
//!
//! The two `*_requires_repair` tests intentionally require old authority to
//! remain usable for partial activation. They are RED against the current root
//! rebuild/repair baseline and must not be weakened to count rejection as resume.
//! Parent baseline: /tmp/transaction-gc-allocation-crash-baseline.log recorded
//! 2 passing/2 failing tests: fresh masks 001/011/101 and reused masks
//! 001/010/011/100/101/110 failed. Repair must close those nine resume failures.
use super::*;
use crate::runtime::transaction::persist::GcPageReader;
use crate::runtime::transaction::persist::gc_control::ControlBatchId;
use std::path::{Path, PathBuf};

struct ImageSeed {
    _directory: tempfile::TempDir,
    snapshots: tempfile::TempDir,
    image: FileBackedMemoryBlockRegion,
    bytes: Vec<u8>,
    selected: ControlBatchId,
    start: usize,
}
impl ImageSeed {
    fn new(count: usize) -> Result<Self> {
        let (directory, image, selected) = selected_known_fixture();
        let start = (reserved_metadata_blocks(image.num_blocks())?..image.num_blocks())
            .find(|start| {
                start.checked_add(count).is_some_and(|end| {
                    end <= image.num_blocks()
                        && image.block_metas[*start..end]
                            .iter()
                            .all(|m| *m == BlockMeta::free())
                })
            })
            .context("fixture lacks a fresh contiguous extent")?;
        let bytes = image.read(0, image.view().bytes_len())?;
        Ok(Self {
            _directory: directory,
            snapshots: tempfile::tempdir()?,
            image,
            bytes,
            selected: selected.id(),
            start,
        })
    }
    fn metadata(&self, bytes: &mut [u8], relative: usize, value: BlockMeta) -> Result<()> {
        let at = self.image.block_meta_offset(self.start + relative)?;
        bytes[at..at + BlockMeta::BYTE_LEN].copy_from_slice(&value.as_bytes());
        Ok(())
    }
    fn persist(&self, name: &str, bytes: &[u8]) -> Result<PathBuf> {
        let path = self.snapshots.path().join(name);
        std::fs::write(&path, bytes)?;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?
            .sync_all()?;
        Ok(path)
    }
    fn recovered_id(&self, path: &Path) -> Result<ControlBatchId> {
        let image = FileBackedMemoryBlockRegion::open_for_test(path)?;
        let reader = GcPageReader::from_region_view(&image.view())?;
        let selected = ValidatedControlBundle::read_selected(&reader, 0)?
            .context("retained selected authority disappeared")?;
        Ok(selected.id())
    }
    fn empty_data_header(&self, count: u32) -> DataChunkHeader {
        let stream = 0x4000_0000 | GC_CARRIER_STREAM;
        DataChunkHeader {
            magic: DATA_CHUNK_MAGIC,
            stream_id: stream,
            chunk_seq: self.image.streams[&stream].next_data_chunk_seq,
            next_chunk: NO_NEXT_BLOCK,
            chunk_blocks: count,
            tail_block_delta: 0,
            tail_in_block: size_of::<DataChunkHeader>() as u32,
        }
    }
}

#[test]
fn allocation_crash_empty_log_header_hides_old_crc_valid_committed_lp() -> Result<()> {
    let seed = ImageSeed::new(1)?;
    // A genuinely committed old LP copied into reusable bytes. Its record
    // remains physically valid, so invalid payload/CRC cannot explain rejection.
    let old_log = seed.image.streams[&GC_CONTROL_STREAM]
        .current_log_block_start
        .context("fixture lacks committed control log")?;
    let old_header = seed.image.log_block_header(old_log)?;
    let old_entry = seed
        .image
        .view()
        .log_block_entry(old_log, old_header.entry_count - 1)?;
    assert!(old_entry.validate_crc32() && old_entry.tx_meta & 1 == 1);
    let mut old = seed.bytes.clone();
    let at = seed.start * BLOCK_SIZE;
    let stale = LogBlockHeader {
        entry_count: 1,
        ..old_header
    };
    old[at..at + size_of::<LogBlockHeader>()].copy_from_slice(&stale.as_bytes());
    old[at + size_of::<LogBlockHeader>()
        ..at + size_of::<LogBlockHeader>() + size_of::<TxLogEntry>()]
        .copy_from_slice(&encode_tx_log_entry(old_entry));
    let empty = LogBlockHeader {
        magic: LOG_BLOCK_MAGIC,
        stream_id: GC_CONTROL_STREAM,
        block_seq: seed.image.streams[&GC_CONTROL_STREAM].next_log_block_seq,
        next_block: NO_NEXT_BLOCK,
        entry_count: 0,
    };
    let active = BlockMeta::active(BlockKind::Log, 0, GC_CONTROL_STREAM, seed.start as u32, 1);
    // Header write/flush may persist or not before the fence; no Active write
    // has been issued yet. After its fence the empty header is mandatory.
    for (name, new_header, activate) in [
        ("before-header", false, false),
        ("header-write-old", false, false),
        ("header-write-new", true, false),
        ("header-flush", true, false),
        ("header-fence", true, false),
        ("active-write", true, true),
        ("active-flush", true, true),
        ("active-fence", true, true),
    ] {
        let mut bytes = old.clone();
        if new_header {
            bytes[at..at + size_of::<LogBlockHeader>()].copy_from_slice(&empty.as_bytes());
        }
        if activate {
            seed.metadata(&mut bytes, 0, active)?;
        }
        let path = seed.persist(name, &bytes)?;
        assert_eq!(seed.recovered_id(&path)?, seed.selected, "cut {name}");
        if activate {
            let reopened = FileBackedMemoryBlockRegion::open_for_test(&path)?;
            assert_eq!(
                reopened.log_block_header(seed.start as u32)?.entry_count,
                0,
                "cut {name}"
            );
            // Old LP bytes may remain, but are outside the authenticated count.
            assert!(
                reopened
                    .view()
                    .log_block_entry(seed.start as u32, 0)
                    .is_err()
            );
        }
    }
    Ok(())
}

#[test]
fn allocation_crash_fresh_three_span_subsets_require_repair() -> Result<()> {
    let seed = ImageSeed::new(3)?;
    let header = seed.empty_data_header(3);
    let active = BlockMeta::active(
        BlockKind::ObjectData,
        0,
        header.stream_id,
        seed.start as u32,
        3,
    );
    // Header and all descriptor bodies have passed their fences. Exhaust
    // independent eight-byte Active gate subsets, including suffix-only cuts.
    let mut failures = Vec::new();
    for mask in 0u8..8 {
        let mut bytes = seed.bytes.clone();
        let at = seed.start * BLOCK_SIZE;
        bytes[at..at + size_of::<DataChunkHeader>()].copy_from_slice(&header.as_bytes());
        for span in 0..3 {
            seed.metadata(&mut bytes, span, active)?;
            if mask & (1 << span) == 0 {
                let at = seed.image.block_meta_offset(seed.start + span)?;
                bytes[at..at + 8].copy_from_slice(&BlockMeta::free().as_bytes()[..8]);
            }
        }
        let path = seed.persist(&format!("fresh-{mask:03b}"), &bytes)?;
        let result = seed.recovered_id(&path);
        if !matches!(result, Ok(id) if id == seed.selected) {
            failures.push(format!("fresh persisted mask {mask:03b}: {result:?}"));
            continue;
        }
        // A second crash/reopen must preserve the recovered authority too.
        assert_eq!(
            seed.recovered_id(&path)?,
            seed.selected,
            "fresh retry {mask:03b}"
        );
    }
    assert!(
        failures.is_empty(),
        "partial fresh activation is not resumable: {failures:#?}"
    );
    Ok(())
}

#[test]
fn allocation_crash_reused_three_span_subsets_require_repair() -> Result<()> {
    let seed = ImageSeed::new(3)?;
    let header = seed.empty_data_header(3);
    let active = BlockMeta::active(
        BlockKind::ObjectData,
        3,
        header.stream_id,
        seed.start as u32,
        3,
    );
    // Authorized Retired(2)->Free(3), replacement header and descriptor-body
    // fences have completed. Only the new Active(3) gates can be partial now;
    // old Retired(2)/new Active(3) mixtures cannot be produced by TRG5.
    let mut failures = Vec::new();
    for mask in 0u8..8 {
        let mut bytes = seed.bytes.clone();
        let at = seed.start * BLOCK_SIZE;
        bytes[at..at + size_of::<DataChunkHeader>()].copy_from_slice(&header.as_bytes());
        for span in 0..3 {
            seed.metadata(&mut bytes, span, active)?;
            if mask & (1 << span) == 0 {
                let at = seed.image.block_meta_offset(seed.start + span)?;
                bytes[at..at + 8].copy_from_slice(&free_at_generation(3).as_bytes()[..8]);
            }
        }
        let path = seed.persist(&format!("reused-{mask:03b}"), &bytes)?;
        let result = seed.recovered_id(&path);
        if !matches!(result, Ok(id) if id == seed.selected) {
            failures.push(format!("reused persisted mask {mask:03b}: {result:?}"));
            continue;
        }
        assert_eq!(
            seed.recovered_id(&path)?,
            seed.selected,
            "reused retry {mask:03b}"
        );
    }
    assert!(
        failures.is_empty(),
        "partial reused activation is not resumable: {failures:#?}"
    );
    Ok(())
}

#[test]
fn allocation_crash_complete_extent_header_metadata_and_link_prefixes_resume() -> Result<()> {
    let seed = ImageSeed::new(3)?;
    let header = seed.empty_data_header(3);
    let active = BlockMeta::active(
        BlockKind::ObjectData,
        0,
        header.stream_id,
        seed.start as u32,
        3,
    );
    let previous = seed.image.streams[&header.stream_id]
        .current_data_chunk_start
        .context("fixture lacks previous carrier tail")?;
    let mut predecessor = seed.image.data_chunk_header(previous)?;
    assert_eq!(predecessor.next_chunk, NO_NEXT_BLOCK);
    predecessor.next_chunk = seed.start as u32;
    for (name, activate, link) in [
        ("data-header-write", false, false),
        ("data-header-flush", false, false),
        ("data-header-fence", false, false),
        ("data-full-span-writes", true, false),
        ("data-span-flush", true, false),
        ("data-span-fence", true, false),
        ("data-link-write", true, true),
        ("data-link-flush", true, true),
        ("data-link-fence", true, true),
    ] {
        let mut bytes = seed.bytes.clone();
        let at = seed.start * BLOCK_SIZE;
        bytes[at..at + size_of::<DataChunkHeader>()].copy_from_slice(&header.as_bytes());
        if activate {
            for span in 0..3 {
                seed.metadata(&mut bytes, span, active)?;
            }
        }
        if link {
            let at = previous as usize * BLOCK_SIZE;
            bytes[at..at + size_of::<DataChunkHeader>()].copy_from_slice(&predecessor.as_bytes());
        }
        let path = seed.persist(name, &bytes)?;
        assert_eq!(seed.recovered_id(&path)?, seed.selected, "cut {name}");
        assert_eq!(seed.recovered_id(&path)?, seed.selected, "retry cut {name}");
    }
    Ok(())
}

mod cross_owner_matrix;
