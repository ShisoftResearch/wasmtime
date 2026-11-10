//! Redo policy: owns write ordering, image rules and unfinished recovery.
use super::*;
pub(super) struct Policy;
impl LoggingPolicy for Policy {
    fn transact(
        &self,
        s: &mut DiskStore,
        tx: u64,
        old: &[Candidate],
        updates: &[(u64, [u64; 2])],
        accept: bool,
    ) -> Result<()> {
        s.append(
            [
                BEGIN,
                tx,
                mode_word(LogMode::Redo),
                old.len() as u64,
                0,
                0,
                0,
                0,
            ],
            false,
        )?;
        let mut targets = Vec::new();
        let base = s.data.metadata()?.len();
        for (i, c) in old.iter().enumerate() {
            let off = base + (i as u64) * SIZE;
            let new = Record {
                id: c.record.id,
                version: c.record.version + 1,
                tx,
                fields: updates[i].1,
            };
            s.append([TARGET, tx, off, new.id, new.version, 0, 0, 0], false)?;
            let r = new;
            s.append(
                [
                    IMAGE,
                    tx,
                    off,
                    r.id,
                    r.version,
                    r.tx,
                    r.fields[0],
                    r.fields[1],
                ],
                true,
            )?;
            targets.push((off, new));
        }
        s.sync(true)?;
        if accept {
            s.append([COMMIT, tx, 0, 0, 0, 0, 0, 0], false)?;
            s.sync(true)?;
            for (off, r) in &targets {
                s.write_home(*off, *r)?;
            }
            s.sync(false)?;
        }
        s.append([DONE, tx, 0, 0, 0, 0, 0, 0], false)?;
        s.sync(true)?;
        Ok(())
    }
    fn images_complete(&self, targets: &[Target]) -> bool {
        targets.iter().all(|x| x.image.is_some())
    }
    fn valid_image(&self, _s: &DiskStore, tx: u64, x: &Target, r: Record) -> bool {
        r.tx == tx && r.version == x.version
    }
    fn repair(&self, s: &mut DiskStore, t: &Transaction) -> Result<()> {
        if t.committed {
            for x in &t.targets {
                s.write_home(
                    x.offset,
                    x.image.ok_or_else(|| invalid("missing redo image"))?,
                )?;
            }
            s.sync(false)?;
        } else if let Some(x) = t.targets.first() {
            if x.offset < s.data.metadata()?.len() {
                s.data.set_len(x.offset)?;
                s.step();
                s.sync(false)?;
            }
        }
        Ok(())
    }
}
