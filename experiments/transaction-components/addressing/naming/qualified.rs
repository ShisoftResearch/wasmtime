use super::*;

// New model-only naming format: generation 1..=3, slot 0..=3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QualifiedName {
    pub(super) slot: u8,
    pub(super) generation: u8,
}
#[derive(Clone, Copy, Default)]
pub(super) struct Cell {
    pub(super) generation: u8,
    pub(super) address: Option<Address>,
}
#[derive(Default)]
pub(super) struct Qualified {
    pub(super) cells: [Cell; SLOTS],
}
impl Qualified {
    fn index(name: QualifiedName) -> Result<usize, Error> {
        if name.slot as usize >= SLOTS || !(1..=MAX_GENERATION).contains(&name.generation) {
            return Err(Error::Stale);
        }
        Ok(name.slot as usize)
    }
}
impl Naming for Qualified {
    type Name = QualifiedName;
    fn allocate(&mut self, address: Address) -> Result<QualifiedName, Error> {
        for (slot, cell) in self.cells.iter_mut().enumerate() {
            if cell.address.is_none() && cell.generation < MAX_GENERATION {
                cell.generation += 1; // Terminal generations are retired, never wrapped.
                cell.address = Some(address);
                return Ok(QualifiedName {
                    slot: slot as u8,
                    generation: cell.generation,
                });
            }
        }
        Err(Error::Exhausted)
    }
    fn resolve(&self, name: QualifiedName) -> Result<Address, Error> {
        let cell = &self.cells[Self::index(name)?];
        if cell.generation != name.generation {
            return Err(Error::Stale);
        }
        cell.address.ok_or(Error::Stale)
    }
    fn relocate(&mut self, name: QualifiedName, address: Address) -> Result<(), Error> {
        self.resolve(name)?;
        self.cells[Self::index(name)?].address = Some(address);
        Ok(())
    }
    fn free(&mut self, name: QualifiedName) -> Result<(), Error> {
        self.resolve(name)?;
        self.cells[Self::index(name)?].address = None;
        Ok(())
    }
    fn encode(name: Option<QualifiedName>) -> Result<u64, Error> {
        match name {
            None => Ok(0),
            Some(n) => {
                Self::index(n).map_err(|_| Error::InvalidEncoding)?;
                Ok((u64::from(n.generation) << 2) | u64::from(n.slot))
            }
        }
    }
    fn decode(raw: u64) -> Result<Option<QualifiedName>, Error> {
        if raw == 0 {
            return Ok(None);
        }
        if !(4..=15).contains(&raw) {
            return Err(Error::InvalidEncoding);
        }
        Ok(Some(QualifiedName {
            slot: (raw & 3) as u8,
            generation: (raw >> 2) as u8,
        }))
    }
}
