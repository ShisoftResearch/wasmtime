// trait_alias: one name for "a complete addressing mode" without a new trait to implement.
#![feature(trait_alias)]
#![allow(dead_code)]
trait Addressing: 'static { const ROOT_SLOT_BYTES: usize; }
trait RefCodec: Addressing { fn is_persistent(raw: u64) -> bool; }
trait CommitHooks: Addressing { fn after_commit_lp() {} }
trait Recovery: Addressing { fn decode_root_slot(slot: &[u8]) -> Option<u64>; }

// The alias is the documented "whole interface"; no impl is written for it.
trait AddressingMode = Addressing + RefCodec + CommitHooks + Recovery;

struct Offset;
impl Addressing for Offset { const ROOT_SLOT_BYTES: usize = 16; }
impl RefCodec for Offset { fn is_persistent(raw: u64) -> bool { raw >> 63 == 1 } }
impl CommitHooks for Offset {}
impl Recovery for Offset { fn decode_root_slot(s: &[u8]) -> Option<u64> { s.first().map(|b| *b as u64) } }

// One bound instead of four, and all four traits' methods are in scope on A.
fn recover<A: AddressingMode>(slot: &[u8]) -> bool {
    assert_eq!(slot.len(), A::ROOT_SLOT_BYTES);
    A::decode_root_slot(slot).map(A::is_persistent).unwrap_or(false)
}
// Build-time completeness check of the selected mode, replacing "each mode implements each sub-trait" prose.
const _: () = { const fn complete<A: AddressingMode>() {} complete::<Offset>() };
fn main() { A_main(); }
#[allow(non_snake_case)] fn A_main() { println!("{}", recover::<Offset>(&[0u8; 16])); Offset::after_commit_lp(); }
