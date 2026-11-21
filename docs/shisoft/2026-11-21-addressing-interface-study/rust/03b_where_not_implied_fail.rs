// What is and is not implied by a trait's where-clauses.
trait Hooks { fn f(); }
trait Mode { type Other; }
// (a) IMPLIED (compiles): a where-clause on a projection of Self is treated like an associated-type bound.
trait ComponentsA where <Self::A as Mode>::Other: Hooks { type A: Mode; }
fn call_a<K: ComponentsA>() { <<K::A as Mode>::Other as Hooks>::f() }
// (b) NOT IMPLIED (expected error, only with --cfg not_implied): a where-clause on some other type.
struct Facts<K>(core::marker::PhantomData<K>);
trait ComponentsB: Sized where Facts<Self>: Hooks {}
#[cfg(not_implied)]
fn call_b<K: ComponentsB>() { <Facts<K> as Hooks>::f() } // error[E0277]: `Facts<K>: Hooks` is not satisfied
fn main() {}
