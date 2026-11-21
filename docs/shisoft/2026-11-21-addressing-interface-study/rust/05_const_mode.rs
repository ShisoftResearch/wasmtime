// adt_const_params: the mode as a const generic value of an enum; facts are `const fn`s on the enum
// (visible for the unselected mode too, so no enum "mirror" + const-assert pins are needed).
#![feature(adt_const_params)]
#![allow(dead_code)]
use core::marker::ConstParamTy;
#[derive(ConstParamTy, PartialEq, Eq, Clone, Copy, Debug)]
enum Mode { ObjectTable, PersistentOffset }
impl Mode {
    const fn root_slot_bytes(self) -> usize { match self { Mode::ObjectTable => 8, Mode::PersistentOffset => 16 } }
    const fn gc_chain_members(self) -> bool { matches!(self, Mode::PersistentOffset) }
}
struct State<const M: Mode> { roots: Vec<u8> }
impl<const M: Mode> State<M> {
    const SLOT: usize = M.root_slot_bytes();
    fn root_slots(&self) -> usize { self.roots.len() / Self::SLOT }
    fn seal_members(&self) -> usize { if M.gc_chain_members() { self.roots.len() } else { 0 } }
}
// Hooks still need a type to hang impls on: the const selects it through a trait.
trait Hooks { fn is_persistent(raw: u64) -> bool; }
struct Sel<const M: Mode>;
impl Hooks for Sel<{ Mode::ObjectTable }> { fn is_persistent(_: u64) -> bool { false } }
impl Hooks for Sel<{ Mode::PersistentOffset }> { fn is_persistent(raw: u64) -> bool { raw >> 63 == 1 } }
fn count<const M: Mode>(words: &[u64]) -> usize where Sel<M>: Hooks {   // the bound cannot be discharged generically
    words.iter().filter(|w| <Sel<M> as Hooks>::is_persistent(**w)).count()
}
fn main() {
    let s = State::<{ Mode::PersistentOffset }> { roots: vec![0; 32] };
    println!("{} {} {}", s.root_slots(), s.seal_members(), count::<{ Mode::PersistentOffset }>(&[1 << 63, 2]));
}
