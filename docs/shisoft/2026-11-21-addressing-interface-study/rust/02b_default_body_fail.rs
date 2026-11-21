// EXPECTED TO FAIL: a default method body cannot rely on the associated type's default.
#![feature(associated_type_defaults)]
trait CommitHooks {
    type Prepared = ();
    fn prepare() -> Self::Prepared { () }   // error: expected associated type, found `()`
}
fn main() {}
