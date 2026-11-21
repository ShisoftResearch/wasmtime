// Evidence that moving FACTS (associated consts) from the mode trait to a provided format type
// is compile-time only: with and without `--cfg moved` the emitted code must be identical.
#![allow(dead_code, unexpected_cfgs)]
pub trait GcRecordFormat { const SELECTION_MAGIC: &'static [u8; 8]; const CONTROL_CLASS_COUNT: usize; const COPIES_SURVIVORS: bool; }
pub trait Addressing {
    #[cfg(not(moved))] const GC_SELECTION_MAGIC: &'static [u8; 8];
    #[cfg(not(moved))] const CONTROL_CLASS_COUNT: usize;
    #[cfg(not(moved))] const GC_COPIES_SURVIVORS: bool;
    #[cfg(moved)] type Gc: GcRecordFormat;
}
pub struct Offset; pub struct OffsetV8;
impl GcRecordFormat for OffsetV8 { const SELECTION_MAGIC: &'static [u8; 8] = b"GCSL0008"; const CONTROL_CLASS_COUNT: usize = 12; const COPIES_SURVIVORS: bool = false; }
#[cfg(not(moved))]
impl Addressing for Offset { const GC_SELECTION_MAGIC: &'static [u8; 8] = b"GCSL0008"; const CONTROL_CLASS_COUNT: usize = 12; const GC_COPIES_SURVIVORS: bool = false; }
#[cfg(moved)]
impl Addressing for Offset { type Gc = OffsetV8; }
type Selected = Offset;
#[cfg(not(moved))] mod facts { use super::*;
    pub const SEAL_MAGIC: &[u8; 8] = <Selected as Addressing>::GC_SELECTION_MAGIC;
    pub const COUNT: usize = <Selected as Addressing>::CONTROL_CLASS_COUNT;
    pub const COPIES: bool = <Selected as Addressing>::GC_COPIES_SURVIVORS; }
#[cfg(moved)] mod facts { use super::*;
    pub const SEAL_MAGIC: &[u8; 8] = <<Selected as Addressing>::Gc as GcRecordFormat>::SELECTION_MAGIC;
    pub const COUNT: usize = <<Selected as Addressing>::Gc as GcRecordFormat>::CONTROL_CLASS_COUNT;
    pub const COPIES: bool = <<Selected as Addressing>::Gc as GcRecordFormat>::COPIES_SURVIVORS; }
#[unsafe(no_mangle)] #[inline(never)]
pub fn encode_seal(counts: &[u64; facts::COUNT], out: &mut Vec<u8>) -> usize {
    out.extend_from_slice(facts::SEAL_MAGIC);
    for c in counts { out.extend_from_slice(&c.to_le_bytes()); }
    if facts::COPIES { out.push(1); }
    out.len()
}
fn main() { let mut v = Vec::new(); println!("{}", encode_seal(&[std::env::args().count() as u64; facts::COUNT], &mut v)); }
