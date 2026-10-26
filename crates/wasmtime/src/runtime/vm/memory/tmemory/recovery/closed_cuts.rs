//! Exact, exclusive transaction boundaries. Append positions and commit counts
//! cannot be converted to these positions without checking the final LP.
use super::super::durable_log::StorageIncarnation;
use super::committed_scan::{
    CommittedScanEvent, CommittedStreamCursor, RecoveryLogIndex, ReplayPosition, ScanProgress,
    ScanStatus,
};
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ClosedLogPosition {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
    pub(crate) stream: u32,
    pub(crate) log_block: u32,
    pub(crate) log_generation: u32,
    pub(crate) block_sequence: u32,
    pub(crate) next_entry: u32,
    pub(crate) final_txid: u32,
}

impl ClosedLogPosition {
    pub(crate) fn encode(self) -> [u8; 64] {
        let mut out = [0; 64];
        out[..8].copy_from_slice(&self.incarnation_high.to_le_bytes());
        out[8..16].copy_from_slice(&self.incarnation_low.to_le_bytes());
        for (i, value) in [
            self.region,
            self.stream,
            self.log_block,
            self.log_generation,
            self.block_sequence,
            self.next_entry,
            self.final_txid,
        ]
        .into_iter()
        .enumerate()
        {
            out[16 + i * 4..20 + i * 4].copy_from_slice(&value.to_le_bytes());
        }
        out
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == 64 && bytes[44..].iter().all(|b| *b == 0),
            "invalid closed cut framing"
        );
        let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let cut = Self {
            incarnation_high: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            incarnation_low: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            region: u32_at(16),
            stream: u32_at(20),
            log_block: u32_at(24),
            log_generation: u32_at(28),
            block_sequence: u32_at(32),
            next_entry: u32_at(36),
            final_txid: u32_at(40),
        };
        ensure!(
            cut.next_entry > 0 && cut.final_txid <= u32::MAX >> 1,
            "closed cut must follow a final LP"
        );
        Ok(cut)
    }

    pub(crate) fn replay_position(self) -> ReplayPosition {
        ReplayPosition {
            incarnation: StorageIncarnation {
                high: self.incarnation_high,
                low: self.incarnation_low,
            },
            stream: self.stream,
            block: self.log_block,
            generation: self.log_generation,
            sequence: self.block_sequence,
            entry: self.next_entry,
        }
    }

    /// Check only retained log metadata and the closing LP, never its payload.
    pub(crate) fn validate(self, view: &BlockRegionBackendView<'_>, region: u32) -> Result<()> {
        ensure!(
            self.region == region
                && self.replay_position().incarnation == view.storage_incarnation()?,
            "closed cut storage identity mismatch"
        );
        let meta = view.block_meta(self.log_block)?;
        let header = view.log_block_header(self.log_block)?;
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::Log
                && meta.generation == self.log_generation
                && header.magic == LOG_BLOCK_MAGIC
                && header.stream_id == self.stream
                && header.block_seq == self.block_sequence,
            "closed cut log identity mismatch"
        );
        ensure!(
            self.next_entry > 0
                && self.next_entry <= header.entry_count
                && header.entry_count as usize
                    <= (view.block_size() - size_of::<super::super::durable_log::LogBlockHeader>())
                        / size_of::<TxLogEntry>(),
            "closed cut exceeds retained log"
        );
        let entry = view.log_block_entry(self.log_block, self.next_entry - 1)?;
        ensure!(
            entry.validate_crc32() && is_final_lp(entry) && txid(entry) == self.final_txid,
            "closed cut does not follow its committed transaction"
        );
        entry.role()?;
        Ok(())
    }

    /// `position` is the address of an ENTRY before increment, as emitted by
    /// CommittedScanEvent::Entry. Never pass Commit.after: that is a boundary.
    /// The closing LP is covered; the entry at next_entry is the first tail.
    pub(crate) fn covers_entry(self, position: ReplayPosition, region: u32) -> Result<bool> {
        ensure!(
            region == self.region
                && position.incarnation == self.replay_position().incarnation
                && position.stream == self.stream,
            "coverage storage or stream mismatch"
        );
        if position.sequence == self.block_sequence {
            ensure!(
                position.block == self.log_block && position.generation == self.log_generation,
                "coverage log address or generation mismatch"
            );
        }
        Ok((position.sequence, position.entry) < (self.block_sequence, self.next_entry))
    }
}

