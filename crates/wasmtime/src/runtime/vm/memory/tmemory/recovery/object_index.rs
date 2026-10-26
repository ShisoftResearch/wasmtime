//! External current-object construction. Raw origins and ordered redirects are
//! joined before source reads; only the final current directory stays indexed.
use super::external_index::Workspace;
use super::external_records::{self, RecordSorter};
use super::*;
use crate::runtime::transaction::durable_gc::directory::DirectoryEntry;
use crate::runtime::transaction::persist::{
    DirectorySourceRef, DirectorySourceValidationCursor, GcPageReader,
};
use crate::runtime::transaction::{
    GcObjectRecordRef, GcRelocationRecord, ObjectId, PersistentObjectDirectoryEntry,
    PersistentRecoveredRecordLocation, PersistentWinnerDirectory,
};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::sync::Mutex;

const EVENT_BYTES: usize = 256;
const INDEX_BYTES: usize = 132;

pub(super) struct ObjectReplayBuilder {
    sort: RecordSorter<EVENT_BYTES>,
}

fn event(object: u64, version: u32, tag: u8, order: u64) -> [u8; EVENT_BYTES] {
    let mut bytes = [0; EVENT_BYTES];
    bytes[..8].copy_from_slice(&object.to_be_bytes());
    bytes[8..12].copy_from_slice(&(!version).to_be_bytes());
    bytes[12] = tag;
    bytes[13..21].copy_from_slice(&order.to_be_bytes());
    bytes
}
fn decode_entry(b: &[u8]) -> TxLogEntry {
    let word = |at| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    TxLogEntry {
        logical_id: u64::from_le_bytes(b[..8].try_into().unwrap()),
        version: word(8),
        tx_meta: word(12),
        data_block: word(16),
        data_offset: word(20),
        crc32: word(24),
        entry_meta: word(28),
    }
}

impl ObjectReplayBuilder {
    pub(super) fn new(limit: usize) -> Result<Self> {
        Ok(Self {
            sort: RecordSorter::new(&std::env::temp_dir(), limit)?,
        })
    }
    pub(super) fn base(&mut self, entry: DirectoryEntry) -> Result<()> {
        let mut b = event(entry.source.object, entry.source.version, 0, 0);
        b[32..160].copy_from_slice(&entry.encode()?);
        self.sort.push(b)
    }
    pub(super) fn publication(&mut self, entry: TxLogEntry) -> Result<()> {
        let (_, object) = unpack_object_granule_id(entry.logical_id)?;
        let mut b = event(object, entry.version, 1, 0);
        b[32..40].copy_from_slice(&entry.logical_id.to_le_bytes());
        for (i, value) in [
            entry.version,
            entry.tx_meta,
            entry.data_block,
            entry.data_offset,
            entry.crc32,
            entry.entry_meta,
        ]
        .into_iter()
        .enumerate()
        {
            b[40 + i * 4..44 + i * 4].copy_from_slice(&value.to_le_bytes());
        }
        self.sort.push(b)
    }
    pub(super) fn relocation(&mut self, record: GcRelocationRecord, order: u64) -> Result<()> {
        let mut b = event(record.expected.object, record.expected.version, 2, order);
        b[32..168].copy_from_slice(&record.encode()?);
        self.sort.push(b)
    }

