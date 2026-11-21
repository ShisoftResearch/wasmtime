// Stable "what a mode must provide" checklist: a blanket-implemented umbrella trait plus one
// const assertion per compiled mode. No nightly `trait_alias` needed.
#![allow(dead_code, unexpected_cfgs)]
pub trait Addressing: 'static { const ROOT_SLOT_BYTES: usize; }
pub trait CommitAddressing: Addressing { fn after_commit_lp() {} }
pub trait ReferenceAddressing: Addressing { fn is_persistent(raw: u64) -> bool; }
pub trait RecoveryAddressing: Addressing { fn decode_root_slot(slot: &[u8]) -> Option<u64>; }
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a complete addressing mode",
    note = "a mode implements `Addressing`, `CommitAddressing`, `ReferenceAddressing` and `RecoveryAddressing`; the next error names the missing one"
)]
pub trait AddressingMode: Addressing + CommitAddressing + ReferenceAddressing + RecoveryAddressing {}
impl<T: Addressing + CommitAddressing + ReferenceAddressing + RecoveryAddressing> AddressingMode for T {}
pub const fn assert_mode<A: AddressingMode>() {}

pub struct Offset;
impl Addressing for Offset { const ROOT_SLOT_BYTES: usize = 16; }
impl CommitAddressing for Offset {}
impl ReferenceAddressing for Offset { fn is_persistent(raw: u64) -> bool { raw >> 63 == 1 } }
#[cfg(not(incomplete))]
impl RecoveryAddressing for Offset { fn decode_root_slot(s: &[u8]) -> Option<u64> { s.first().map(|b| *b as u64) } }
const _: () = assert_mode::<Offset>();
// One bound gives generic code every sub-trait.
fn recover<A: AddressingMode>(slot: &[u8]) -> bool { A::decode_root_slot(slot).map(A::is_persistent).unwrap_or(false) }
fn main() { println!("{}", recover::<Offset>(&[0u8; 16])); }
