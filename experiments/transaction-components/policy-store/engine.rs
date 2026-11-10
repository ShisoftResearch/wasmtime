//! File-backed, single-writer policy experiment. See engine-notes.md.
use crate::types::{Candidate, IoStats, LogMode, ObjectSource, Record, Result, invalid};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

#[path = "engine/logging/mod.rs"]
mod logging;
use logging::LoggingPolicy;

fn images_complete(t: &Transaction) -> Result<bool> {
    if t.id == 0 {
        return Ok(t.targets.iter().all(|x| x.image.is_none()));
    }
    Ok(logging::select(t.mode)?.images_complete(&t.targets))
}
fn valid_image(s: &DiskStore, tx: u64, mode: LogMode, x: &Target, r: Record) -> Result<bool> {
    if tx == 0 {
        return Ok(false);
    }
    Ok(logging::select(mode)?.valid_image(s, tx, x, r))
}

const SIZE: u64 = 80;
const HOME: [u8; 8] = *b"PSTOREH3";
const JOURNAL: [u8; 8] = *b"PSTOREJ3";
const BEGIN: u64 = 1;
const TARGET: u64 = 2;
const IMAGE: u64 = 3;
const COMMIT: u64 = 4;
const DONE: u64 = 5;
const SNAP_BEGIN: u64 = 6;
const SNAP_ROW: u64 = 7;
const SNAP_END: u64 = 8;

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}
fn frame(magic: [u8; 8], words: [u64; 8]) -> [u8; 80] {
    let mut b = [0; 80];
    b[..8].copy_from_slice(&magic);
    for (i, w) in words.iter().enumerate() {
        b[8 + i * 8..16 + i * 8].copy_from_slice(&w.to_le_bytes());
    }
    let sum = checksum(&b[..72]);
    b[72..].copy_from_slice(&sum.to_le_bytes());
    b
}
fn decode(b: &[u8; 80], magic: [u8; 8]) -> Result<[u64; 8]> {
    if b[..8] != magic || checksum(&b[..72]) != u64::from_le_bytes(b[72..].try_into().unwrap()) {
        return Err(invalid("bad frame magic/checksum"));
    }
    let mut w = [0; 8];
    for i in 0..8 {
        w[i] = u64::from_le_bytes(b[8 + i * 8..16 + i * 8].try_into().unwrap());
    }
    Ok(w)
}
fn record(w: &[u64]) -> Record {
    Record {
        id: w[0],
        version: w[1],
        tx: w[2],
        fields: [w[3], w[4]],
    }
}
fn home(r: Record) -> [u64; 8] {
    [r.id, r.version, r.tx, r.fields[0], r.fields[1], 0, 0, 0]
}
fn mode_word(m: LogMode) -> u64 {
    match m {
        LogMode::Zero => 0,
        LogMode::Redo => 1,
        LogMode::Undo => 2,
    }
}
fn mode(w: u64) -> Result<LogMode> {
    match w {
        0 => Ok(LogMode::Zero),
        1 => Ok(LogMode::Redo),
        2 => Ok(LogMode::Undo),
        _ => Err(invalid("unknown mode")),
    }
}

// These are journal entries for one transaction, never a global object index.
#[derive(Clone)]
struct Target {
    offset: u64,
    id: u64,
    version: u64,
    image: Option<Record>,
}
struct Transaction {
    id: u64,
    mode: LogMode,
    count: u64,
    targets: Vec<Target>,
    committed: bool,
}