/// Capture under one immutable admission view. An unresolved tail may expose a
/// previous boundary for diagnostics, but `closed_position` refuses to certify
/// a snapshot until the scanner reaches an exhausted, resolved stream.
pub(crate) struct ClosedCutCaptureCursor {
    incarnation: StorageIncarnation,
    scan: CommittedStreamCursor,
    region: u32,
    cut: Option<ClosedLogPosition>,
    ready: bool,
    poisoned: bool,
}

impl ClosedCutCaptureCursor {
    pub(crate) fn new(incarnation: StorageIncarnation, region: u32, stream: u32) -> Self {
        Self {
            incarnation,
            scan: CommittedStreamCursor::new(incarnation, stream),
            region,
            cut: None,
            ready: false,
            poisoned: false,
        }
    }

    pub(crate) fn from_boundary(cut: ClosedLogPosition, ordinal: usize) -> Result<Self> {
        Ok(Self {
            incarnation: cut.replay_position().incarnation,
            scan: CommittedStreamCursor::from_boundary(
                cut.replay_position().incarnation,
                cut.stream,
                ordinal,
                cut.replay_position(),
            )?,
            region: cut.region,
            cut: Some(cut),
            ready: false,
            poisoned: false,
        })
    }

    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        work: usize,
    ) -> Result<ScanProgress> {
        ensure!(!self.poisoned, "closed cut capture requires restart");
        if view.storage_incarnation()? != self.incarnation {
            self.poisoned = true;
            bail!("closed cut capture incarnation mismatch");
        }
        self.ready = false;
        let region = self.region;
        let cut = &mut self.cut;
        let result = self.scan.step(view, index, work, &mut |event| {
            if let CommittedScanEvent::Commit { txid, after } = event {
                *cut = Some(ClosedLogPosition {
                    incarnation_high: after.incarnation.high,
                    incarnation_low: after.incarnation.low,
                    region,
                    stream: after.stream,
                    log_block: after.block,
                    log_generation: after.generation,
                    block_sequence: after.sequence,
                    next_entry: after.entry,
                    final_txid: txid,
                });
            }
            Ok(())
        });
        match result {
            Ok(progress) => {
                self.ready = progress.status == ScanStatus::Exhausted;
                Ok(progress)
            }
            Err(error) => {
                self.poisoned = true;
                Err(error)
            }
        }
    }

    pub(crate) fn closed_position(&self) -> Result<Option<ClosedLogPosition>> {
        ensure!(
            self.ready && !self.poisoned,
            "closed cut capture has unresolved transactions or is incomplete"
        );
        Ok(self.cut)
    }
}

use super::committed_scan::IndexedLogBlock;
use super::external_index::Workspace;
use super::external_records::{self, RecordMerge, RecordSorter};
use crate::runtime::transaction::persist::GC_RELOCATION_STREAM;
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::sync::Mutex;

// One canonical classification shared with cut construction and validation.
pub(crate) use crate::runtime::transaction::persist::is_directory_application_stream as is_application_log_stream;

struct PhysicalLogIndex {
    file: Arc<Mutex<File>>,
    start: u64,
    end: u64,
    _workspace: Arc<Workspace>,
}
fn descriptor(file: &Mutex<File>, ordinal: u64) -> Result<Option<[u8; 32]>> {
    let mut file = file
        .lock()
        .map_err(|_| format_err!("cut log index mutex poisoned"))?;
    file.seek(SeekFrom::Start(
        ordinal
            .checked_mul(32)
            .context("cut index offset overflow")?,
    ))?;
    external_records::read(&mut *file)
}
fn word(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}
impl RecoveryLogIndex for PhysicalLogIndex {
    fn block_at(
        &self,
        _: &BlockRegionBackendView<'_>,
        ordinal: usize,
    ) -> Result<Option<IndexedLogBlock>> {
        let at = self
            .start
            .checked_add(u64::try_from(ordinal)?)
            .context("cut index ordinal overflow")?;
        if at >= self.end {
            return Ok(None);
        }
        let b = descriptor(&self.file, at)?.context("missing cut log descriptor")?;
        Ok(Some(IndexedLogBlock {
            block: word(&b, 8),
            generation: word(&b, 12),
            sequence: word(&b, 4),
        }))
    }
}

