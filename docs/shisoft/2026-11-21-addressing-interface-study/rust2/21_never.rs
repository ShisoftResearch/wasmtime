// The never type `!` (stable 1.100) as the associated type of a variant that is not compiled in,
// instead of a hand-written empty enum with seven derives (`enum NoMovingControl {}`).
// Build with --cfg gate to add #![feature(never_type)] (for older nightlies).
#![cfg_attr(gate, feature(never_type))]
#![allow(dead_code, unexpected_cfgs)]
use core::fmt::Debug;
// A local trait whose associated types need the usual derives.
pub trait MovingControlRecords: 'static {
    type Class: Copy + Debug + Ord + 'static;
    type Key: Copy + Debug + Ord + 'static;
    fn class_from_wire(tag: u32) -> Option<Self::Class>;
    fn key_ordinal(key: Self::Key) -> u32;
}
// (1) `!` as an associated type, on a local marker type.
pub struct NoMovingControl;
impl MovingControlRecords for NoMovingControl {
    type Class = !;
    type Key = !;
    fn class_from_wire(_: u32) -> Option<!> { None }
    fn key_ordinal(key: !) -> u32 { key }          // `!` coerces to anything: no `match key {}` needed
}
// (2) A local trait implemented for `!` itself (allowed: the trait is local).
impl MovingControlRecords for ! {
    type Class = !;
    type Key = !;
    fn class_from_wire(_: u32) -> Option<!> { None }
    fn key_ordinal(key: !) -> u32 { key }
}
// A consumer: the record enum has a variant that only a moving build can construct.
#[derive(Debug)]
pub enum ControlRecord<M: MovingControlRecords> { Seal(u64), Moving(M::Class, M::Key) }
pub fn weight<M: MovingControlRecords>(r: &ControlRecord<M>) -> u64 {
    match r { ControlRecord::Seal(n) => *n, ControlRecord::Moving(_, k) => M::key_ordinal(*k) as u64 }
}
// The uninhabited variant can be omitted from a match on an owned value of the concrete type
// (stable since 1.82; the same holds for an empty enum). Behind a reference it cannot: see --cfg by_ref.
pub fn weight_fixed(r: ControlRecord<NoMovingControl>) -> u64 { match r { ControlRecord::Seal(n) => n } }
#[cfg(by_ref)]
pub fn weight_by_ref(r: &ControlRecord<NoMovingControl>) -> u64 { match *r { ControlRecord::Seal(n) => n } } // E0004
const _: () = assert!(core::mem::size_of::<ControlRecord<NoMovingControl>>() == 8);   // variant costs nothing
const _: () = assert!(core::mem::size_of::<Option<<NoMovingControl as MovingControlRecords>::Class>>() == 0);
fn main() {
    let r = ControlRecord::<NoMovingControl>::Seal(7);
    println!("{} {} {:?}", weight(&r), weight_fixed(r), <! as MovingControlRecords>::class_from_wire(3).is_none());
}
