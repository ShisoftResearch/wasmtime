use crate::addressing::{Addressing, GcRelocation, RelocationRequirements};
use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

pub type Result<T> = io::Result<T>;
pub(crate) fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
const RECORD_SIZE: u64 = 64;
const EXTENT_SHIFT: u32 = if cfg!(feature = "small-test-extents") {
    8
} else {
    32
};
pub const EXTENT_BYTES: u64 = 1u64 << EXTENT_SHIFT;
const OBJECT_MAGIC: &[u8; 8] = b"OFFSET01";
const CHECKPOINT_MAGIC: &[u8; 8] = b"OGCCP001";

/// Encoded storage address: extent number in the high word, byte offset in the low word.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Location(pub u64);
impl Location {
    pub fn checked(raw: u64) -> Result<Self> {
        let value = Self(raw);
        if value.extent() == 0 || value.byte() % RECORD_SIZE != 0 {
            return Err(invalid("invalid direct offset"));
        }
        Ok(value)
    }
    fn new(extent: u64, byte: u64) -> Result<Self> {
        if extent == 0 || extent > u64::MAX >> EXTENT_SHIFT {
            return Err(invalid("extent or offset exhausted"));
        }
        Self::checked(
            (extent << EXTENT_SHIFT)
                .checked_add(byte)
                .ok_or_else(|| invalid("offset namespace exhausted"))?,
        )
    }
    pub fn extent(self) -> u64 {
        self.0 >> EXTENT_SHIFT
    }
    pub fn byte(self) -> u64 {
        self.0 & (EXTENT_BYTES - 1)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Record {
    pub identity: u64,
    pub value: i64,
    pub references: [u64; 2],
}
#[derive(Clone, Copy, Debug)]
pub struct InitialNode {
    pub value: i64,
    pub references: [Option<usize>; 2],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RootKind {
    Local,
    OperandStack,
    Register,
    Host,
}
struct RootCell {
    value: Cell<u64>,
    kind: RootKind,
}
/// A live writable reference slot, registered independently of object lookup.
/// Clones share a slot; `duplicate_root` creates a distinct alias to rewrite.
#[derive(Clone)]
pub struct Root {
    cell: Rc<RootCell>,
    owner: Weak<()>,
}
impl Root {
    pub fn raw_reference(&self) -> u64 {
        self.cell.value.get()
    }
    pub fn kind(&self) -> RootKind {
        self.cell.kind
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Checkpoint {
    extent: u64,
    sequence: u64,
    records: u64,
    pub(crate) durable: BTreeMap<u64, u64>,
    pub(crate) retained: BTreeMap<u64, Vec<u64>>,
}
/// Collector input is a complete traced graph and its proposed destinations.
/// The destination map is temporary and is discarded before mutators resume.
pub struct CopyPlan {
    pub(crate) records: Vec<(Location, Record)>,
    pub(crate) destinations: BTreeMap<Location, Location>,
    #[cfg(feature = "address-offset")]
    pub(crate) roots: Checkpoint,
    #[cfg(feature = "address-offset")]
    pub(crate) live: Vec<u64>,
}
pub(crate) struct RootChanges {
    pub roots: Checkpoint,
    pub live: Vec<u64>,
}
pub struct PreparedCopy {
    pub(crate) records: Vec<Record>,
    pub(crate) root_changes: Option<RootChanges>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Stats {
    pub direct_reads: u64,
    pub recovery_records_scanned: u64,
    pub gc_records_read: u64,
    pub bytes_written: u64,
    pub syncs: u64,
    pub steps: usize,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GcReport {
    pub copied_objects: usize,
    pub removed_extents: usize,
    pub rewritten_live_slots: usize,
    pub rewritten_field_references: usize,
}

/// Single-writer file store. A mutable borrow is the collector safepoint.
/// All usable host references are Root cells; external read-only roots must be
/// supplied to `collect_with_read_only_roots` and cannot move in offset mode.
pub struct GraphStore<A: Addressing> {
    directory: PathBuf,
    _lock: File,
    policy: A,
    checkpoint: Checkpoint,
    identity: Rc<()>,
    live: Vec<Weak<RootCell>>,
    stats: Stats,
    fail_after: Option<usize>,
    exit_on_failure: bool,
    poisoned: bool,
}

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, b| {
        (h ^ *b as u64).wrapping_mul(0x100000001b3)
    })
}
fn push(bytes: &mut Vec<u8>, word: u64) {
    bytes.extend_from_slice(&word.to_le_bytes());
}
fn word(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}
fn record_bytes(record: Record) -> Vec<u8> {
    let mut bytes = OBJECT_MAGIC.to_vec();
    for w in [
        record.identity,
        record.value as u64,
        record.references[0],
        record.references[1],
        0,
        0,
    ] {
        push(&mut bytes, w);
    }
    let sum = checksum(&bytes);
    push(&mut bytes, sum);
    bytes
}
fn decode_record(bytes: &[u8; 64]) -> Result<Record> {
    if &bytes[..8] != OBJECT_MAGIC
        || checksum(&bytes[..56]) != word(&bytes[56..])
        || bytes[40..56].iter().any(|b| *b != 0)
        || word(&bytes[8..16]) == 0
    {
        return Err(invalid("invalid object framing"));
    }
    Ok(Record {
        identity: word(&bytes[8..16]),
        value: word(&bytes[16..24]) as i64,
        references: [word(&bytes[24..32]), word(&bytes[32..40])],
    })
}
fn checkpoint_bytes<A: Addressing>(checkpoint: &Checkpoint) -> Vec<u8> {
    let mut payload = Vec::new();
    for w in [
        A::TAG,
        EXTENT_BYTES,
        checkpoint.extent,
        checkpoint.sequence,
        checkpoint.records,
        checkpoint.durable.len() as u64,
        checkpoint.retained.len() as u64,
    ] {
        push(&mut payload, w);
    }
    for (name, reference) in &checkpoint.durable {
        push(&mut payload, *name);
        push(&mut payload, *reference);
    }
    for (cut, roots) in &checkpoint.retained {
        push(&mut payload, *cut);
        push(&mut payload, roots.len() as u64);
        for root in roots {
            push(&mut payload, *root);
        }
    }
    let mut bytes = CHECKPOINT_MAGIC.to_vec();
    push(&mut bytes, payload.len() as u64);
    bytes.extend_from_slice(&payload);
    let sum = checksum(&bytes);
    push(&mut bytes, sum);
    bytes
}
fn decode_checkpoint<A: Addressing>(payload: &[u8]) -> Result<Checkpoint> {
    let mut words = payload.chunks_exact(8);
    if !words.remainder().is_empty() {
        return Err(invalid("misaligned checkpoint"));
    }
    let mut next = || {
        words
            .next()
            .map(word)
            .ok_or_else(|| invalid("short checkpoint"))
    };
    if next()? != A::TAG {
        return Err(invalid("addressing policy mismatch"));
    }
    if next()? != EXTENT_BYTES {
        return Err(invalid("extent layout mismatch"));
    }
    let extent = next()?;
    Location::new(extent, 0)?;
    let sequence = next()?;
    let records = next()?;
    Location::new(
        extent,
        records
            .saturating_sub(1)
            .checked_mul(RECORD_SIZE)
            .ok_or_else(|| invalid("record count overflow"))?,
    )?;
    let durable_count = next()?;
    let retained_count = next()?;
    let mut durable = BTreeMap::new();
    let mut retained = BTreeMap::new();
    for _ in 0..durable_count {
        let name = next()?;
        let reference = next()?;
        if reference == 0 || durable.insert(name, reference).is_some() {
            return Err(invalid("invalid durable root"));
        }
    }
    for _ in 0..retained_count {
        let cut = next()?;
        let count = next()?;
        let mut roots = Vec::new();
        for _ in 0..count {
            let r = next()?;
            if r == 0 {
                return Err(invalid("null retained root"));
            }
            roots.push(r);
        }
        if retained.insert(cut, roots).is_some() {
            return Err(invalid("duplicate retained cut"));
        }
    }
    if words.next().is_some() {
        return Err(invalid("trailing checkpoint data"));
    }
    Ok(Checkpoint {
        extent,
        sequence,
        records,
        durable,
        retained,
    })
}

impl<A: Addressing> GraphStore<A> {
    fn new(directory: PathBuf, lock: File, checkpoint: Checkpoint) -> Self {
        Self {
            directory,
            _lock: lock,
            policy: A::default(),
            checkpoint,
            identity: Rc::new(()),
            live: Vec::new(),
            stats: Stats::default(),
            fail_after: None,
            exit_on_failure: false,
            poisoned: false,
        }
    }
    fn heap_path(&self, extent: u64) -> PathBuf {
        self.directory.join(format!("heap-{extent}"))
    }
    fn step(&mut self) -> Result<()> {
        self.stats.steps += 1;
        if self.fail_after == Some(self.stats.steps) {
            self.poisoned = true;
            if self.exit_on_failure {
                std::process::exit(86);
            }
            return Err(io::Error::new(io::ErrorKind::Interrupted, "injected crash"));
        }
        Ok(())
    }
    fn write(&mut self, file: &mut File, bytes: &[u8]) -> Result<()> {
        for chunk in bytes.chunks(32) {
            let mut remaining = chunk;
            while !remaining.is_empty() {
                let count = file.write(remaining)?;
                if count == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                remaining = &remaining[count..];
                self.stats.bytes_written += count as u64;
                self.step()?;
            }
        }
        Ok(())
    }
    fn sync(&mut self, file: &File) -> Result<()> {
        file.sync_all()?;
        self.stats.syncs += 1;
        self.step()
    }
    fn sync_directory(&mut self) -> Result<()> {
        let f = File::open(&self.directory)?;
        self.sync(&f)
    }
    fn healthy(&self) -> Result<()> {
        if self.poisoned {
            return Err(invalid("reopen required after incomplete operation"));
        }
        Ok(())
    }
    pub fn stats(&self) -> Stats {
        self.stats
    }
    pub fn reset_stats(&mut self) {
        self.stats = Stats::default();
    }
    pub fn resident_object_entries(&self) -> usize {
        self.policy.resident_entries()
    }
    /// Inject a failure after a physical write, flush, rename, deletion or root patch.
    pub fn set_crash_after(&mut self, step: usize, exit_process: bool) {
        self.stats.steps = 0;
        self.fail_after = Some(step);
        self.exit_on_failure = exit_process;
    }
    pub fn create(path: &Path, nodes: &[InitialNode], roots: &[(u64, usize)]) -> Result<Self> {
        Location::new(
            1,
            (nodes.len() as u64)
                .saturating_sub(1)
                .checked_mul(RECORD_SIZE)
                .ok_or_else(|| invalid("record count overflow"))?,
        )?;
        for node in nodes {
            if node.references.iter().flatten().any(|i| *i >= nodes.len()) {
                return Err(invalid("invalid initial edge"));
            }
        }
        let mut checkpoint = Checkpoint {
            extent: 1,
            sequence: 1,
            records: nodes.len() as u64,
            ..Default::default()
        };
        for (name, index) in roots {
            if *index >= nodes.len() {
                return Err(invalid("invalid initial root"));
            }
            let reference = A::encode(
                *index as u64 + 1,
                Location::new(1, *index as u64 * RECORD_SIZE)?,
            );
            if checkpoint.durable.insert(*name, reference).is_some() {
                return Err(invalid("duplicate root name"));
            }
        }
        fs::create_dir(path)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path.join("lock"))?;
        lock.try_lock()?;
        let mut store = Self::new(path.to_owned(), lock, checkpoint);
        let mut initial_records = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            let mut references = [0; 2];
            for (target, index) in references.iter_mut().zip(node.references) {
                if let Some(index) = index {
                    *target = A::encode(
                        index as u64 + 1,
                        Location::new(1, index as u64 * RECORD_SIZE)?,
                    );
                }
            }
            let record = Record {
                identity: i as u64 + 1,
                value: node.value,
                references,
            };
            initial_records.push(record);
            store
                .policy
                .install(record.identity, Location::new(1, i as u64 * RECORD_SIZE)?)?;
        }
        store.write_records(1, &initial_records)?;
        store.sync_directory()?;
        let mut journal = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path.join("journal"))?;
        let bytes = checkpoint_bytes::<A>(&store.checkpoint);
        store.write(&mut journal, &bytes)?;
        store.sync(&journal)?;
        store.sync_directory()?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        store.sync(&File::open(parent)?)?;
        Ok(store)
    }
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_failure(path, None, false)
    }
    pub fn open_with_failure(
        path: &Path,
        failure: Option<usize>,
        exit_process: bool,
    ) -> Result<Self> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path.join("lock"))?;
        lock.try_lock()?;
        let bytes = fs::read(path.join("journal"))?;
        let mut offset = 0usize;
        let mut last = None;
        let mut last_sequence = 0;
        while offset < bytes.len() {
            if bytes.len() - offset < 16 {
                break;
            }
            if &bytes[offset..offset + 8] != CHECKPOINT_MAGIC {
                return Err(invalid("invalid checkpoint magic"));
            }
            let payload = usize::try_from(word(&bytes[offset + 8..offset + 16]))
                .map_err(|_| invalid("checkpoint overflow"))?;
            let end = offset
                .checked_add(24)
                .and_then(|n| n.checked_add(payload))
                .ok_or_else(|| invalid("checkpoint overflow"))?;
            if end > bytes.len() {
                break;
            }
            if checksum(&bytes[offset..end - 8]) != word(&bytes[end - 8..end]) {
                // A final append can retain its length but lose payload bytes.
                // Validate the previous complete graph before repairing it.
                if end == bytes.len() && last.is_some() {
                    break;
                }
                return Err(invalid("checkpoint checksum mismatch"));
            }
            let checkpoint = decode_checkpoint::<A>(&bytes[offset + 16..end - 8])?;
            if checkpoint.sequence <= last_sequence {
                return Err(invalid("nonmonotonic checkpoint"));
            }
            last_sequence = checkpoint.sequence;
            last = Some(checkpoint);
            offset = end;
        }
        let checkpoint = last.ok_or_else(|| invalid("no committed checkpoint"))?;
        let mut store = Self::new(path.to_owned(), lock, checkpoint);
        store.fail_after = failure;
        store.exit_on_failure = exit_process;
        store.rebuild_policy()?;
        let roots = store.persistent_root_values();
        store.trace(&roots, true)?;
        // Validation precedes every recovery mutation.
        let journal = OpenOptions::new().write(true).open(path.join("journal"))?;
        if offset != bytes.len() {
            journal.set_len(offset as u64)?;
            store.step()?;
        }
        // A complete frame found after process death may still be dirty in
        // page cache. Stabilize its authority before deleting any old extent.
        store.sync(&journal)?;
        store.remove_obsolete_extents()?;
        if path.join("journal.next").exists() {
            fs::remove_file(path.join("journal.next"))?;
            store.step()?;
            store.sync_directory()?;
        }
        Ok(store)
    }
    fn write_records(&mut self, first_extent: u64, records: &[Record]) -> Result<()> {
        const PER_EXTENT: usize = (EXTENT_BYTES / RECORD_SIZE) as usize;
        if records.is_empty() {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.heap_path(first_extent))?;
            return self.sync(&file);
        }
        for (index, chunk) in records.chunks(PER_EXTENT).enumerate() {
            let extent = first_extent
                .checked_add(index as u64)
                .ok_or_else(|| invalid("extent exhausted"))?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.heap_path(extent))?;
            for record in chunk {
                self.write(&mut file, &record_bytes(*record))?;
            }
            self.sync(&file)?;
        }
        Ok(())
    }
    fn owns_extent(&self, extent: u64) -> bool {
        let last = Location::new(
            self.checkpoint.extent,
            self.checkpoint.records.saturating_sub(1) * RECORD_SIZE,
        )
        .expect("validated checkpoint")
        .extent();
        (self.checkpoint.extent..=last).contains(&extent)
    }
    fn rebuild_policy(&mut self) -> Result<()> {
        self.policy = A::default();
        let mut index = 0;
        // Extents are direct fixed-size address ranges, not an object directory.
        while index < self.checkpoint.records || index == 0 {
            let location = Location::new(self.checkpoint.extent, index * RECORD_SIZE)?;
            let mut file = File::open(self.heap_path(location.extent()))?;
            let count = (self.checkpoint.records - index).min(EXTENT_BYTES / RECORD_SIZE);
            if file.metadata()?.len() != count * RECORD_SIZE {
                return Err(invalid("partial committed extent"));
            }
            for _ in 0..count {
                let mut data = [0; 64];
                file.read_exact(&mut data)?;
                let record = decode_record(&data)?;
                self.policy.install(
                    record.identity,
                    Location::new(self.checkpoint.extent, index * RECORD_SIZE)?,
                )?;
                index += 1;
                self.stats.recovery_records_scanned += 1;
            }
            if count == 0 {
                break;
            }
        }
        Ok(())
    }
    fn read_location(&mut self, location: Location, recovery: bool, gc: bool) -> Result<Record> {
        let start = self.checkpoint.extent << EXTENT_SHIFT;
        let bytes = self.checkpoint.records * RECORD_SIZE;
        if location.0 < start || location.0 - start >= bytes {
            return Err(invalid("stale extent reference"));
        }
        let mut file = File::open(self.heap_path(location.extent()))?;
        file.seek(SeekFrom::Start(location.byte()))?;
        let mut bytes = [0; 64];
        file.read_exact(&mut bytes)?;
        if recovery {
            self.stats.recovery_records_scanned += 1;
        } else if gc {
            self.stats.gc_records_read += 1;
        } else {
            self.stats.direct_reads += 1;
        }
        decode_record(&bytes)
    }
    fn trace(&mut self, roots: &[u64], recovery: bool) -> Result<BTreeMap<Location, Record>> {
        let mut queue: VecDeque<_> = roots.iter().copied().filter(|r| *r != 0).collect();
        let mut records = BTreeMap::new();
        while let Some(reference) = queue.pop_front() {
            let location = self.policy.locate(reference)?;
            if records.contains_key(&location) {
                continue;
            }
            let record = self.read_location(location, recovery, !recovery)?;
            queue.extend(record.references.into_iter().filter(|r| *r != 0));
            records.insert(location, record);
        }
        Ok(records)
    }
    fn persistent_root_values(&self) -> Vec<u64> {
        self.checkpoint
            .durable
            .values()
            .copied()
            .chain(self.checkpoint.retained.values().flatten().copied())
            .collect()
    }
    fn bind(&mut self, reference: u64, kind: RootKind) -> Root {
        let cell = Rc::new(RootCell {
            value: Cell::new(reference),
            kind,
        });
        self.live.push(Rc::downgrade(&cell));
        Root {
            cell,
            owner: Rc::downgrade(&self.identity),
        }
    }
    fn reference(&self, root: &Root) -> Result<u64> {
        self.healthy()?;
        if !Weak::ptr_eq(&root.owner, &Rc::downgrade(&self.identity)) {
            return Err(invalid("reference belongs to another store"));
        }
        Ok(root.raw_reference())
    }
    pub fn root(&mut self, name: u64, kind: RootKind) -> Result<Root> {
        self.healthy()?;
        let reference = *self
            .checkpoint
            .durable
            .get(&name)
            .ok_or_else(|| invalid("unknown durable root"))?;
        Ok(self.bind(reference, kind))
    }
    pub fn retained_root(&mut self, cut: u64, index: usize, kind: RootKind) -> Result<Root> {
        self.healthy()?;
        let reference = *self
            .checkpoint
            .retained
            .get(&cut)
            .and_then(|r| r.get(index))
            .ok_or_else(|| invalid("unknown retained root"))?;
        Ok(self.bind(reference, kind))
    }
    pub fn duplicate_root(&mut self, root: &Root, kind: RootKind) -> Result<Root> {
        let reference = self.reference(root)?;
        Ok(self.bind(reference, kind))
    }
    pub fn read(&mut self, root: &Root) -> Result<Record> {
        let reference = self.reference(root)?;
        self.read_reference(reference)
    }
    /// Embedding API for an explicitly enumerated read-only external root.
    pub fn read_reference(&mut self, reference: u64) -> Result<Record> {
        self.healthy()?;
        let location = self.policy.locate(reference)?;
        self.read_location(location, false, false)
    }
    pub fn child(&mut self, root: &Root, index: usize, kind: RootKind) -> Result<Option<Root>> {
        let record = self.read(root)?;
        let reference = *record
            .references
            .get(index)
            .ok_or_else(|| invalid("invalid field index"))?;
        Ok((reference != 0).then(|| self.bind(reference, kind)))
    }
    fn publish(&mut self, mut checkpoint: Checkpoint) -> Result<()> {
        checkpoint.sequence = self
            .checkpoint
            .sequence
            .checked_add(1)
            .ok_or_else(|| invalid("checkpoint sequence exhausted"))?;
        let mut journal = OpenOptions::new()
            .append(true)
            .open(self.directory.join("journal"))?;
        self.write(&mut journal, &checkpoint_bytes::<A>(&checkpoint))?;
        self.sync(&journal)?;
        self.checkpoint = checkpoint;
        Ok(())
    }
    pub fn set_durable_root(&mut self, name: u64, root: Option<&Root>) -> Result<()> {
        self.healthy()?;
        let value = root.map(|r| self.reference(r)).transpose()?;
        let mut checkpoint = self.checkpoint.clone();
        if let Some(value) = value {
            checkpoint.durable.insert(name, value);
        } else {
            checkpoint.durable.remove(&name);
        }
        self.poisoned = true;
        self.publish(checkpoint)?;
        self.poisoned = false;
        Ok(())
    }
    pub fn retain(&mut self, cut: u64, roots: &[&Root]) -> Result<()> {
        self.healthy()?;
        if self.checkpoint.retained.contains_key(&cut) {
            return Err(invalid("retained cut already exists"));
        }
        let values = roots
            .iter()
            .map(|root| self.reference(root))
            .collect::<Result<Vec<_>>>()?;
        let mut checkpoint = self.checkpoint.clone();
        checkpoint.retained.insert(cut, values);
        self.poisoned = true;
        self.publish(checkpoint)?;
        self.poisoned = false;
        Ok(())
    }
    pub fn release_retained(&mut self, cut: u64) -> Result<()> {
        self.healthy()?;
        let mut checkpoint = self.checkpoint.clone();
        if checkpoint.retained.remove(&cut).is_none() {
            return Err(invalid("unknown retained cut"));
        }
        self.poisoned = true;
        self.publish(checkpoint)?;
        self.poisoned = false;
        Ok(())
    }
    pub fn collect(&mut self) -> Result<GcReport> {
        self.collect_with_read_only_roots(&[])
    }
    pub fn collect_with_read_only_roots(&mut self, external: &[u64]) -> Result<GcReport> {
        self.healthy()?;
        if A::REQUIREMENTS == RelocationRequirements::RewriteAtSafepoint
            && external.iter().any(|r| *r != 0)
        {
            return Err(invalid("moving offset GC requires writable external roots"));
        }
        let cells: Vec<_> = self.live.iter().filter_map(Weak::upgrade).collect();
        self.live.retain(|root| root.strong_count() != 0);
        let mut roots = self.persistent_root_values();
        roots.extend(cells.iter().map(|c| c.value.get()));
        roots.extend_from_slice(external);
        let records = self.trace(&roots, false)?;
        let next_extent = self.next_extent()?;
        let mut destinations = BTreeMap::new();
        for (index, location) in records.keys().enumerate() {
            destinations.insert(
                *location,
                Location::new(next_extent, index as u64 * RECORD_SIZE)?,
            );
        }
        let plan = CopyPlan {
            records: records.into_iter().collect(),
            destinations,
            #[cfg(feature = "address-offset")]
            roots: self.checkpoint.clone(),
            #[cfg(feature = "address-offset")]
            live: cells.iter().map(|c| c.value.get()).collect(),
        };
        let prepared = A::Relocator::prepare(&plan)?;
        let mut next_policy = A::default();
        for (record, location) in prepared.records.iter().zip(plan.destinations.values()) {
            next_policy.install(record.identity, *location)?;
        }
        let mut checkpoint = prepared
            .root_changes
            .as_ref()
            .map_or_else(|| self.checkpoint.clone(), |changes| changes.roots.clone());
        checkpoint.extent = next_extent;
        checkpoint.records = prepared.records.len() as u64;
        let mut report = GcReport {
            copied_objects: prepared.records.len(),
            ..Default::default()
        };
        report.rewritten_field_references = plan
            .records
            .iter()
            .zip(&prepared.records)
            .map(|((_, a), b)| {
                a.references
                    .iter()
                    .zip(b.references)
                    .filter(|(a, b)| **a != *b)
                    .count()
            })
            .sum();
        self.poisoned = true;
        self.write_records(next_extent, &prepared.records)?;
        self.sync_directory()?;
        // A complete graph is durable before any durable root can select it.
        self.publish(checkpoint)?;
        // Process-local roots are changed under the same safepoint. A failed
        // operation is quarantined; a crash drops RAM and recovers durable roots.
        if let Some(changes) = prepared.root_changes {
            for (cell, value) in cells.iter().zip(changes.live) {
                cell.value.set(value);
                report.rewritten_live_slots += 1;
                self.step()?;
            }
        }
        self.policy = next_policy;
        report.removed_extents = self.remove_obsolete_extents()?;
        self.compact_journal()?;
        self.poisoned = false;
        Ok(report)
    }
    fn next_extent(&self) -> Result<u64> {
        let mut maximum = self.checkpoint.extent;
        for entry in fs::read_dir(&self.directory)? {
            let name = entry?.file_name();
            if let Some(number) = name
                .to_str()
                .and_then(|n| n.strip_prefix("heap-"))
                .and_then(|n| n.parse::<u64>().ok())
            {
                maximum = maximum.max(number);
            }
        }
        let next = maximum
            .checked_add(1)
            .ok_or_else(|| invalid("extent exhausted"))?;
        Location::new(next, 0)?;
        Ok(next)
    }
    fn remove_obsolete_extents(&mut self) -> Result<usize> {
        let mut paths = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            if let Some(number) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("heap-"))
                .and_then(|n| n.parse::<u64>().ok())
            {
                if !self.owns_extent(number) {
                    paths.push(entry.path());
                }
            }
        }
        paths.sort();
        let count = paths.len();
        for path in paths {
            fs::remove_file(path)?;
            self.step()?;
        }
        self.sync_directory()?;
        Ok(count)
    }
    fn compact_journal(&mut self) -> Result<()> {
        let temporary = self.directory.join("journal.next");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        self.write(&mut file, &checkpoint_bytes::<A>(&self.checkpoint))?;
        self.sync(&file)?;
        fs::rename(&temporary, self.directory.join("journal"))?;
        self.step()?;
        self.sync_directory()
    }
}

impl<A: Addressing> Drop for GraphStore<A> {
    fn drop(&mut self) {
        // Release explicitly: an unrelated fork before exec can temporarily
        // inherit this open-file description even though the descriptor is
        // close-on-exec. Closing only our copy can otherwise delay unlock.
        let _ = self._lock.unlock();
    }
}
