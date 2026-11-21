// A reference word as a per-mode newtype (stable): `Addressing::Ref` is then the type every hook
// takes, instead of a cfg alias (`TransactionRefBits = u32 | u64`) plus an unused `RefBits`.
#![allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)] enum RefClass { Null, I31(i32), Volatile(u32), Persistent }
trait RefWord: Copy + Eq + core::fmt::Debug + 'static {
    type Bits: Copy + Into<u64>;                   // the machine word in Wasm and libcalls
    fn from_bits(bits: Self::Bits) -> Self;
    fn bits(self) -> Self::Bits;
    fn classify(self) -> RefClass;
}
#[repr(transparent)] #[derive(Clone, Copy, PartialEq, Eq, Debug)] struct TableRef(u32);
#[repr(transparent)] #[derive(Clone, Copy, PartialEq, Eq, Debug)] struct OffsetRef(u64);
impl RefWord for TableRef {
    type Bits = u32;
    #[inline] fn from_bits(b: u32) -> Self { Self(b) }
    #[inline] fn bits(self) -> u32 { self.0 }
    #[inline] fn classify(self) -> RefClass { if self.0 == 0 { RefClass::Null } else if self.0 & 1 == 1 { RefClass::I31((self.0 as i32) >> 1) } else { RefClass::Volatile(self.0) } }
}
impl RefWord for OffsetRef {
    type Bits = u64;
    #[inline] fn from_bits(b: u64) -> Self { Self(b) }
    #[inline] fn bits(self) -> u64 { self.0 }
    #[inline] fn classify(self) -> RefClass { if self.0 == 0 { RefClass::Null } else if self.0 >> 63 == 1 { RefClass::Persistent } else if self.0 & 1 == 1 { RefClass::I31((self.0 >> 1) as i32) } else { RefClass::Volatile((self.0 >> 1) as u32) } }
}
const _: () = assert!(core::mem::size_of::<OffsetRef>() == 8 && core::mem::size_of::<TableRef>() == 4);
#[inline(never)] pub fn generic_count<R: RefWord>(words: &[R]) -> usize { words.iter().filter(|w| w.classify() == RefClass::Persistent).count() }
#[inline(never)] pub fn manual_count(words: &[u64]) -> usize { words.iter().filter(|w| **w != 0 && **w >> 63 == 1).count() }
fn main() {
    let w = [OffsetRef::from_bits(1 << 63), OffsetRef::from_bits(4)];
    let raw = [1u64 << 63, 4];
    println!("{} {}", generic_count(&w), manual_count(&raw));
}
