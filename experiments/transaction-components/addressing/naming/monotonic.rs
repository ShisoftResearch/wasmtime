use super::*;

#[derive(Default)]
pub(super) struct Monotonic {
    pub(super) next: usize,
    records: [Option<Address>; SLOTS],
}
impl Monotonic {
    fn index(name: ObjectId) -> Result<usize, Error> {
        let i = usize::try_from(name.object_index).map_err(|_| Error::Stale)?;
        if i < SLOTS { Ok(i) } else { Err(Error::Stale) }
    }
}
impl Naming for Monotonic {
    type Name = ObjectId;
    fn allocate(&mut self, address: Address) -> Result<ObjectId, Error> {
        if self.next == SLOTS {
            return Err(Error::Exhausted);
        }
        let i = self.next;
        self.records[i] = Some(address);
        self.next += 1; // Never decremented by free: durable names never reused.
        Ok(ObjectId {
            object_index: i as u64,
        })
    }
    fn resolve(&self, name: ObjectId) -> Result<Address, Error> {
        self.records[Self::index(name)?].ok_or(Error::Stale)
    }
    fn relocate(&mut self, name: ObjectId, address: Address) -> Result<(), Error> {
        self.resolve(name)?;
        self.records[Self::index(name)?] = Some(address);
        Ok(())
    }
    fn free(&mut self, name: ObjectId) -> Result<(), Error> {
        self.resolve(name)?;
        self.records[Self::index(name)?] = None;
        Ok(())
    }
    fn encode(name: Option<ObjectId>) -> Result<u64, Error> {
        match name {
            None => Ok(0),
            Some(n) if n.object_index < SLOTS as u64 => Ok(n.object_index + 1),
            _ => Err(Error::InvalidEncoding),
        }
    }
    fn decode(raw: u64) -> Result<Option<ObjectId>, Error> {
        match raw {
            0 => Ok(None),
            1..=4 => Ok(Some(ObjectId {
                object_index: raw - 1,
            })),
            _ => Err(Error::InvalidEncoding),
        }
    }
}
