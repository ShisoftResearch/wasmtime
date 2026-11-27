//! Serialized mapped persistence test profile (not a CPU simulator).
//! Scratch mmap bytes remain ordinary production bytes. Only this independent
//! shadow decides what survives a cut; no write hook or host msync is involved.
//! The backing may grow while attached (`resize`), never shrink.
use super::*;
use std::collections::BTreeMap;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;

// Only active scopes pay for identity lookup and registry locking. Publication
// and removal are ordered under the registry mutex, including concurrent tests.
static ACTIVE: AtomicBool = AtomicBool::new(false);
type Identity = (u64, u64);
fn identity(file: &File) -> Result<Identity> {
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Failure {
    Before,
    After,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Flush { offset: usize, len: usize },
    FenceData,
    FenceAll,
}
struct Word {
    offset: usize,
    bytes: Vec<u8>,
    stamp: u64,
}
struct State {
    owner: ThreadId,
    durable: Vec<u8>,
    stamps: Vec<u64>,
    pending: Vec<Word>,
    clock: u64,
    trace: Vec<Event>,
    fail: Option<(usize, Failure)>,
    cut: bool,
}
impl State {
    fn check(&self) -> Result<()> {
        ensure!(
            self.owner == std::thread::current().id(),
            "persistence simulation requires serialized owner thread"
        );
        ensure!(
            !self.cut,
            "simulated power loss: abandon execution before recovery"
        );
        Ok(())
    }
    fn begin(&mut self, kind: Event) -> Result<bool> {
        self.check()?;
        self.trace.push(kind);
        if let Some((event, failure)) = self.fail {
            if event == self.trace.len() {
                if matches!(failure, Failure::Before) {
                    self.cut = true;
                    bail!("simulated failure before persistence request");
                }
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn end(&mut self, lost_ack: bool) -> Result<()> {
        if lost_ack {
            self.cut = true;
            bail!("simulated lost persistence acknowledgement");
        }
        Ok(())
    }
    fn drain(&mut self, index: usize) -> Result<()> {
        ensure!(
            index < self.pending.len(),
            "pending word index out of bounds"
        );
        let word = self.pending.swap_remove(index);
        // An older outstanding writeback must never resurrect overwritten data.
        if word.stamp >= self.stamps[word.offset / 8] {
            self.durable[word.offset..word.offset + word.bytes.len()].copy_from_slice(&word.bytes);
            self.stamps[word.offset / 8] = word.stamp;
        }
        Ok(())
    }
}
fn registry() -> &'static Mutex<BTreeMap<Identity, State>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<Identity, State>>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

pub(crate) struct Controller {
    file: File,
    key: Identity,
}
impl Controller {
    /// # Safety
    /// Caller must serialize ALL mapped access on this thread for this backing,
    /// including borrowed reads and aliases, until this controller is dropped.
    /// Attach only after seed creation and its checkpoint have completed.
    pub(crate) unsafe fn attach(path: &Path) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)?;
        let key = identity(&file)?;
        let durable = std::fs::read(path)?;
        ensure!(
            !durable.is_empty(),
            "simulation requires preallocated backing"
        );
        let mut registry = registry().lock().unwrap();
        ensure!(!registry.contains_key(&key), "backing already attached");
        registry.insert(
            key,
            State {
                owner: std::thread::current().id(),
                stamps: vec![0; durable.len().div_ceil(8)],
                durable,
                pending: Vec::new(),
                clock: 0,
                trace: Vec::new(),
                fail: None,
                cut: false,
            },
        );
        ACTIVE.store(true, Ordering::Release);
        Ok(Self { file, key })
    }
    pub(crate) fn arm(&self, event: usize, failure: Failure) {
        assert!(event > 0);
        let mut registry = registry().lock().unwrap();
        let s = registry.get_mut(&self.key).unwrap();
        s.check().unwrap();
        s.trace.clear();
        s.fail = Some((event, failure));
    }
    pub(crate) fn events(&self) -> usize {
        registry().lock().unwrap()[&self.key].trace.len()
    }
    pub(crate) fn trace(&self) -> Vec<Event> {
        registry().lock().unwrap()[&self.key].trace.clone()
    }
    pub(crate) fn pending_words(&self) -> usize {
        registry().lock().unwrap()[&self.key].pending.len()
    }
    pub(crate) fn drain_word(&self, index: usize) -> Result<()> {
        let mut registry = registry().lock().unwrap();
        let s = registry.get_mut(&self.key).unwrap();
        ensure!(
            s.owner == std::thread::current().id(),
            "wrong simulation owner"
        );
        s.drain(index)
    }
    /// Spontaneous eviction samples current mapped bytes, never a saved flush
    /// buffer. The ordinary-access serialization contract of attach still holds.
    pub(crate) fn evict_word(&self, mapping: &FileBackedMapping, offset: usize) -> Result<()> {
        ensure!(
            identity(&mapping.inner.file)? == self.key,
            "wrong eviction backing"
        );
        let memory = mapping.inner.memory.read();
        let mut registry = registry().lock().unwrap();
        let s = registry.get_mut(&self.key).unwrap();
        s.check()?;
        ensure!(
            offset % 8 == 0 && offset < memory.len(),
            "invalid eviction word"
        );
        ensure!(
            memory.len() == s.durable.len(),
            "simulation mapping resized"
        );
        let count = (memory.len() - offset).min(8);
        // SAFETY: bounds/remap lock plus attach's serialized-access contract.
        let bytes = unsafe {
            core::slice::from_raw_parts(
                memory.as_non_null().cast::<u8>().as_ptr().add(offset),
                count,
            )
        }
        .to_vec();
        s.clock += 1;
        s.pending.push(Word {
            offset,
            bytes,
            stamp: s.clock,
        });
        s.drain(s.pending.len() - 1)
    }
    /// Linux /proc check also detects separately opened and borrowed read maps.
    /// External processes are excluded by the single-execution-context contract.
    pub(crate) fn restore(&self) -> Result<()> {
        let maps = std::fs::read_to_string("/proc/self/maps")?;
        for line in maps.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.len() < 5 {
                continue;
            }
            let Some((major, minor)) = fields[3].split_once(':') else {
                continue;
            };
            let major = u64::from_str_radix(major, 16)?;
            let minor = u64::from_str_radix(minor, 16)?;
            let dev = (minor & 0xff)
                | ((major & 0xfff) << 8)
                | ((minor & !0xff) << 12)
                | ((major & !0xfff) << 32);
            ensure!(
                (dev, fields[4].parse::<u64>()?) != self.key,
                "cannot restore with live mapped aliases"
            );
        }
        let mut registry = registry().lock().unwrap();
        let s = registry.get_mut(&self.key).unwrap();
        ensure!(
            s.owner == std::thread::current().id(),
            "wrong simulation owner"
        );
        ensure!(
            self.file.metadata()?.len() == s.durable.len() as u64,
            "simulation backing resized"
        );
        self.file.write_all_at(&s.durable, 0)?;
        self.file.sync_all()?;
        s.pending.clear();
        s.cut = false;
        s.fail = None;
        s.trace.clear();
        Ok(())
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        let mut registry = registry().lock().unwrap();
        registry.remove(&self.key);
        if registry.is_empty() {
            ACTIVE.store(false, Ordering::Release);
        }
    }
}

/// Called by `FileBackedMapping::remap_len` before it resizes an attached
/// backing. Growth is modelled as durable at once: `remap_len` extends the
/// file (its tail reads as zero) and ends with `sync_all` before it returns,
/// so the shadow gains a zero tail now. Shrinking is refused. If the remap
/// then fails, the shadow stays longer than the file and `restore` refuses.
pub(super) fn resize(mapping: &FileBackedMapping, new_len: usize) -> Result<()> {
    if !ACTIVE.load(Ordering::Acquire) {
        return Ok(());
    }
    let key = identity(&mapping.inner.file)?;
    let mut registry = registry().lock().unwrap();
    let Some(s) = registry.get_mut(&key) else {
        return Ok(());
    };
    s.check()?;
    ensure!(
        new_len >= s.durable.len(),
        "persistence simulation does not support shrinking while attached"
    );
    s.durable.resize(new_len, 0);
    s.stamps.resize(new_len.div_ceil(8), 0);
    Ok(())
}
/// Records a flush of `offset..offset + len` in the trace, but persists only
/// `dirty`, the lines stored to since they were last flushed. If a store were
/// ever left unrecorded in the dirty set, cut tests would lose it.
pub(super) fn flush(
    mapping: &FileBackedMapping,
    memory: SendSyncPtr<[u8]>,
    offset: usize,
    len: usize,
    dirty: &[core::ops::Range<usize>],
) -> Option<Result<()>> {
    if !ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    let key = match identity(&mapping.inner.file) {
        Ok(key) => key,
        Err(e) => return Some(Err(e)),
    };
    let mut registry = registry().lock().unwrap();
    let s = registry.get_mut(&key)?;
    Some((|| {
        ensure!(
            memory.len() == s.durable.len(),
            "simulation mapping resized"
        );
        let lost_ack = s.begin(Event::Flush { offset, len })?;
        if len != 0 {
            s.clock += 1;
        }
        for range in dirty {
            let start = range.start;
            let end = range.end.min(memory.len());
            for at in (start..end).step_by(8) {
                let count = (end - at).min(8);
                // SAFETY: caller holds remap lock and range is bounded; unsafe
                // attach contract excludes concurrent ordinary/atomic writes.
                let bytes = unsafe {
                    core::slice::from_raw_parts(
                        memory.as_non_null().cast::<u8>().as_ptr().add(at),
                        count,
                    )
                }
                .to_vec();
                s.pending.push(Word {
                    offset: at,
                    bytes,
                    stamp: s.clock,
                });
            }
        }
        s.end(lost_ack)
    })())
}
pub(super) fn fence(mapping: &FileBackedMapping, kind: Event) -> Option<Result<()>> {
    if !ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    let key = match identity(&mapping.inner.file) {
        Ok(key) => key,
        Err(e) => return Some(Err(e)),
    };
    let mut registry = registry().lock().unwrap();
    let s = registry.get_mut(&key)?;
    Some((|| {
        let lost_ack = s.begin(kind)?;
        // Serialized profile: all queued requests precede this fence.
        while !s.pending.is_empty() {
            s.drain(s.pending.len() - 1)?;
        }
        s.end(lost_ack)
    })())
}

#[cfg(test)]
mod tests;