    pub(super) fn finish(
        self,
        reader: GcPageReader,
        directory_frontier: u64,
    ) -> Result<Arc<FileObjectDirectory>> {
        let mut merge = self.sort.finish()?;
        while !merge.step(1024)? {}
        let mut input = merge.into_reader()?;
        let workspace = Workspace::new(&std::env::temp_dir())?;
        let mut output = workspace.create(&workspace.path.join("objects"))?;
        let mut group: Option<Group> = None;
        let mut written_object = None;
        let mut count = 0u64;
        let mut next_directory_version = directory_frontier;
        while let Some(bytes) = input.next()? {
            let object = u64::from_be_bytes(bytes[..8].try_into().unwrap());
            let version = !u32::from_be_bytes(bytes[8..12].try_into().unwrap());
            if group
                .as_ref()
                .is_some_and(|g| (g.object, g.version) != (object, version))
            {
                finish_group(
                    group.take().unwrap(),
                    &reader,
                    &mut output,
                    &mut written_object,
                    &mut count,
                    &mut next_directory_version,
                )?;
            }
            let g = group.get_or_insert_with(|| Group {
                object,
                version,
                base: None,
                publication: None,
                last: None,
                previous_decision: None,
            });
            match bytes[12] {
                0 => {
                    let base = DirectoryEntry::decode(&bytes[32..160])?;
                    ensure!(g.base.is_none(), "duplicate checkpoint object base");
                    g.base = Some(base);
                }
                1 => {
                    let entry = decode_entry(&bytes[32..64]);
                    ensure!(entry.validate_crc32(), "external publication CRC mismatch");
                    if let Some(old) = g.publication {
                        ensure!(
                            same_publication(old, entry),
                            "duplicate committed object version {} for object id {}",
                            version,
                            object
                        );
                    }
                    if let Some(base) = g.base {
                        ensure!(
                            matches_publication(base.source, entry),
                            "duplicate committed object version {} for object id {}",
                            version,
                            object
                        );
                    }
                    g.publication = Some(entry);
                }
                2 => {
                    let decision = GcRelocationRecord::decode(&bytes[32..168])?;
                    let order = u64::from_be_bytes(bytes[13..21].try_into().unwrap());
                    if let Some((old_order, old_decision)) = g.previous_decision {
                        if old_order == order {
                            ensure!(
                                old_decision == decision,
                                "conflicting duplicate relocation decision"
                            );
                            continue;
                        }
                        ensure!(old_order < order, "unordered relocation decisions");
                    }
                    if let Some(last) = g.last {
                        ensure!(
                            last == decision.expected,
                            "stale expected source or fork in committed GC relocation chain"
                        );
                    } else if let Some(base) = g.base {
                        ensure!(
                            matches_copy(base.source, decision.expected),
                            "relocation expected source does not match checkpoint base"
                        );
                    } else if let Some(entry) = g.publication {
                        ensure!(
                            entry.data_block == decision.expected.block
                                && entry.data_offset == decision.expected.offset
                                && entry.data_block_generation() == decision.expected.generation,
                            "relocation expected source does not match tail publication"
                        );
                    } else {
                        bail!(
                            "committed GC relocation expected source has no matching base or publication"
                        );
                    }
                    g.last = Some(decision.replacement);
                    g.previous_decision = Some((order, decision));
                }
                _ => bail!("invalid external object event"),
            }
        }
        if let Some(group) = group {
            finish_group(
                group,
                &reader,
                &mut output,
                &mut written_object,
                &mut count,
                &mut next_directory_version,
            )?;
        }
        output.flush()?;
        let allocation_frontier = written_object
            .map(|id| {
                id.checked_add(1)
                    .context("object allocation frontier overflow")
            })
            .transpose()?
            .unwrap_or(0);
        Ok(Arc::new(FileObjectDirectory {
            file: Mutex::new(File::open(workspace.path.join("objects"))?),
            allocation_frontier,
            count,
            reader,
            directory_frontier: next_directory_version,
            _workspace: workspace,
        }))
    }
}

