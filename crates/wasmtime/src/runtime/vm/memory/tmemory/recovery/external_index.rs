//! External winner construction with a configured RAM buffer and two-way merges.
//!
//! Scratch files are rebuildable recovery artifacts, never durable authorities.
//! Source records must remain protected until the consumer has installed a
//! durable directory. This is a concrete disk index, not a full in-memory map.
//! Existing compatibility recovery does not yet call this builder.

use super::winner_index::RecoveryWinnerIndex;
use super::*;
use core::cmp::Reverse;
use core::sync::atomic::{AtomicU64, Ordering};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const RECORD_BYTES: usize = 32;
const IO_BUFFER_BYTES: usize = 4096;
static NEXT_WORKSPACE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub(super) struct Workspace {
    pub(super) path: PathBuf,
}

impl Workspace {
    pub(super) fn new(parent: &Path) -> Result<Arc<Self>> {
        for _ in 0..128 {
            let id = NEXT_WORKSPACE.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("wasmtime-recovery-{}-{id}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Arc::new(Self { path })),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        bail!("cannot reserve recovery scratch workspace")
    }
    pub(super) fn run(&self, pass: u32, ordinal: u64) -> PathBuf {
        self.path.join(format!("run-{pass}-{ordinal}"))
    }
    pub(super) fn create(&self, path: &Path) -> Result<BufWriter<File>> {
        Ok(BufWriter::with_capacity(
            IO_BUFFER_BYTES,
            OpenOptions::new().write(true).create_new(true).open(path)?,
        ))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SortRecord {
    winner: RecoveryWinner,
    origin_block: u32,
    origin_offset: u32,
}

impl core::ops::Deref for SortRecord {
    type Target = RecoveryWinner;
    fn deref(&self) -> &RecoveryWinner {
        &self.winner
    }
}

fn key(w: &SortRecord) -> (u64, Reverse<u32>, u32, u32) {
    (
        w.logical_id,
        Reverse(w.version),
        w.origin_block,
        w.origin_offset,
    )
}

fn write_record(out: &mut impl Write, w: SortRecord) -> Result<()> {
    let mut bytes = [0; RECORD_BYTES];
    bytes[..8].copy_from_slice(&w.logical_id.to_le_bytes());
    bytes[8..12].copy_from_slice(&w.version.to_le_bytes());
    bytes[12..16].copy_from_slice(&w.data_block.to_le_bytes());
    bytes[16..20].copy_from_slice(&w.data_offset.to_le_bytes());
    bytes[20..24].copy_from_slice(&w.origin_block.to_le_bytes());
    bytes[24..28].copy_from_slice(&w.origin_offset.to_le_bytes());
    let checksum = crc32fast::hash(&bytes[..28]);
    bytes[28..].copy_from_slice(&checksum.to_le_bytes());
    out.write_all(&bytes)?;
    Ok(())
}

fn read_record(input: &mut impl Read) -> Result<Option<SortRecord>> {
    let mut bytes = [0; RECORD_BYTES];
    if input.read(&mut bytes[..1])? == 0 {
        return Ok(None);
    }
    input
        .read_exact(&mut bytes[1..])
        .context("truncated external recovery index record")?;
    ensure!(
        crc32fast::hash(&bytes[..28]) == u32::from_le_bytes(bytes[28..].try_into().unwrap()),
        "external recovery index checksum mismatch"
    );
    Ok(Some(SortRecord {
        winner: RecoveryWinner {
            logical_id: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            version: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            data_block: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            data_offset: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
        },
        origin_block: u32::from_le_bytes(bytes[20..24].try_into().unwrap()),
        origin_offset: u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
    }))
}

fn reader(path: &Path) -> Result<BufReader<File>> {
    Ok(BufReader::with_capacity(IO_BUFFER_BYTES, File::open(path)?))
}

/// Collects at most `buffer_records` fixed-size candidates before spilling.
/// Run names are numeric; there is no heap list growing with the run count.
pub(crate) struct ExternalWinnerBuilder {
    buffer: Vec<SortRecord>,
    limit: usize,
    runs: u64,
    workspace: Arc<Workspace>,
    poisoned: bool,
}

impl ExternalWinnerBuilder {
    pub(crate) fn new(scratch_parent: &Path, buffer_records: usize) -> Result<Self> {
        ensure!(
            buffer_records > 0 && buffer_records <= 1_048_576,
            "external recovery buffer must contain 1..=1048576 records"
        );
        Ok(Self {
            buffer: Vec::with_capacity(buffer_records),
            limit: buffer_records,
            runs: 0,
            workspace: Workspace::new(scratch_parent)?,
            poisoned: false,
        })
    }

    /// A spill sorts/writes at most the configured buffer limit, with fixed I/O
    /// buffers. Feed only entries from complete committed transactions, before
    /// winner reduction. A failed append invalidates this builder.
    pub(crate) fn push(&mut self, winner: RecoveryWinner) -> Result<()> {
        self.push_with_origin(winner, winner.data_block, winner.data_offset)
    }

    /// Redirects may change physical destination but must not turn conflicting
    /// ordinary same-version publications into identical-location duplicates.
    pub(crate) fn push_with_origin(
        &mut self,
        winner: RecoveryWinner,
        origin_block: u32,
        origin_offset: u32,
    ) -> Result<()> {
        ensure!(!self.poisoned, "external recovery builder requires restart");
        self.buffer.push(SortRecord {
            winner,
            origin_block,
            origin_offset,
        });
        if self.buffer.len() == self.limit {
            self.poisoned = true;
            self.spill()?;
            self.poisoned = false;
        }
        Ok(())
    }

    fn spill(&mut self) -> Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        self.buffer.sort_unstable_by_key(key);
        let mut out = self.workspace.create(&self.workspace.run(0, self.runs))?;
        for winner in &self.buffer {
            write_record(&mut out, *winner)?;
        }
        out.flush()?;
        self.runs = self
            .runs
            .checked_add(1)
            .context("external recovery run count overflow")?;
        self.buffer.clear();
        Ok(())
    }

    /// Releases the collection buffer. Subsequent merging and duplicate
    /// validation are explicitly sliced through `ExternalWinnerMerge::step`.
    pub(crate) fn finish(mut self) -> Result<ExternalWinnerMerge> {
        ensure!(!self.poisoned, "external recovery builder requires restart");
        self.spill()?;
        if self.runs == 0 {
            self.workspace.create(&self.workspace.run(0, 0))?.flush()?;
            self.runs = 1;
        }
        Ok(ExternalWinnerMerge {
            workspace: self.workspace,
            pass: 0,
            runs: self.runs,
            pair: 0,
            merge: None,
            reduce: None,
            result: None,
            poisoned: false,
        })
    }
}

struct PairMerge {
    left: BufReader<File>,
    right: BufReader<File>,
    out: BufWriter<File>,
    a: Option<SortRecord>,
    b: Option<SortRecord>,
}

struct Reduce {
    input: BufReader<File>,
    out: BufWriter<File>,
    winner: Option<SortRecord>,
    previous: Option<SortRecord>,
    count: u64,
}

/// At most two input runs and one output are open at a time. Each step unit
/// merges/reduces one record, or performs one constant-size file transition.
pub(crate) struct ExternalWinnerMerge {
    workspace: Arc<Workspace>,
    pass: u32,
    runs: u64,
    pair: u64,
    merge: Option<PairMerge>,
    reduce: Option<Reduce>,
    result: Option<Arc<FileWinnerIndex>>,
    poisoned: bool,
}

impl ExternalWinnerMerge {
    pub(crate) fn step(&mut self, record_budget: usize) -> Result<bool> {
        ensure!(
            record_budget > 0,
            "external recovery merge budget must be positive"
        );
        ensure!(!self.poisoned, "external recovery merge requires restart");
        let result = self.step_inner(record_budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn step_inner(&mut self, budget: usize) -> Result<bool> {
        for _ in 0..budget {
            if self.result.is_some() {
                return Ok(true);
            }
            if let Some(reduce) = &mut self.reduce {
                if let Some(next) = read_record(&mut reduce.input)? {
                    if let Some(previous) = reduce.previous {
                        ensure!(
                            key(&previous) <= key(&next),
                            "external recovery run is unordered"
                        );
                        if previous.logical_id == next.logical_id
                            && previous.version == next.version
                        {
                            if previous != next {
                                if let Ok((_, object)) = unpack_object_granule_id(next.logical_id) {
                                    bail!(
                                        "duplicate committed object version {} for object id {}",
                                        next.version,
                                        object
                                    );
                                }
                                bail!(
                                    "duplicate committed version {} for logical id {}",
                                    next.version,
                                    next.logical_id
                                );
                            }
                        }
                    }
                    if reduce
                        .winner
                        .is_some_and(|winner| winner.logical_id != next.logical_id)
                    {
                        write_record(&mut reduce.out, reduce.winner.unwrap())?;
                        reduce.count += 1;
                        reduce.winner = None;
                    }
                    if reduce.winner.is_none() {
                        reduce.winner = Some(next);
                    }
                    reduce.previous = Some(next);
                } else {
                    if let Some(winner) = reduce.winner.take() {
                        write_record(&mut reduce.out, winner)?;
                        reduce.count += 1;
                    }
                    reduce.out.flush()?;
                    let file = File::open(self.workspace.path.join("winners"))?;
                    self.result = Some(Arc::new(FileWinnerIndex {
                        file: Mutex::new(file),
                        count: reduce.count,
                        _workspace: self.workspace.clone(),
                    }));
                    self.reduce = None;
                    std::fs::remove_file(self.workspace.run(self.pass, 0))?;
                }
                continue;
            }
            if self.runs == 1 {
                self.reduce = Some(Reduce {
                    input: reader(&self.workspace.run(self.pass, 0))?,
                    out: self
                        .workspace
                        .create(&self.workspace.path.join("winners"))?,
                    winner: None,
                    previous: None,
                    count: 0,
                });
                continue;
            }
            if let Some(merge) = &mut self.merge {
                let take_left = match (merge.a, merge.b) {
                    (Some(a), Some(b)) => key(&a) <= key(&b),
                    (Some(_), None) => true,
                    (None, Some(_)) => false,
                    (None, None) => {
                        merge.out.flush()?;
                        self.merge = None;
                        std::fs::remove_file(self.workspace.run(self.pass, self.pair * 2))?;
                        std::fs::remove_file(self.workspace.run(self.pass, self.pair * 2 + 1))?;
                        self.pair += 1;
                        continue;
                    }
                };
                if take_left {
                    write_record(&mut merge.out, merge.a.unwrap())?;
                    merge.a = read_record(&mut merge.left)?;
                } else {
                    write_record(&mut merge.out, merge.b.unwrap())?;
                    merge.b = read_record(&mut merge.right)?;
                }
                continue;
            }
            let pairs = self.runs.div_ceil(2);
            if self.pair == pairs {
                self.pass = self
                    .pass
                    .checked_add(1)
                    .context("external recovery merge pass overflow")?;
                self.runs = pairs;
                self.pair = 0;
                continue;
            }
            let left_path = self.workspace.run(self.pass, self.pair * 2);
            let out_path = self.workspace.run(self.pass + 1, self.pair);
            if self.pair * 2 + 1 == self.runs {
                std::fs::rename(left_path, out_path)?;
                self.pair += 1;
                continue;
            }
            let mut left = reader(&left_path)?;
            let mut right = reader(&self.workspace.run(self.pass, self.pair * 2 + 1))?;
            let a = read_record(&mut left)?;
            let b = read_record(&mut right)?;
            self.merge = Some(PairMerge {
                left,
                right,
                a,
                b,
                out: self.workspace.create(&out_path)?,
            });
        }
        Ok(self.result.is_some())
    }

    pub(crate) fn index(&self) -> Option<Arc<FileWinnerIndex>> {
        if self.poisoned {
            None
        } else {
            self.result.clone()
        }
    }
}

/// Immutable external directory. An Arc shares this handle and its small file
/// mutex; no winner vector is cloned. Scratch lifetime follows the final Arc.
#[derive(Debug)]
pub(crate) struct FileWinnerIndex {
    file: Mutex<File>,
    count: u64,
    _workspace: Arc<Workspace>,
}

impl FileWinnerIndex {
    pub(crate) fn len(&self) -> u64 {
        self.count
    }

    fn lookup(&self, key: u64, strictly_after: bool) -> Result<Option<RecoveryWinner>> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| format_err!("external winner index mutex poisoned"))?;
        let mut low = 0;
        let mut high = self.count;
        // At most 64 comparisons for a u64-sized file, each one fixed record.
        while low < high {
            let mid = low + (high - low) / 2;
            file.seek(SeekFrom::Start(
                mid.checked_mul(RECORD_BYTES as u64)
                    .context("winner index offset overflow")?,
            ))?;
            let winner =
                read_record(&mut *file)?.context("winner index ended before declared count")?;
            if winner.logical_id < key || (strictly_after && winner.logical_id == key) {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low == self.count {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(
            low.checked_mul(RECORD_BYTES as u64)
                .context("winner index offset overflow")?,
        ))?;
        Ok(read_record(&mut *file)?.map(|record| record.winner))
    }

    pub(crate) fn get(&self, logical_id: u64) -> Result<Option<RecoveryWinner>> {
        Ok(self
            .lookup(logical_id, false)?
            .filter(|winner| winner.logical_id == logical_id))
    }
}

impl RecoveryWinnerIndex for FileWinnerIndex {
    fn next_after(&self, after: Option<u64>) -> Result<Option<RecoveryWinner>> {
        self.lookup(after.unwrap_or(0), after.is_some())
    }
}
