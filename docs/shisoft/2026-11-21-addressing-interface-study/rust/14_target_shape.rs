// Miniature of the proposed target shape (stable Rust, no features).
// Addressing keeps the reference word; everything else is a protocol type it *provides*
// and another component *consumes* (the pattern `Addressing::MovingEpoch` already uses).
// Build with `--cfg offset` to select the offset mode.
#![allow(dead_code)]
use core::fmt::Debug;
use core::marker::PhantomData;

// ---- bundle and state (as in components/bundle.rs) ----
pub trait Components: 'static + Sized { type Addressing: Addressing<Components = Self>; }
pub struct State<K: Components> {
    pub mutator: <K::Addressing as Addressing>::Mutator,
    pub log: Vec<u64>,
}

// ---- addressing proper: facts about the word, and the type family ----
pub trait Addressing: 'static + Sized {
    const ROOT_SLOT_BYTES: usize;
    type Components: Components<Addressing = Self>;
    /// The reference word and its stateless codec.
    type Ref: RefWord;
    /// Per-Store mutator; its lifecycle hooks are methods of the type.
    type Mutator: Mutator;
    /// Commit staging, consumed by the commit pipeline.
    type Commit: CommitStaging<Self>;
    /// Durable GC record format, consumed by gc_control / gc_copy / the collector.
    type Gc: GcRecordFormat;
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum RefClass { Null, Volatile(u32), Persistent }
pub trait RefWord: Copy + Eq + Debug + 'static {
    fn classify(self) -> RefClass;
    fn encode_volatile(handle: u32) -> Self;
}
pub trait Mutator: Default + Debug { fn invalidate(&mut self); }

// ---- provided protocol: commit staging (was CommitAddressing + 4 associated types) ----
pub trait CommitStaging<A: Addressing> {
    type Prepared: Debug;
    fn prepare(state: &mut State<A::Components>) -> Self::Prepared;
    fn publish(prepared: Self::Prepared, state: &mut State<A::Components>, words: &[A::Ref]);
}
/// The staging of a mode that has none, written once for every such mode (cf. `NoMovingEpoch`).
pub struct NoCommitStaging;
impl<A: Addressing> CommitStaging<A> for NoCommitStaging where A::Ref: Into<u64> {
    type Prepared = ();
    #[inline] fn prepare(_: &mut State<A::Components>) {}
    #[inline] fn publish(_: (), state: &mut State<A::Components>, words: &[A::Ref]) {
        state.log.extend(words.iter().map(|w| (*w).into()));
    }
}

// ---- provided protocol: GC record format (was 8 consts on Addressing) ----
pub trait GcRecordFormat: 'static {
    const SELECTION_MAGIC: &'static [u8; 8];
    const CONTROL_CLASS_COUNT: usize;
    const WITNESSES_SURVIVORS: bool;
    const COPIES_SURVIVORS: bool;
}
// A consumer that is generic over the format only: no addressing mode needed to test it.
pub fn seal_bytes<F: GcRecordFormat>() -> usize { 8 + F::CONTROL_CLASS_COUNT * 8 }
const fn check_format<F: GcRecordFormat>() { assert!(F::WITNESSES_SURVIVORS || F::COPIES_SURVIVORS) }

