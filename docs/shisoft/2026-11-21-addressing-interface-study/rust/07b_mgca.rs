// min_generic_const_args: an associated const used in a type (array length) of generic code.
#![feature(min_generic_const_args)]
#![allow(dead_code, incomplete_features)]
trait Addressing { type const ROOT_SLOT_BYTES: usize; }
struct Offset;
impl Addressing for Offset { type const ROOT_SLOT_BYTES: usize = 16; }
fn decode_root_slot<A: Addressing>(slot: [u8; A::ROOT_SLOT_BYTES]) -> usize { slot.len() }
fn main() { println!("{}", decode_root_slot::<Offset>([0; 16])); }