pub struct DiskStore {
    data: File,
    journal: File,
    accepted: BTreeSet<u64>,
    next_tx: u64,
    next_cut: u64,
    cuts: BTreeSet<u64>,
    stats: IoStats,
    crash_after: Option<usize>,
    quarantined: bool,
    recovering: bool,
}
impl DiskStore {
    pub fn create(dir: &Path, initial: &[Record]) -> Result<Self> {
        let mut ids = BTreeSet::new();
        for r in initial {
            if r.tx != 0 || !ids.insert(r.id) {
                return Err(invalid("initial records need unique IDs and tx=0"));
            }
        }
        fs::create_dir_all(dir)?;
        let data = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.join("home.v3"))?;
        let journal = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.join("journal.v3"))?;
        let mut s = Self::new(data, journal, None);
        s.sync(false)?;
        s.sync(true)?;
        // File creation durability requires the directory entry as well.
        File::open(dir)?.sync_all()?;
        s.stats.syncs += 1;
        s.step();
        s.append([BEGIN, 0, 0, initial.len() as u64, 0, 0, 0, 0], false)?;
        for r in initial {
            let off = s.data.metadata()?.len();
            s.append([TARGET, 0, off, r.id, r.version, 0, 0, 0], false)?;
            s.write_home(off, *r)?;
        }
        s.sync(false)?;
        s.append([COMMIT, 0, 0, 0, 0, 0, 0, 0], false)?;
        s.sync(true)?;
        s.append([DONE, 0, 0, 0, 0, 0, 0, 0], false)?;
        s.sync(true)?;
        s.accepted.insert(0);
        s.next_tx = 1;
        Ok(s)
    }
    fn new(data: File, journal: File, crash_after: Option<usize>) -> Self {
        Self {
            data,
            journal,
            accepted: BTreeSet::new(),
            next_tx: 0,
            next_cut: 1,
            cuts: BTreeSet::new(),
            stats: IoStats::default(),
            crash_after,
            quarantined: false,
            recovering: false,
        }
    }
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_with_crash(dir, None)
    }
    pub fn open_with_crash(dir: &Path, crash_after: Option<usize>) -> Result<Self> {
        let data = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("home.v3"))?;
        let journal = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("journal.v3"))?;
        let mut s = Self::new(data, journal, crash_after);
        s.recovering = true;
        s.recover()?;
        s.recovering = false;
        Ok(s)
    }
    pub fn stats(&self) -> IoStats {
        self.stats
    }
    pub fn reset_stats(&mut self) {
        self.stats = IoStats::default();
    }
    pub fn set_crash_after(&mut self, n: Option<usize>) {
        self.crash_after = n;
        self.stats.steps = 0;
    }
    fn step(&mut self) {
        self.stats.steps += 1;
        if self.crash_after == Some(self.stats.steps) {
            std::process::exit(86);
        }
    }
    fn healthy(&self) -> Result<()> {
        if self.quarantined {
            Err(invalid("store quarantined; reopen required"))
        } else {
            Ok(())
        }
    }
    fn sync(&mut self, journal: bool) -> Result<()> {
        if journal {
            self.journal.sync_data()?;
        } else {
            self.data.sync_data()?;
        }
        self.stats.syncs += 1;
        self.step();
        Ok(())
    }
    fn append(&mut self, w: [u64; 8], value: bool) -> Result<()> {
        self.journal.seek(SeekFrom::End(0))?;
        let b = frame(JOURNAL, w);
        // Account and hook each successful physical write, including short writes.
        let mut pos = 0;
        while pos < b.len() {
            let n = self.journal.write(&b[pos..])?;
            if n == 0 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            if value {
                self.stats.value_log_bytes += n as u64;
            } else {
                self.stats.metadata_log_bytes += n as u64;
            }
            if self.recovering {
                self.stats.recovery_bytes_written += n as u64;
            }
            pos += n;
            self.step();
        }
        Ok(())
    }
    fn write_home(&mut self, off: u64, r: Record) -> Result<()> {
        self.data.seek(SeekFrom::Start(off))?;
        let b = frame(HOME, home(r));
        let mut pos = 0;
        while pos < b.len() {
            let n = self.data.write(&b[pos..])?;
            if n == 0 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            self.stats.data_bytes_written += n as u64;
            if self.recovering {
                self.stats.recovery_bytes_written += n as u64;
            }
            pos += n;
            self.step();
        }
        Ok(())
    }
    fn read_frame(&mut self, journal: bool, off: u64) -> Result<[u64; 8]> {
        let result = self.read_frame_inner(journal, off);
        if result.is_err() {
            self.quarantined = true;
        }
        result
    }
    fn read_frame_inner(&mut self, journal: bool, off: u64) -> Result<[u64; 8]> {
        let f = if journal {
            &mut self.journal
        } else {
            &mut self.data
        };
        f.seek(SeekFrom::Start(off))?;
        let mut b = [0; 80];
        let mut pos = 0;
        while pos < b.len() {
            let n = f.read(&mut b[pos..])?;
            if n == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            pos += n;
            self.stats.bytes_read += n as u64;
        }
        let words = decode(&b, if journal { JOURNAL } else { HOME })?;
        if !journal && words[5..].iter().any(|x| *x != 0) {
            return Err(invalid("nonzero reserved home words"));
        }
        Ok(words)
    }
    fn winner(&mut self, id: u64) -> Result<Option<Candidate>> {
        self.healthy()?;
        self.winner_during_capture(id)
    }
    fn targets(&mut self, updates: &[(u64, [u64; 2])]) -> Result<Vec<Candidate>> {
        self.healthy()?;
        let mut ids = BTreeSet::new();
        let mut old = Vec::new();
        for (id, _) in updates {
            if !ids.insert(*id) {
                return Err(invalid("duplicate update ID"));
            }
            let c = self
                .winner(*id)?
                .ok_or_else(|| invalid("unknown update ID"))?;
            c.record
                .version
                .checked_add(1)
                .ok_or_else(|| invalid("version exhausted"))?;
            old.push(c);
        }
        Ok(old)
    }
    pub fn commit(&mut self, m: LogMode, updates: &[(u64, [u64; 2])]) -> Result<()> {
        self.transact(m, updates, true)
    }
    pub fn abort(&mut self, m: LogMode, updates: &[(u64, [u64; 2])]) -> Result<()> {
        self.transact(m, updates, false)
    }
    fn transact(&mut self, m: LogMode, updates: &[(u64, [u64; 2])], accept: bool) -> Result<()> {
        m.ensure_compiled()?;
        let policy = logging::select(m)?;
        let old = self.targets(updates)?;
        let tx = self.next_tx;
        self.next_tx = tx
            .checked_add(1)
            .ok_or_else(|| invalid("transaction IDs exhausted"))?;
        self.quarantined = true;
        let result = policy.transact(self, tx, &old, updates, accept);
        if result.is_ok() {
            if accept {
                self.accepted.insert(tx);
            }
            self.quarantined = false;
        }
        result
    }
    fn recover(&mut self) -> Result<()> {
        let len = self.journal.metadata()?.len();
        let complete = len / SIZE * SIZE;
        // Validate the complete prefix before changing files. Availability uses
        // this existing pass; it does not require a second journal scan.
        let mut active: Option<Transaction> = None;
        let mut snapshot: Option<(u64, u64, u64)> = None; // cut, start, rows
        let mut off = 0;
        while off < complete {
            let w = self.read_frame(true, off)?;
            match w[0] {
                BEGIN => {
                    let selected_mode = mode(w[2])?;
                    if w[1] == 0 {
                        if off != 0 || selected_mode != LogMode::Zero {
                            return Err(invalid("invalid initialization begin"));
                        }
                    } else {
                        selected_mode.ensure_compiled()?;
                    }
                    if active.is_some()
                        || snapshot.is_some()
                        || w[1] != self.next_tx
                        || w[4..].iter().any(|x| *x != 0)
                    {
                        return Err(invalid("invalid transaction begin"));
                    }
                    self.next_tx = w[1]
                        .checked_add(1)
                        .ok_or_else(|| invalid("transaction overflow"))?;
                    active = Some(Transaction {
                        id: w[1],
                        mode: selected_mode,
                        count: w[3],
                        targets: Vec::new(),
                        committed: false,
                    });
                }
                TARGET => {
                    let t = active
                        .as_mut()
                        .ok_or_else(|| invalid("target outside transaction"))?;
                    if t.id != w[1]
                        || t.committed
                        || t.targets.len() as u64 >= t.count
                        || w[2] % SIZE != 0
                        || (t.id == 0 && w[2] != t.targets.len() as u64 * SIZE)
                        || w[5..].iter().any(|x| *x != 0)
                        || t.targets.iter().any(|x| x.id == w[3] || x.offset == w[2])
                        || !images_complete(t)?
                    {
                        return Err(invalid("invalid target"));
                    }
                    t.targets.push(Target {
                        offset: w[2],
                        id: w[3],
                        version: w[4],
                        image: None,
                    });
                }
                IMAGE => {
                    let t = active
                        .as_mut()
                        .ok_or_else(|| invalid("image outside transaction"))?;
                    let x = t
                        .targets
                        .last_mut()
                        .ok_or_else(|| invalid("image without target"))?;
                    let r = record(&w[3..]);
                    if t.id != w[1]
                        || t.committed
                        || x.offset != w[2]
                        || x.id != r.id
                        || x.image.is_some()
                        || !valid_image(self, t.id, t.mode, x, r)?
                    {
                        return Err(invalid("invalid value image"));
                    }
                    x.image = Some(r);
                }
                COMMIT | DONE => {
                    let t = active
                        .as_mut()
                        .ok_or_else(|| invalid("decision outside transaction"))?;
                    if t.id != w[1] || w[2..].iter().any(|x| *x != 0) {
                        return Err(invalid("invalid decision"));
                    }
                    if w[0] == COMMIT {
                        if t.committed || t.targets.len() as u64 != t.count || !images_complete(t)?
                        {
                            return Err(invalid("incomplete committed transaction"));
                        }
                        t.committed = true;
                    } else {
                        if t.targets.len() as u64 != t.count || !images_complete(t)? {
                            return Err(invalid("incomplete finished transaction"));
                        }
                        let t = active.take().unwrap();
                        if t.committed {
                            self.accepted.insert(t.id);
                        }
                    }
                }
                SNAP_BEGIN => {
                    if active.is_some()
                        || snapshot.is_some()
                        || w[1] != self.next_cut
                        || w[2..].iter().any(|x| *x != 0)
                    {
                        return Err(invalid("invalid snapshot begin"));
                    }
                    snapshot = Some((w[1], off, 0));
                    self.next_cut = w[1]
                        .checked_add(1)
                        .ok_or_else(|| invalid("snapshot overflow"))?;
                }
                SNAP_ROW => {
                    let (cut, _, rows) = snapshot
                        .as_mut()
                        .ok_or_else(|| invalid("snapshot row outside capture"))?;
                    if w[1] != *cut || w[7] != 0 || !self.accepted.contains(&w[4]) {
                        return Err(invalid("invalid snapshot row"));
                    }
                    *rows += 1;
                }
                SNAP_END => {
                    let (cut, _, rows) = snapshot
                        .take()
                        .ok_or_else(|| invalid("snapshot end without begin"))?;
                    if w[1] != cut || w[2] != rows || w[3..].iter().any(|x| *x != 0) {
                        return Err(invalid("invalid snapshot end"));
                    }
                    self.cuts.insert(cut);
                }
                _ => return Err(invalid("unknown journal record")),
            }
            off += SIZE;
        }
        // Only an incomplete frame is a discardable tail. Validation above has
        // checked all recorded user policies, including finished transactions,
        // before any truncation or repair. Complete malformed records fail.
        if len != complete {
            self.journal.set_len(complete)?;
            self.step();
            self.sync(true)?;
        }
        if let Some((cut, start, _)) = snapshot {
            self.journal.set_len(start)?;
            self.step();
            self.sync(true)?;
            self.next_cut = cut;
        }
        if let Some(t) = active {
            self.repair(&t)?;
            // Incomplete preparation cannot be marked DONE by the strict parser.
            // Remove its journal suffix only after rollback is durable. A crash
            // during rollback repeats it from the same immutable before images.
            if !t.committed {
                let mut start = 0;
                while start < complete {
                    let w = self.read_frame(true, start)?;
                    if w[0] == BEGIN && w[1] == t.id {
                        break;
                    }
                    start += SIZE;
                }
                self.journal.set_len(start)?;
                self.step();
                self.sync(true)?;
                self.next_tx = t.id;
            } else {
                self.append([DONE, t.id, 0, 0, 0, 0, 0, 0], false)?;
                self.sync(true)?;
                self.accepted.insert(t.id);
            }
        }
        if !self.accepted.contains(&0) {
            return Err(invalid("initialization was not accepted"));
        }
        // Validate all remaining home frames, including obsolete versions. Never
        // silently skip corrupt or missing authoritative data.
        if self.data.metadata()?.len() % SIZE != 0 {
            return Err(invalid("partial home record"));
        }
        let mut p = 0;
        while p < self.data.metadata()?.len() {
            self.read_frame(false, p)?;
            p += SIZE;
        }
        // Check every accepted target, including transactions already DONE.
        // Later undo transactions may legitimately have overwritten that slot.
        let journal_len = self.journal.metadata()?.len();
        for off in (0..journal_len).step_by(SIZE as usize) {
            let w = self.read_frame(true, off)?;
            if w[0] == TARGET && self.accepted.contains(&w[1]) {
                let r = record(&self.read_frame(false, w[2])?);
                if r.id != w[3] || r.version < w[4] || !self.accepted.contains(&r.tx) {
                    return Err(invalid("accepted target missing authoritative data"));
                }
            }
        }
        Ok(())
    }
    fn repair(&mut self, t: &Transaction) -> Result<()> {
        if t.id == 0 {
            return self.repair_initialization(t);
        }
        logging::select(t.mode)?.repair(self, t)
    }
    // Bootstrap is common initialization, never a call into the zero policy.
    fn repair_initialization(&mut self, t: &Transaction) -> Result<()> {
        if !t.committed {
            return Err(invalid("initialization was not accepted"));
        }
        for x in &t.targets {
            let r = record(&self.read_frame(false, x.offset)?);
            if r.id != x.id || r.version != x.version || r.tx != 0 {
                return Err(invalid("accepted initialization missing home data"));
            }
        }
        Ok(())
    }
    pub fn capture_e(&mut self) -> Result<u64> {
        self.healthy()?;
        let cut = self.next_cut;
        let next = cut
            .checked_add(1)
            .ok_or_else(|| invalid("snapshot IDs exhausted"))?;
        self.quarantined = true;
        let result = (|| {
            self.append([SNAP_BEGIN, cut, 0, 0, 0, 0, 0, 0], false)?;
            let mut rows = 0;
            // Repeated winner scans avoid any global or capture-local ID map.
            let len = self.data.metadata()?.len();
            for off in (0..len).step_by(SIZE as usize) {
                let r = record(&self.read_frame(false, off)?);
                if self.accepted.contains(&r.tx)
                    && self
                        .winner_during_capture(r.id)?
                        .is_some_and(|c| c.offset == off)
                {
                    self.append(
                        [
                            SNAP_ROW,
                            cut,
                            r.id,
                            r.version,
                            r.tx,
                            r.fields[0],
                            r.fields[1],
                            0,
                        ],
                        false,
                    )?;
                    rows += 1;
                }
            }
            self.append([SNAP_END, cut, rows, 0, 0, 0, 0, 0], false)?;
            self.sync(true)?;
            self.cuts.insert(cut);
            self.next_cut = next;
            Ok(cut)
        })();
        if result.is_ok() {
            self.quarantined = false;
        }
        result
    }
    fn winner_during_capture(&mut self, id: u64) -> Result<Option<Candidate>> {
        // Internal read while quarantined for capture; no external calls may
        // observe this state under the exclusive &mut borrow.
        let mut best: Option<Candidate> = None;
        let len = self.data.metadata()?.len();
        if len % SIZE != 0 {
            self.quarantined = true;
            return Err(invalid("partial home frame"));
        }
        for off in (0..len).step_by(SIZE as usize) {
            let r = record(&self.read_frame(false, off)?);
            self.stats.records_scanned += 1;
            if r.id == id
                && self.accepted.contains(&r.tx)
                && best.is_none_or(|c| {
                    (r.version, r.tx, off) > (c.record.version, c.record.tx, c.offset)
                })
            {
                best = Some(Candidate {
                    offset: off,
                    record: r,
                });
            }
        }
        Ok(best)
    }
    pub fn read_e(&mut self, cut: u64, id: u64) -> Result<Option<Record>> {
        self.healthy()?;
        if !self.cuts.contains(&cut) {
            return Err(invalid("unknown or incomplete E cut"));
        }
        let len = self.journal.metadata()?.len();
        let mut found = None;
        for off in (0..len).step_by(SIZE as usize) {
            let w = self.read_frame(true, off)?;
            if w[0] == SNAP_ROW && w[1] == cut && w[2] == id {
                found = Some(record(&w[2..]));
            }
        }
        Ok(found)
    }
}
impl ObjectSource for DiskStore {
    fn scan(&mut self, visitor: &mut dyn FnMut(Candidate) -> Result<()>) -> Result<()> {
        self.healthy()?;
        let len = self.data.metadata()?.len();
        if len % SIZE != 0 {
            self.quarantined = true;
            return Err(invalid("partial home frame"));
        }
        for off in (0..len).step_by(SIZE as usize) {
            let w = match self.read_frame(false, off) {
                Ok(w) => w,
                Err(e) => {
                    self.quarantined = true;
                    return Err(e);
                }
            };
            self.stats.records_scanned += 1;
            let r = record(&w);
            if self.accepted.contains(&r.tx) {
                visitor(Candidate {
                    offset: off,
                    record: r,
                })?;
            }
        }
        Ok(())
    }
    fn read_at(&mut self, offset: u64) -> Result<Record> {
        self.healthy()?;
        if offset % SIZE != 0 {
            return Err(invalid("unaligned offset"));
        }
        let w = match self.read_frame(false, offset) {
            Ok(w) => w,
            Err(e) => {
                self.quarantined = true;
                return Err(e);
            }
        };
        let r = record(&w);
        if !self.accepted.contains(&r.tx) {
            return Err(invalid("unaccepted home version"));
        }
        Ok(r)
    }
    fn quiescent(&self) -> bool {
        !self.quarantined
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SERIAL: AtomicUsize = AtomicUsize::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "policy-engine-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
        fn copy(&self) -> Self {
            let out = Self::new();
            for name in ["home.v3", "journal.v3"] {
                fs::copy(self.0.join(name), out.0.join(name)).unwrap();
            }
            out
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn initial() -> [Record; 2] {
        [
            Record {
                id: 1,
                version: 0,
                tx: 0,
                fields: [100, 2],
            },
            Record {
                id: 2,
                version: 0,
                tx: 0,
                fields: [200, 1],
            },
        ]
    }
    fn check(s: &mut DiskStore, new: bool) {
        assert_eq!(
            s.winner(1).unwrap().unwrap().record.fields,
            if new { [101, 3] } else { [100, 2] }
        );
        assert_eq!(
            s.winner(2).unwrap().unwrap().record.fields,
            if new { [201, 4] } else { [200, 1] }
        );
        assert_eq!(s.read_e(1, 1).unwrap().unwrap().fields, [100, 2]);
        assert_eq!(s.read_e(1, 2).unwrap().unwrap().fields, [200, 1]);
    }
    #[test]
    fn unavailable_modes_reject_api_and_complete_history_before_mutation() {
        for m in [LogMode::Zero, LogMode::Redo, LogMode::Undo] {
            if LogMode::compiled().contains(&m) {
                continue;
            }
            let dir = Temp::new();
            let mut s = DiskStore::create(&dir.0, &initial()).unwrap();
            let before_home = fs::read(dir.0.join("home.v3")).unwrap();
            let before_journal = fs::read(dir.0.join("journal.v3")).unwrap();
            let next_tx = s.next_tx;
            for accept in [false, true] {
                let err = s.transact(m, &[(1, [101, 3])], accept).unwrap_err();
                assert!(err.to_string().contains("not compiled"));
                assert_eq!(s.next_tx, next_tx);
                assert!(s.quiescent());
                assert_eq!(fs::read(dir.0.join("home.v3")).unwrap(), before_home);
                assert_eq!(fs::read(dir.0.join("journal.v3")).unwrap(), before_journal);
            }
            drop(s);
            // Empty user transactions exercise mode availability independently
            // of value-image rules, for both finished and unfinished histories.
            for finished in [false, true] {
                for committed in [false, true] {
                    let history = dir.copy();
                    let mut j = OpenOptions::new()
                        .append(true)
                        .open(history.0.join("journal.v3"))
                        .unwrap();
                    j.write_all(&frame(JOURNAL, [BEGIN, 1, mode_word(m), 0, 0, 0, 0, 0]))
                        .unwrap();
                    if committed {
                        j.write_all(&frame(JOURNAL, [COMMIT, 1, 0, 0, 0, 0, 0, 0]))
                            .unwrap();
                    }
                    if finished {
                        j.write_all(&frame(JOURNAL, [DONE, 1, 0, 0, 0, 0, 0, 0]))
                            .unwrap();
                        // A subsequent available unfinished transaction must not
                        // hide the disabled mode in the finished prefix.
                        j.write_all(&frame(
                            JOURNAL,
                            [
                                BEGIN,
                                2,
                                mode_word(LogMode::default_for_build()),
                                0,
                                0,
                                0,
                                0,
                                0,
                            ],
                        ))
                        .unwrap();
                    }
                    j.write_all(b"partial tail must survive rejection").unwrap();
                    drop(j);
                    let before = fs::read(history.0.join("journal.v3")).unwrap();
                    let err = DiskStore::open(&history.0).err().unwrap();
                    assert!(err.to_string().contains("not compiled"));
                    assert_eq!(fs::read(history.0.join("journal.v3")).unwrap(), before);
                    assert_eq!(fs::read(history.0.join("home.v3")).unwrap(), before_home);
                }
            }
        }
    }
    #[test]
    fn initialization_cannot_masquerade_as_an_uncompiled_user_policy() {
        let dir = Temp::new();
        drop(DiskStore::create(&dir.0, &initial()).unwrap());
        for m in [LogMode::Redo, LogMode::Undo] {
            let copy = dir.copy();
            let mut j = OpenOptions::new()
                .write(true)
                .open(copy.0.join("journal.v3"))
                .unwrap();
            j.write_all(&frame(JOURNAL, [BEGIN, 0, mode_word(m), 2, 0, 0, 0, 0]))
                .unwrap();
            drop(j);
            let before = fs::read(copy.0.join("journal.v3")).unwrap();
            assert!(DiskStore::open(&copy.0).is_err());
            assert_eq!(fs::read(copy.0.join("journal.v3")).unwrap(), before);
        }
    }
    #[test]
    fn mixed_modes_snapshots_and_accounting() {
        let dir = Temp::new();
        let mut s = DiskStore::create(&dir.0, &initial()).unwrap();
        assert_eq!(s.capture_e().unwrap(), 1);
        for &m in LogMode::compiled() {
            s.reset_stats();
            s.commit(m, &[(1, [101, 3]), (2, [201, 4])]).unwrap();
            assert_eq!(
                s.stats().value_log_bytes,
                if m == LogMode::Zero { 0 } else { 160 }
            );
            assert_eq!(s.stats().data_bytes_written, 160);
            check(&mut s, true);
            s.abort(m, &[(1, [999, 999]), (2, [999, 999])]).unwrap();
            check(&mut s, true);
            drop(s);
            s = DiskStore::open(&dir.0).unwrap();
            check(&mut s, true);
        }
        let cut = s.capture_e().unwrap();
        assert_eq!(s.read_e(cut, 1).unwrap().unwrap().fields, [101, 3]);
        assert!(s.read_e(cut, 999).unwrap().is_none());
        assert!(
            s.commit(LogMode::default_for_build(), &[(9, [0, 0])])
                .is_err()
        );
        assert!(
            s.commit(LogMode::default_for_build(), &[(1, [0, 0]), (1, [0, 0])])
                .is_err()
        );
        assert!(s.quiescent());
    }
    #[test]
    fn partial_tail_and_missing_committed_data() {
        let dir = Temp::new();
        let mut s = DiskStore::create(&dir.0, &initial()).unwrap();
        s.commit(LogMode::default_for_build(), &[(1, [101, 3])])
            .unwrap();
        drop(s);
        OpenOptions::new()
            .append(true)
            .open(dir.0.join("journal.v3"))
            .unwrap()
            .write_all(b"partial")
            .unwrap();
        drop(DiskStore::open(&dir.0).unwrap());
        OpenOptions::new()
            .write(true)
            .open(dir.0.join("home.v3"))
            .unwrap()
            .set_len(0)
            .unwrap();
        assert!(DiskStore::open(&dir.0).is_err());
        let dir = Temp::new();
        drop(DiskStore::create(&dir.0, &initial()).unwrap());
        let mut j = OpenOptions::new()
            .write(true)
            .open(dir.0.join("journal.v3"))
            .unwrap();
        j.seek(SeekFrom::Start(8)).unwrap();
        j.write_all(&[255]).unwrap();
        drop(j);
        assert!(DiskStore::open(&dir.0).is_err());
    }
    #[test]
    #[cfg(feature = "logging-undo")]
    fn torn_undo_home_is_restored_and_read_failure_quarantines() {
        let dir = Temp::new();
        let mut s = DiskStore::create(&dir.0, &initial()).unwrap();
        let old = initial()[0];
        s.append([BEGIN, 1, 2, 1, 0, 0, 0, 0], false).unwrap();
        s.append([TARGET, 1, 0, 1, 1, 0, 0, 0], false).unwrap();
        s.append(
            [
                IMAGE,
                1,
                0,
                old.id,
                old.version,
                old.tx,
                old.fields[0],
                old.fields[1],
            ],
            true,
        )
        .unwrap();
        s.sync(true).unwrap();
        s.data.seek(SeekFrom::Start(0)).unwrap();
        s.data.write_all(b"torn overwrite").unwrap();
        s.data.sync_data().unwrap();
        drop(s);
        let mut s = DiskStore::open(&dir.0).unwrap();
        assert_eq!(s.winner(1).unwrap().unwrap().record, old);
        s.data.seek(SeekFrom::Start(0)).unwrap();
        s.data.write_all(b"corruption").unwrap();
        assert!(s.read_at(0).is_err());
        assert!(!s.quiescent());
        assert!(s.abort(LogMode::default_for_build(), &[]).is_err());
        assert!(s.capture_e().is_err());
    }
    // Dedicated subprocess entry: exit(86) must never terminate the test runner.
    #[test]
    #[ignore = "subprocess harness invoked by engine interruption tests"]
    fn crash_worker() {
        let Some(dir) = std::env::var_os("POLICY_ENGINE_CHILD_DIR") else {
            return;
        };
        let n = std::env::var("POLICY_ENGINE_CHILD_STEP")
            .unwrap()
            .parse()
            .unwrap();
        let phase = std::env::var("POLICY_ENGINE_CHILD_PHASE").unwrap();
        if phase == "recover" {
            DiskStore::open_with_crash(Path::new(&dir), Some(n)).unwrap();
            return;
        }
        let m = LogMode::parse(&std::env::var("POLICY_ENGINE_CHILD_MODE").unwrap()).unwrap();
        let mut s = DiskStore::open(Path::new(&dir)).unwrap();
        s.set_crash_after(Some(n));
        if phase == "capture" {
            s.capture_e().unwrap();
        } else if phase == "commit" {
            s.commit(m, &[(1, [101, 3]), (2, [201, 4])]).unwrap();
        } else {
            s.abort(m, &[(1, [101, 3]), (2, [201, 4])]).unwrap();
        }
    }
    fn child(dir: &Temp, m: LogMode, phase: &str, n: usize) {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "engine::tests::crash_worker", "--ignored"])
            .env("POLICY_ENGINE_CHILD_DIR", &dir.0)
            .env("POLICY_ENGINE_CHILD_MODE", m.name())
            .env("POLICY_ENGINE_CHILD_PHASE", phase)
            .env("POLICY_ENGINE_CHILD_STEP", n.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86), "{m:?} {phase} step {n}");
    }
    #[test]
    fn every_capture_boundary_and_partial_e_recovery() {
        let baseline = Temp::new();
        let mut s = DiskStore::create(&baseline.0, &initial()).unwrap();
        assert_eq!(s.capture_e().unwrap(), 1);
        s.commit(
            LogMode::default_for_build(),
            &[(1, [101, 3]), (2, [201, 4])],
        )
        .unwrap();
        let expected = [
            s.winner(1).unwrap().unwrap().record,
            s.winner(2).unwrap().unwrap().record,
        ];
        drop(s);
        let trial = baseline.copy();
        let mut s = DiskStore::open(&trial.0).unwrap();
        s.reset_stats();
        assert_eq!(s.capture_e().unwrap(), 2);
        let steps = s.stats().steps;
        drop(s);
        for n in 1..=steps {
            let crashed = baseline.copy();
            child(&crashed, LogMode::default_for_build(), "capture", n);
            let probe = crashed.copy();
            let mut s = DiskStore::open(&probe.0).unwrap();
            let repair_steps = s.stats().steps;
            let published = s.read_e(2, 1).is_ok();
            assert_eq!(published, n >= steps - 1); // END write, then sync
            drop(s);
            for r in 0..=repair_steps {
                let interrupted = crashed.copy();
                if r > 0 {
                    child(&interrupted, LogMode::default_for_build(), "recover", r);
                }
                let mut s = DiskStore::open(&interrupted.0).unwrap();
                check(&mut s, true); // Existing E and live values survive.
                for record in expected {
                    if published {
                        assert_eq!(s.read_e(2, record.id).unwrap(), Some(record));
                    } else {
                        assert!(s.read_e(2, record.id).is_err());
                    }
                }
                let next = s.capture_e().unwrap();
                assert_eq!(next, if published { 3 } else { 2 });
                s.commit(
                    LogMode::default_for_build(),
                    &[(1, [999, 9]), (2, [888, 8])],
                )
                .unwrap();
                drop(s);
                let mut s = DiskStore::open(&interrupted.0).unwrap();
                for record in expected {
                    assert_eq!(s.read_e(next, record.id).unwrap(), Some(record));
                }
                for record in initial() {
                    assert_eq!(s.read_e(1, record.id).unwrap(), Some(record));
                }
            }
        }
    }
    #[test]
    fn every_write_sync_crash_and_repeated_recovery() {
        for &m in LogMode::compiled() {
            for phase in ["commit", "abort"] {
                let baseline = Temp::new();
                let mut s = DiskStore::create(&baseline.0, &initial()).unwrap();
                s.capture_e().unwrap();
                drop(s);
                let trial = baseline.copy();
                let mut s = DiskStore::open(&trial.0).unwrap();
                s.reset_stats();
                if phase == "commit" {
                    s.commit(m, &[(1, [101, 3]), (2, [201, 4])]).unwrap();
                } else {
                    s.abort(m, &[(1, [101, 3]), (2, [201, 4])]).unwrap();
                }
                let steps = s.stats().steps;
                drop(s);
                for n in 1..=steps {
                    let crashed = baseline.copy();
                    child(&crashed, m, phase, n);
                    let recovered = crashed.copy();
                    let mut s = DiskStore::open(&recovered.0).unwrap();
                    let repair_steps = s.stats().steps;
                    let new = s.winner(1).unwrap().unwrap().record.fields == [101, 3];
                    if phase == "abort" {
                        assert!(!new);
                    }
                    check(&mut s, new);
                    drop(s);
                    for r in 1..=repair_steps {
                        let interrupted = crashed.copy();
                        child(&interrupted, m, "recover", r);
                        // Interrupt the same repair again at its first remaining
                        // write/sync if repair has not already finished.
                        let probe = interrupted.copy();
                        let p = DiskStore::open(&probe.0).unwrap();
                        if p.stats().steps > 0 {
                            child(&interrupted, m, "recover", 1);
                        }
                        let mut s = DiskStore::open(&interrupted.0).unwrap();
                        check(&mut s, new);
                    }
                }
            }
        }
    }
}
