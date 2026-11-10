//! Bounded naming-policy model; no runtime or durable-format qualification.
//! All allocation/resolution state is process-local, fixed-size test state.
#![allow(dead_code)]
#[path = "../../../crates/wasmtime/src/runtime/transaction/ids.rs"]
mod ids;
#[cfg(feature = "naming-monotonic")]
use ids::ObjectId;
#[cfg(not(any(feature = "naming-monotonic", feature = "naming-qualified")))]
compile_error!("select naming-monotonic or naming-qualified");
#[cfg(all(
    not(feature = "comparison"),
    feature = "naming-monotonic",
    feature = "naming-qualified"
))]
compile_error!("select one policy, or enable comparison: naming-monotonic + naming-qualified");
#[cfg(feature = "naming-monotonic")]
#[path = "naming/monotonic.rs"]
mod monotonic;
#[cfg(feature = "naming-monotonic")]
use monotonic::Monotonic;
#[cfg(feature = "naming-qualified")]
#[path = "naming/qualified.rs"]
mod qualified;
#[cfg(feature = "naming-qualified")]
use qualified::{Qualified, QualifiedName};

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
#[cfg(feature = "naming-monotonic")]
#[test]
fn monotonic_alias_and_stale_contract() {
    identity_contract::<Monotonic>();
}
#[cfg(feature = "naming-qualified")]
#[test]
fn qualified_alias_and_stale_contract() {
    identity_contract::<Qualified>();
}
#[cfg(feature = "naming-monotonic")]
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
#[cfg(feature = "naming-qualified")]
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
fn capacity_contract<N: Naming>() -> (N, N::Name) {
    let mut state = N::default();
    let names: Vec<_> = (0..SLOTS)
        .map(|i| state.allocate(Address(i as u64)).unwrap())
        .collect();
    assert_eq!(state.allocate(Address(999)), Err(Error::Exhausted));
    for (i, &name) in names.iter().enumerate() {
        assert_eq!(state.resolve(name), Ok(Address(i as u64)));
    }
    state.free(names[0]).unwrap();
    (state, names[0])
}
#[test]
fn full_capacity_is_explicit_and_failure_preserves_aliases() {
    #[cfg(feature = "naming-monotonic")]
    {
        let (mut state, _) = capacity_contract::<Monotonic>();
        assert_eq!(state.allocate(Address(999)), Err(Error::Exhausted));
    }
    #[cfg(feature = "naming-qualified")]
    {
        let (mut state, _) = capacity_contract::<Qualified>();
        assert_eq!(
            state.allocate(Address(999)),
            Ok(QualifiedName {
                slot: 0,
                generation: 2
            })
        );
    }
}
#[test]
fn encoding_bounds_and_exhaustive_round_trips() {
    for raw in 0..=255 {
        #[cfg(feature = "naming-monotonic")]
        {
            let mono = Monotonic::decode(raw);
            assert_eq!(mono.is_ok(), raw <= 4);
            if let Ok(n) = mono {
                assert_eq!(Monotonic::encode(n), Ok(raw));
            }
        }
        #[cfg(feature = "naming-qualified")]
        {
            let qual = Qualified::decode(raw);
            assert_eq!(qual.is_ok(), raw == 0 || (4..=15).contains(&raw));
            if let Ok(n) = qual {
                assert_eq!(Qualified::encode(n), Ok(raw));
            }
        }
    }
    for raw in [256, u64::MAX] {
        #[cfg(feature = "naming-monotonic")]
        assert_eq!(Monotonic::decode(raw), Err(Error::InvalidEncoding));
        #[cfg(feature = "naming-qualified")]
        assert_eq!(Qualified::decode(raw), Err(Error::InvalidEncoding));
    }
    #[cfg(feature = "naming-monotonic")]
    for n in [4, u64::MAX] {
        assert_eq!(
            Monotonic::encode(Some(ObjectId { object_index: n })),
            Err(Error::InvalidEncoding)
        );
    }
    #[cfg(feature = "naming-qualified")]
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
    #[cfg(feature = "naming-monotonic")]
    assert_eq!(
        Monotonic::default().resolve(Monotonic::decode(1).unwrap().unwrap()),
        Err(Error::Stale)
    );
    #[cfg(feature = "naming-qualified")]
    assert_eq!(
        Qualified::default().resolve(Qualified::decode(4).unwrap().unwrap()),
        Err(Error::Stale)
    );
}
fn main() {
    println!(
        "Bounded model only: compile with rustc --test naming.rs and an explicit naming feature cfg"
    );
}