struct Group {
    object: u64,
    version: u32,
    base: Option<DirectoryEntry>,
    publication: Option<TxLogEntry>,
    last: Option<GcObjectRecordRef>,
    previous_decision: Option<(u64, GcRelocationRecord)>,
}
fn same_publication(a: TxLogEntry, b: TxLogEntry) -> bool {
    a.logical_id == b.logical_id
        && a.version == b.version
        && a.data_block == b.data_block
        && a.data_offset == b.data_offset
        && a.data_block_generation() == b.data_block_generation()
}
fn matches_publication(source: DirectorySourceRef, entry: TxLogEntry) -> bool {
    source.block == entry.data_block
        && source.offset == entry.data_offset
        && source.generation == entry.data_block_generation()
        && ((source.kind as u64) << 60 | source.object) == entry.logical_id
}
fn matches_copy(source: DirectorySourceRef, copy: GcObjectRecordRef) -> bool {
    source.incarnation_high == copy.incarnation_high
        && source.incarnation_low == copy.incarnation_low
        && source.region == copy.region
        && source.chunk == copy.chunk
        && source.block == copy.block
        && source.generation == copy.generation
        && source.offset == copy.offset
        && source.record_len.checked_add(24) == Some(u64::from(copy.len))
        && source.object == copy.object
        && source.version == copy.version
        && source.layout == copy.layout
}
fn finish_group(
    g: Group,
    reader: &GcPageReader,
    output: &mut BufWriter<File>,
    written: &mut Option<u64>,
    count: &mut u64,
    frontier: &mut u64,
) -> Result<()> {
    let current = *written != Some(g.object);
    // A retained post-cut relocation remains a dependency even for an older
    // version. Missing endpoints cannot silently become evidence of death.
    if let Some(last) = g.last {
        reader.with_region_view(last.region, |view| {
            crate::runtime::transaction::read_gc_object_ref_in_view(
                view,
                view.storage_incarnation()?,
                last,
                false,
            )
            .map(|_| ())
        })?;
    }
    if !current {
        return Ok(());
    }
    let kind = if let Some(base) = g.base {
        base.source.kind
    } else {
        unpack_object_granule_id(
            g.publication
                .context("object has no committed origin")?
                .logical_id,
        )?
        .0 as u16
    };
    let source = if let Some(last) = g.last {
        DirectorySourceRef {
            incarnation_high: last.incarnation_high,
            incarnation_low: last.incarnation_low,
            region: last.region,
            chunk: last.chunk,
            block: last.block,
            generation: last.generation,
            offset: last.offset,
            record_len: u64::from(last.len).checked_sub(24).context("short copy")?,
            object: last.object,
            version: last.version,
            layout: last.layout,
            kind,
        }
    } else if let Some(base) = g.base {
        base.source
    } else {
        let entry = g.publication.context("object has no publication")?;
        let len = reader.with_region_view(0, |view| {
            ensure!(
                validate_entry_data_block(view, entry)?,
                "current object publication source missing or reused"
            );
            let (at, _) = DataChunkIndex.locate_data_record_offset(
                view,
                entry.data_block,
                entry.data_offset,
            )?;
            let h = TxDataRecordHeader::from_bytes(view.read(at, 24)?)?;
            ensure!(
                h.logical_id == entry.logical_id && h.version == entry.version,
                "object source publication identity mismatch"
            );
            Ok(u64::from(h.payload_len))
        })?;
        reader.describe_directory_source(PersistentRecoveredRecordLocation {
            object_id: ObjectId {
                object_index: g.object,
            },
            version: g.version,
            data_block: entry.data_block,
            data_offset: entry.data_offset,
            record_len: len,
        })?
    };
    let mut validation = DirectorySourceValidationCursor::default();
    while !reader.validate_directory_source_step(source, &mut validation, 64)? {}
    let directory_version = if let Some(base) = g.base {
        base.directory_version
    } else {
        *frontier = frontier
            .checked_add(1)
            .context("directory version frontier overflow")?;
        *frontier
    };
    let entry = DirectoryEntry {
        directory_version,
        source,
    };
    let mut bytes = [0; INDEX_BYTES];
    bytes[..128].copy_from_slice(&entry.encode()?);
    output.write_all(&external_records::seal(bytes))?;
    *count = count
        .checked_add(1)
        .context("external object count overflow")?;
    *written = Some(g.object);
    Ok(())
}

