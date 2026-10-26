//! Fixed-record external sorting for object bases, publications and redirects.
//! Numeric run names and two-way merging keep RAM and open-file counts bounded.
use super::external_index::Workspace;
use super::*;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

pub(super) fn read<const N: usize>(input: &mut impl Read) -> Result<Option<[u8; N]>> {
    let mut bytes = [0; N];
    if input.read(&mut bytes[..1])? == 0 {
        return Ok(None);
    }
    input
        .read_exact(&mut bytes[1..])
        .context("truncated external object record")?;
    ensure!(
        crc32fast::hash(&bytes[..N - 4]) == u32::from_le_bytes(bytes[N - 4..].try_into().unwrap()),
        "external object record checksum mismatch"
    );
    Ok(Some(bytes))
}

pub(super) fn seal<const N: usize>(mut bytes: [u8; N]) -> [u8; N] {
    let crc = crc32fast::hash(&bytes[..N - 4]);
    bytes[N - 4..].copy_from_slice(&crc.to_le_bytes());
    bytes
}

pub(super) struct RecordSorter<const N: usize> {
    buffer: Vec<[u8; N]>,
    limit: usize,
    runs: u64,
    workspace: Arc<Workspace>,
    poisoned: bool,
}

impl<const N: usize> RecordSorter<N> {
    pub(super) fn new(parent: &Path, limit: usize) -> Result<Self> {
        ensure!(
            N >= 4 && limit > 0 && limit <= 1_048_576,
            "invalid external object sort budget"
        );
        Ok(Self {
            buffer: Vec::with_capacity(limit),
            limit,
            runs: 0,
            workspace: Workspace::new(parent)?,
            poisoned: false,
        })
    }
    pub(super) fn push(&mut self, bytes: [u8; N]) -> Result<()> {
        ensure!(!self.poisoned, "external object sorter requires restart");
        self.buffer.push(seal(bytes));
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
        self.buffer.sort_unstable();
        let mut file = self.workspace.create(&self.workspace.run(0, self.runs))?;
        for bytes in &self.buffer {
            file.write_all(bytes)?;
        }
        file.flush()?;
        self.runs = self
            .runs
            .checked_add(1)
            .context("external object run count overflow")?;
        self.buffer.clear();
        Ok(())
    }
    pub(super) fn finish(mut self) -> Result<RecordMerge<N>> {
        ensure!(!self.poisoned, "external object sorter requires restart");
        self.spill()?;
        if self.runs == 0 {
            self.workspace.create(&self.workspace.run(0, 0))?.flush()?;
            self.runs = 1;
        }
        Ok(RecordMerge {
            workspace: self.workspace,
            pass: 0,
            pair: 0,
            runs: self.runs,
            merging: None,
            poisoned: false,
        })
    }
}

struct Pair<const N: usize> {
    left: BufReader<File>,
    right: BufReader<File>,
    out: BufWriter<File>,
    a: Option<[u8; N]>,
    b: Option<[u8; N]>,
}

pub(super) struct RecordMerge<const N: usize> {
    workspace: Arc<Workspace>,
    pass: u32,
    pair: u64,
    runs: u64,
    merging: Option<Pair<N>>,
    poisoned: bool,
}

impl<const N: usize> RecordMerge<N> {
    pub(super) fn step(&mut self, work: usize) -> Result<bool> {
        ensure!(
            work > 0 && !self.poisoned,
            "invalid external merge budget/state"
        );
        let result = self.step_inner(work);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn step_inner(&mut self, work: usize) -> Result<bool> {
        for _ in 0..work {
            if self.runs == 1 {
                return Ok(true);
            }
            if let Some(pair) = &mut self.merging {
                let left = match (pair.a, pair.b) {
                    (Some(a), Some(b)) => a <= b,
                    (Some(_), None) => true,
                    (None, Some(_)) => false,
                    (None, None) => {
                        pair.out.flush()?;
                        self.merging = None;
                        std::fs::remove_file(self.workspace.run(self.pass, self.pair * 2))?;
                        std::fs::remove_file(self.workspace.run(self.pass, self.pair * 2 + 1))?;
                        self.pair += 1;
                        continue;
                    }
                };
                if left {
                    pair.out.write_all(&pair.a.unwrap())?;
                    pair.a = read(&mut pair.left)?;
                } else {
                    pair.out.write_all(&pair.b.unwrap())?;
                    pair.b = read(&mut pair.right)?;
                }
                continue;
            }
            if self.pair == self.runs.div_ceil(2) {
                self.pass = self
                    .pass
                    .checked_add(1)
                    .context("external merge pass overflow")?;
                self.runs = self.runs.div_ceil(2);
                self.pair = 0;
                continue;
            }
            let output = self.workspace.run(self.pass + 1, self.pair);
            let left = self.workspace.run(self.pass, self.pair * 2);
            if self.pair * 2 + 1 == self.runs {
                std::fs::rename(left, output)?;
                self.pair += 1;
                continue;
            }
            let mut left = BufReader::with_capacity(4096, File::open(left)?);
            let mut right = BufReader::with_capacity(
                4096,
                File::open(self.workspace.run(self.pass, self.pair * 2 + 1))?,
            );
            self.merging = Some(Pair {
                a: read(&mut left)?,
                b: read(&mut right)?,
                left,
                right,
                out: self.workspace.create(&output)?,
            });
        }
        Ok(self.runs == 1)
    }
    pub(super) fn into_reader(self) -> Result<SortedRecords<N>> {
        ensure!(
            self.runs == 1 && !self.poisoned,
            "external merge is incomplete"
        );
        Ok(SortedRecords {
            reader: BufReader::with_capacity(4096, File::open(self.workspace.run(self.pass, 0))?),
            _workspace: self.workspace,
        })
    }
}

pub(super) struct SortedRecords<const N: usize> {
    reader: BufReader<File>,
    _workspace: Arc<Workspace>,
}
impl<const N: usize> SortedRecords<N> {
    pub(super) fn next(&mut self) -> Result<Option<[u8; N]>> {
        read(&mut self.reader)
    }
    pub(super) fn into_file(self) -> (File, Arc<Workspace>) {
        (self.reader.into_inner(), self._workspace)
    }
}
