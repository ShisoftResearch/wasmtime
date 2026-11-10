//! Undo policy: owns write ordering, image rules and unfinished recovery.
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
                mode_word(LogMode::Undo),
                old.len() as u64,
                0,
                0,
                0,
                0,
            ],
            false,
        )?;
        let mut targets = Vec::new();
        for (i, c) in old.iter().enumerate() {
            let off = c.offset;
            let new = Record {
                id: c.record.id,
                version: c.record.version + 1,
                tx,
                fields: updates[i].1,
            };
            s.append([TARGET, tx, off, new.id, new.version, 0, 0, 0], false)?;
            let r = c.record;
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
        for (off, r) in &targets {
            s.write_home(*off, *r)?;
        }
        s.sync(false)?;
        if accept {
            s.append([COMMIT, tx, 0, 0, 0, 0, 0, 0], false)?;
            s.sync(true)?;
        } else {
            for c in old {
                s.write_home(c.offset, c.record)?;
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
    fn valid_image(&self, s: &DiskStore, _tx: u64, x: &Target, r: Record) -> bool {
        r.version.checked_add(1) == Some(x.version) && s.accepted.contains(&r.tx)
    }
    fn repair(&self, s: &mut DiskStore, t: &Transaction) -> Result<()> {
        if t.committed {
            for x in &t.targets {
                let r = record(&s.read_frame(false, x.offset)?);
                if r.id != x.id || r.version != x.version || r.tx != t.id {
                    return Err(invalid("accepted transaction missing home data"));
                }
            }
        } else {
            for x in &t.targets {
                if let Some(r) = x.image {
                    s.write_home(x.offset, r)?;
                }
            }
            s.sync(false)?;
        }
        Ok(())
    }
}