/// Enumerates the entire physical stream registry before certifying omission of
/// no-commit streams. Descriptor sorting is external; no per-stream RAM map.
/// Emitted cuts are staging input only until step returns true. Any error,
/// including an unresolved pending transaction, invalidates the whole capture.
pub(crate) struct DirectoryCutsCaptureCursor {
    incarnation: StorageIncarnation,
    region: u32,
    prior: Option<ClosedLogPosition>,
    seek: usize,
    blocks: Option<usize>,
    sorter: Option<RecordSorter<32>>,
    merge: Option<RecordMerge<32>>,
    file: Option<Arc<Mutex<File>>>,
    workspace: Option<Arc<Workspace>>,
    ordinal: u64,
    group_start: u64,
    group_stream: Option<u32>,
    scanning: Option<(ClosedCutCaptureCursor, PhysicalLogIndex, u32)>,
    relocation: Option<ClosedLogPosition>,
    app_count: u64,
    app_digest: crc32fast::Hasher,
    done: bool,
    poisoned: bool,
}
impl DirectoryCutsCaptureCursor {
    pub(crate) fn new(
        incarnation: StorageIncarnation,
        region: u32,
        prior_relocation_cut: Option<ClosedLogPosition>,
    ) -> Result<Self> {
        ensure!(region == 0, "directory capture supports region zero only");
        if let Some(cut) = prior_relocation_cut {
            ensure!(
                cut.region == region
                    && cut.stream == GC_RELOCATION_STREAM
                    && cut.replay_position().incarnation == incarnation,
                "capture relocation anchor identity mismatch"
            );
        }
        Ok(Self {
            incarnation,
            region,
            prior: prior_relocation_cut,
            seek: 0,
            blocks: None,
            sorter: Some(RecordSorter::new(&std::env::temp_dir(), 128)?),
            merge: None,
            file: None,
            workspace: None,
            ordinal: 0,
            group_start: 0,
            group_stream: None,
            scanning: None,
            relocation: prior_relocation_cut,
            app_count: 0,
            app_digest: crc32fast::Hasher::new(),
            done: false,
            poisoned: false,
        })
    }
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        work: usize,
        emit_app_cut: &mut dyn FnMut(ClosedLogPosition) -> Result<()>,
    ) -> Result<bool> {
        ensure!(
            work > 0 && !self.poisoned,
            "invalid directory cut capture state/budget"
        );
        let result = self.step_inner(view, work, emit_app_cut);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn step_inner(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        work: usize,
        emit: &mut dyn FnMut(ClosedLogPosition) -> Result<()>,
    ) -> Result<bool> {
        ensure!(
            view.storage_incarnation()? == self.incarnation,
            "directory capture incarnation changed"
        );
        if let Some(blocks) = self.blocks {
            ensure!(
                blocks == view.num_blocks(),
                "directory capture registry changed"
            );
        } else {
            self.blocks = Some(view.num_blocks());
            if let Some(cut) = self.prior {
                cut.validate(view, self.region)?;
            }
        }
        for _ in 0..work {
            if self.done {
                return Ok(true);
            }
            if let Some(sorter) = &mut self.sorter {
                if self.seek == view.num_blocks() {
                    self.merge = Some(self.sorter.take().unwrap().finish()?);
                    continue;
                }
                let block = u32::try_from(self.seek)?;
                self.seek += 1;
                let meta = view.block_meta(block)?;
                if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::Log {
                    continue;
                }
                let header = view.log_block_header(block)?;
                ensure!(
                    header.magic == LOG_BLOCK_MAGIC,
                    "directory capture found corrupt log header"
                );
                let stream = header.stream_id;
                ensure!(
                    stream <= 0x3fff_ffff,
                    "invalid logical log stream identity during cut capture"
                );
                if !is_application_log_stream(stream) && stream != GC_RELOCATION_STREAM {
                    continue;
                }
                if stream == GC_RELOCATION_STREAM
                    && self
                        .prior
                        .is_some_and(|c| header.block_seq < c.block_sequence)
                {
                    continue;
                }
                let mut b = [0; 32];
                for (i, n) in [stream, header.block_seq, block, meta.generation]
                    .into_iter()
                    .enumerate()
                {
                    b[i * 4..i * 4 + 4].copy_from_slice(&n.to_be_bytes());
                }
                sorter.push(b)?;
                continue;
            }
            if let Some(merge) = &mut self.merge {
                if merge.step(1)? {
                    let (file, workspace) = self.merge.take().unwrap().into_reader()?.into_file();
                    self.file = Some(Arc::new(Mutex::new(file)));
                    self.workspace = Some(workspace);
                }
                continue;
            }
            if let Some((scan, index, stream)) = &mut self.scanning {
                let progress = scan.step(view, index, 1)?;
                ensure!(
                    progress.status != ScanStatus::AwaitingCommit,
                    "directory capture refuses unresolved pending transaction"
                );
                if progress.status == ScanStatus::Exhausted {
                    if *stream == GC_RELOCATION_STREAM {
                        self.relocation = scan.closed_position()?;
                    } else if let Some(cut) = scan.closed_position()? {
                        emit(cut)?;
                        self.app_count = self
                            .app_count
                            .checked_add(1)
                            .context("captured cut count overflow")?;
                        self.app_digest.update(&cut.encode());
                    }
                    self.scanning = None;
                    self.group_stream = None;
                    self.group_start = self.ordinal;
                }
                continue;
            }
            let next = descriptor(self.file.as_ref().unwrap(), self.ordinal)?;
            let stream = next.as_ref().map(|b| word(b, 0));
            if let Some(current) = self.group_stream {
                if stream != Some(current) {
                    let scan = if current == GC_RELOCATION_STREAM {
                        match self.prior {
                            Some(cut) => ClosedCutCaptureCursor::from_boundary(cut, 0)?,
                            None => {
                                ClosedCutCaptureCursor::new(self.incarnation, self.region, current)
                            }
                        }
                    } else {
                        ClosedCutCaptureCursor::new(self.incarnation, self.region, current)
                    };
                    self.scanning = Some((
                        scan,
                        PhysicalLogIndex {
                            file: self.file.as_ref().unwrap().clone(),
                            start: self.group_start,
                            end: self.ordinal,
                            _workspace: self.workspace.as_ref().unwrap().clone(),
                        },
                        current,
                    ));
                    continue;
                }
            } else if let Some(stream) = stream {
                self.group_stream = Some(stream);
            } else {
                self.done = true;
                continue;
            }
            self.ordinal = self
                .ordinal
                .checked_add(1)
                .context("cut registry ordinal overflow")?;
        }
        Ok(self.done)
    }
    pub(crate) fn relocation_cut(&self) -> Result<Option<ClosedLogPosition>> {
        ensure!(
            self.done && !self.poisoned,
            "directory cuts capture incomplete"
        );
        Ok(self.relocation)
    }

    pub(crate) fn certified_app_cuts(&self) -> Result<(u64, u32)> {
        ensure!(
            self.done && !self.poisoned,
            "directory cuts capture incomplete"
        );
        Ok((self.app_count, self.app_digest.clone().finalize()))
    }

    pub(crate) fn certified_identity(&self) -> Result<(StorageIncarnation, u32)> {
        ensure!(
            self.done && !self.poisoned,
            "directory cuts capture incomplete"
        );
        Ok((self.incarnation, self.region))
    }
}