#[derive(Debug)]
pub(crate) struct FileObjectDirectory {
    pub(crate) allocation_frontier: u64,
    file: Mutex<File>,
    count: u64,
    reader: GcPageReader,
    pub(crate) directory_frontier: u64,
    _workspace: Arc<Workspace>,
}
impl FileObjectDirectory {
    pub(crate) fn len(&self) -> u64 {
        self.count
    }
    fn lookup(&self, key: u64, strict: bool) -> Result<Option<DirectoryEntry>> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| format_err!("object index mutex poisoned"))?;
        let read_at = |file: &mut File, ordinal: u64| -> Result<DirectoryEntry> {
            file.seek(SeekFrom::Start(
                ordinal
                    .checked_mul(INDEX_BYTES as u64)
                    .context("object index offset overflow")?,
            ))?;
            let bytes =
                external_records::read::<INDEX_BYTES>(file)?.context("truncated object index")?;
            DirectoryEntry::decode(&bytes[..128])
        };
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry = read_at(&mut file, mid)?;
            if entry.source.object < key || (strict && entry.source.object == key) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == self.count {
            return Ok(None);
        }
        Ok(Some(read_at(&mut file, lo)?))
    }
    fn materialize(&self, entry: DirectoryEntry) -> Result<PersistentObjectDirectoryEntry> {
        let source = entry.source;
        let kind = match packed_granule_domain((source.kind as u64) << 60 | source.object)? {
            PackedGranuleDomain::TStruct => ObjectKind::Struct,
            PackedGranuleDomain::TArray => ObjectKind::Array,
            _ => bail!("nonobject directory entry"),
        };
        Ok(PersistentObjectDirectoryEntry {
            object_id: ObjectId {
                object_index: source.object,
            },
            kind,
            directory_version: entry.directory_version,
            record_version: source.version,
            type_layout_id: source.layout,
            runtime_type_index: None,
            record_source: Some(self.reader.resolve_authoritative_directory_source(source)?),
        })
    }
}
impl PersistentWinnerDirectory for FileObjectDirectory {
    fn get_metadata(
        &self,
        object: ObjectId,
    ) -> Result<Option<crate::runtime::transaction::PersistentObjectMetadata>> {
        self.lookup(object.object_index, false)?
            .filter(|entry| entry.source.object == object.object_index)
            .map(|entry| {
                crate::runtime::transaction::PersistentObjectMetadata::from_source(
                    entry.directory_version,
                    entry.source,
                )
            })
            .transpose()
    }
    fn next_metadata_after(
        &self,
        after: Option<ObjectId>,
    ) -> Result<Option<crate::runtime::transaction::PersistentObjectMetadata>> {
        self.lookup(after.map_or(0, |id| id.object_index), after.is_some())?
            .map(|entry| {
                crate::runtime::transaction::PersistentObjectMetadata::from_source(
                    entry.directory_version,
                    entry.source,
                )
            })
            .transpose()
    }
    fn next_id_after(&self, after: Option<ObjectId>) -> Result<Option<ObjectId>> {
        Ok(self
            .lookup(after.map_or(0, |id| id.object_index), after.is_some())?
            .map(|entry| ObjectId {
                object_index: entry.source.object,
            }))
    }
    fn get(&self, object: ObjectId) -> Result<Option<PersistentObjectDirectoryEntry>> {
        self.lookup(object.object_index, false)?
            .filter(|e| e.source.object == object.object_index)
            .map(|e| self.materialize(e))
            .transpose()
    }
    fn next_after(
        &self,
        after: Option<ObjectId>,
    ) -> Result<Option<PersistentObjectDirectoryEntry>> {
        self.lookup(after.map_or(0, |id| id.object_index), after.is_some())?
            .map(|e| self.materialize(e))
            .transpose()
    }
}