// ---- object table ----
pub mod table {
    use super::*;
    #[repr(transparent)] #[derive(Clone, Copy, PartialEq, Eq, Debug)] pub struct TableRef(pub u32);
    impl From<TableRef> for u64 { fn from(r: TableRef) -> u64 { r.0 as u64 } }
    impl RefWord for TableRef {
        #[inline] fn classify(self) -> RefClass { if self.0 == 0 { RefClass::Null } else { RefClass::Volatile(self.0) } }
        #[inline] fn encode_volatile(h: u32) -> Self { TableRef(h) }
    }
    #[derive(Default, Debug)] pub struct TableMutator { pub epoch: u32 }
    impl Mutator for TableMutator { #[inline] fn invalidate(&mut self) { self.epoch += 1 } }
    pub struct TableV4; 
    impl GcRecordFormat for TableV4 {
        const SELECTION_MAGIC: &'static [u8; 8] = b"GCSL0004"; const CONTROL_CLASS_COUNT: usize = 7;
        const WITNESSES_SURVIVORS: bool = true; const COPIES_SURVIVORS: bool = true;
    }
    pub struct ObjectTable;
    impl Addressing for ObjectTable {
        const ROOT_SLOT_BYTES: usize = 8;
        type Components = Build<Self>;
        type Ref = TableRef; type Mutator = TableMutator;
        type Commit = NoCommitStaging;          // one line instead of 14 no-op hooks
        type Gc = TableV4;
    }
}
// ---- offsets (its module would be declared only with the feature) ----
pub mod offset {
    use super::*;
    #[repr(transparent)] #[derive(Clone, Copy, PartialEq, Eq, Debug)] pub struct OffsetRef(pub u64);
    impl RefWord for OffsetRef {
        #[inline] fn classify(self) -> RefClass { if self.0 == 0 { RefClass::Null } else if self.0 >> 63 == 1 { RefClass::Persistent } else { RefClass::Volatile((self.0 >> 1) as u32) } }
        #[inline] fn encode_volatile(h: u32) -> Self { OffsetRef((h as u64) << 1) }
    }
    #[derive(Default, Debug)] pub struct DirectMutator { pub segment: u64 }
    impl Mutator for DirectMutator { #[inline] fn invalidate(&mut self) { self.segment = 0 } }
    pub struct OffsetV8;
    impl GcRecordFormat for OffsetV8 {
        const SELECTION_MAGIC: &'static [u8; 8] = b"GCSL0008"; const CONTROL_CLASS_COUNT: usize = 12;
        const WITNESSES_SURVIVORS: bool = true; const COPIES_SURVIVORS: bool = false;
    }
    #[derive(Debug)] pub struct PreparedDirect { rewrites: bool }
    pub struct DirectChainStaging;
    impl CommitStaging<PersistentOffset> for DirectChainStaging {
        type Prepared = PreparedDirect;
        fn prepare(state: &mut State<Build<PersistentOffset>>) -> PreparedDirect { PreparedDirect { rewrites: !state.log.is_empty() } }
        #[inline(never)]
        fn publish(p: PreparedDirect, state: &mut State<Build<PersistentOffset>>, words: &[OffsetRef]) {
            for w in words { state.log.push(w.0 | (p.rewrites as u64) << 62); }
        }
    }
    pub struct PersistentOffset;
    impl Addressing for PersistentOffset {
        const ROOT_SLOT_BYTES: usize = 16;
        type Components = Build<Self>;
        type Ref = OffsetRef; type Mutator = DirectMutator;
        type Commit = DirectChainStaging; type Gc = OffsetV8;
    }
}
pub struct Build<A>(PhantomData<fn() -> A>);
impl<A: Addressing<Components = Self>> Components for Build<A> { type Addressing = A; }

#[cfg(offset)] pub type Selected = offset::PersistentOffset;
#[cfg(not(offset))] pub type Selected = table::ObjectTable;
const _: () = check_format::<<Selected as Addressing>::Gc>();

// ---- shared code, written once ----
type RefOf<K> = <<K as Components>::Addressing as Addressing>::Ref;
type CommitOf<K> = <<K as Components>::Addressing as Addressing>::Commit;
impl<K: Components> State<K> {
    #[inline(never)]
    pub fn commit(&mut self, words: &[RefOf<K>]) -> usize {
        let prepared = <CommitOf<K> as CommitStaging<K::Addressing>>::prepare(self);
        <CommitOf<K> as CommitStaging<K::Addressing>>::publish(prepared, self, words);
        self.mutator.invalidate();
        words.iter().filter(|w| w.classify() == RefClass::Persistent).count()
    }
}
fn main() {
    let mut s = State::<Build<Selected>> { mutator: Default::default(), log: vec![] };
    let w = [<Selected as Addressing>::Ref::encode_volatile(std::env::args().count() as u32)];
    let n = s.commit(&w);
    println!("{} {:?} {} {}", n, s.log, seal_bytes::<<Selected as Addressing>::Gc>(), <Selected as Addressing>::ROOT_SLOT_BYTES);
}
