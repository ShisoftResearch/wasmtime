//! Bounded naming-policy model; no runtime or durable-format qualification.
//! All allocation/resolution state is process-local, fixed-size test state.
#![allow(dead_code)]
#[path = "../../../crates/wasmtime/src/runtime/transaction/ids.rs"]
mod ids;
use ids::ObjectId;
const SLOTS: usize = 4;
const MAX_GENERATION: u8 = 3;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Error {
    Exhausted,
    Stale,
    InvalidEncoding,
}
// A simulated physical record address, deliberately independent of either name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Address(u64);
trait Naming: Default {
    type Name: Copy + Eq + std::fmt::Debug;
    fn allocate(&mut self, address: Address) -> Result<Self::Name, Error>;
    fn resolve(&self, name: Self::Name) -> Result<Address, Error>;
    fn relocate(&mut self, name: Self::Name, address: Address) -> Result<(), Error>;
    fn free(&mut self, name: Self::Name) -> Result<(), Error>;
    fn encode(name: Option<Self::Name>) -> Result<u64, Error>;
    fn decode(raw: u64) -> Result<Option<Self::Name>, Error>;
}
#[derive(Default)]
struct Monotonic {
    next: usize,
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
// New model-only naming format: generation 1..=3, slot 0..=3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QualifiedName {
    slot: u8,
    generation: u8,
}
#[derive(Clone, Copy, Default)]
struct Cell {
    generation: u8,
    address: Option<Address>,
}
#[derive(Default)]
struct Qualified {
    cells: [Cell; SLOTS],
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
fn identity_contract<N: Naming>() {
    let mut state = N::default();
    let name = state.allocate(Address(64)).unwrap();
    let alias = name;
    state.relocate(name, Address(128)).unwrap();
    assert_eq!(state.resolve(alias), Ok(Address(128)));
    assert_eq!(N::decode(N::encode(Some(name)).unwrap()), Ok(Some(alias)));
    state.free(name).unwrap();
    assert_eq!(state.resolve(alias), Err(Error::Stale));
    let next = state.allocate(Address(64)).unwrap(); // Physical-address reuse.
    assert_ne!(next, name);
    assert_eq!(state.resolve(alias), Err(Error::Stale));
    assert_eq!(state.free(alias), Err(Error::Stale));
    assert_eq!(state.relocate(alias, Address(999)), Err(Error::Stale));
    assert_eq!(state.resolve(next), Ok(Address(64)));
}
#[test]
fn monotonic_alias_and_stale_contract() {
    identity_contract::<Monotonic>();
}
#[test]
fn qualified_alias_and_stale_contract() {
    identity_contract::<Qualified>();
}
#[test]
fn monotonic_never_reuses_names_and_exhausts_after_four_lifetimes() {
    let mut state = Monotonic::default();
    let mut old = Vec::new();
    for i in 0..SLOTS {
        let n = state.allocate(Address(64)).unwrap();
        assert_eq!(n.object_index, i as u64);
        assert!(!old.contains(&n));
        state.free(n).unwrap();
        old.push(n);
        for &n in &old {
            assert_eq!(state.resolve(n), Err(Error::Stale));
        }
    }
    assert_eq!(state.allocate(Address(64)), Err(Error::Exhausted));
    assert_eq!(state.next, SLOTS);
}
#[test]
fn qualified_reuses_slots_but_never_names_and_exhausts_without_wrap() {
    let mut state = Qualified::default();
    let mut old = Vec::new();
    for i in 0..SLOTS * MAX_GENERATION as usize {
        let n = state.allocate(Address(64)).unwrap();
        assert_eq!(n.slot as usize, i / MAX_GENERATION as usize);
        assert_eq!(n.generation as usize, i % MAX_GENERATION as usize + 1);
        assert!(!old.contains(&n));
        state.free(n).unwrap();
        old.push(n);
        for &n in &old {
            assert_eq!(state.resolve(n), Err(Error::Stale));
        }
    }
    for _ in 0..2 {
        assert_eq!(state.allocate(Address(64)), Err(Error::Exhausted));
    }
    assert!(
        state
            .cells
            .iter()
            .all(|c| c.generation == MAX_GENERATION && c.address.is_none())
    );
}
#[test]
fn full_capacity_is_explicit_and_failure_preserves_aliases() {
    let mut q = Qualified::default();
    let mut m = Monotonic::default();
    let mut qnames = Vec::new();
    let mut mnames = Vec::new();
    for i in 0..SLOTS {
        qnames.push(q.allocate(Address(i as u64)).unwrap());
        mnames.push(m.allocate(Address(i as u64)).unwrap());
    }
    assert_eq!(q.allocate(Address(999)), Err(Error::Exhausted));
    assert_eq!(m.allocate(Address(999)), Err(Error::Exhausted));
    for i in 0..SLOTS {
        assert_eq!(q.resolve(qnames[i]), Ok(Address(i as u64)));
        assert_eq!(m.resolve(mnames[i]), Ok(Address(i as u64)));
    }
    q.free(qnames[0]).unwrap();
    m.free(mnames[0]).unwrap();
    assert_eq!(
        q.allocate(Address(999)).unwrap(),
        QualifiedName {
            slot: 0,
            generation: 2
        }
    );
    assert_eq!(m.allocate(Address(999)), Err(Error::Exhausted));
}
#[test]
fn encoding_bounds_and_exhaustive_round_trips() {
    for raw in 0..=255 {
        let mono = Monotonic::decode(raw);
        assert_eq!(mono.is_ok(), raw <= 4);
        if let Ok(n) = mono {
            assert_eq!(Monotonic::encode(n), Ok(raw));
        }
        let qual = Qualified::decode(raw);
        assert_eq!(qual.is_ok(), raw == 0 || (4..=15).contains(&raw));
        if let Ok(n) = qual {
            assert_eq!(Qualified::encode(n), Ok(raw));
        }
    }
    for raw in [256, u64::MAX] {
        assert_eq!(Monotonic::decode(raw), Err(Error::InvalidEncoding));
        assert_eq!(Qualified::decode(raw), Err(Error::InvalidEncoding));
    }
    for n in [4, u64::MAX] {
        assert_eq!(
            Monotonic::encode(Some(ObjectId { object_index: n })),
            Err(Error::InvalidEncoding)
        );
    }
    for n in [
        QualifiedName {
            slot: 4,
            generation: 1,
        },
        QualifiedName {
            slot: 0,
            generation: 0,
        },
        QualifiedName {
            slot: 0,
            generation: 4,
        },
        QualifiedName {
            slot: 255,
            generation: 255,
        },
    ] {
        assert_eq!(Qualified::encode(Some(n)), Err(Error::InvalidEncoding));
        assert_eq!(Qualified::default().resolve(n), Err(Error::Stale));
    }
    // Codec validity never grants liveness.
    assert_eq!(
        Monotonic::default().resolve(Monotonic::decode(1).unwrap().unwrap()),
        Err(Error::Stale)
    );
    assert_eq!(
        Qualified::default().resolve(Qualified::decode(4).unwrap().unwrap()),
        Err(Error::Stale)
    );
}
fn main() {
    println!("Bounded model only: compile with rustc --test naming.rs");
}
