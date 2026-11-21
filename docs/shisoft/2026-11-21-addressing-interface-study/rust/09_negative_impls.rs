// negative_impls: state in code that a mode will never provide a capability, so a later blanket
// or accidental impl is a coherence error and the "not implemented" error names the promise.
#![feature(negative_impls)]
#![allow(dead_code)]
trait ObjectAccess { fn read_field(raw: u64) -> u64; }
struct Table; struct Offset;
impl ObjectAccess for Offset { fn read_field(raw: u64) -> u64 { raw & 0xff } }
impl !ObjectAccess for Table {}
fn read<A: ObjectAccess>(raw: u64) -> u64 { A::read_field(raw) }
fn main() { println!("{}", read::<Offset>(0x1234)); #[cfg(reject)] read::<Table>(1); }
