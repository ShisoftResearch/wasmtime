// A bound on a fact (formerly `associated_const_equality`, now part of min_generic_const_args):
// hooks that only make sense for one value of a fact demand it in their signature.
#![feature(min_generic_const_args)]
#![allow(dead_code, incomplete_features)]
trait Addressing { type const MUTABLE_HOMES: bool; }
struct Table; struct Volatile;
impl Addressing for Table { type const MUTABLE_HOMES: bool = true; }
impl Addressing for Volatile { type const MUTABLE_HOMES: bool = false; }
fn finalize_home_updates<A: Addressing<MUTABLE_HOMES = true>>() -> &'static str { "homes" }
fn main() {
    println!("{}", finalize_home_updates::<Table>());
    #[cfg(reject)] finalize_home_updates::<Volatile>(); // expected error with --cfg reject
}
