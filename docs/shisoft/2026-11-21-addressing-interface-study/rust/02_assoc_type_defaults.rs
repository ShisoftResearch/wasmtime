// associated_type_defaults: a mode that has no commit staging does not write `type X = ();` five times.
#![feature(associated_type_defaults)]
#![allow(dead_code)]
trait CommitHooks {
    type Prepared: Send + core::fmt::Debug = ();
    type Admission: Send = ();
    type Plan: Send = ();
    fn prepare() -> Self::Prepared;
    // A default body may NOT assume the default type: see 02b (expected failure).
    fn after_commit_lp(_p: &Self::Prepared) {}
}
struct Table;
impl CommitHooks for Table { fn prepare() {} }           // all three types default to ()
struct Offset;
#[derive(Debug)] struct PreparedDirect(u32);
impl CommitHooks for Offset { type Prepared = PreparedDirect; fn prepare() -> PreparedDirect { PreparedDirect(7) } }
fn main() {
    let p = <Table as CommitHooks>::prepare(); Table::after_commit_lp(&p);
    let q = <Offset as CommitHooks>::prepare(); Offset::after_commit_lp(&q); println!("{q:?}");
    assert_eq!(core::mem::size_of::<<Table as CommitHooks>::Prepared>(), 0);
}
