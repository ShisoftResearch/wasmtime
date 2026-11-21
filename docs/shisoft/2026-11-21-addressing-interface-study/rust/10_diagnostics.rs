// #[diagnostic::on_unimplemented] (stable 1.78) and #[diagnostic::do_not_recommend] (stable 1.85):
// implementer-facing errors that say what to do.
#![allow(dead_code)]
trait Addressing {}
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not this build's addressing mode, so it has no object read paths",
    label = "object reads exist only for `SelectedAddressing`",
    note = "implement `ObjectAccess` in the mode's own module (e.g. `addressing/offset.rs`), compiled only with its feature"
)]
trait ObjectAccess: Addressing { fn read_field(raw: u64) -> u64; }
struct Table; struct Offset;
impl Addressing for Table {} impl Addressing for Offset {}
impl ObjectAccess for Offset { fn read_field(raw: u64) -> u64 { raw & 0xff } }
// A blanket helper impl that should not be suggested in errors.
trait Describe { fn describe() -> &'static str; }
#[diagnostic::do_not_recommend]
impl<A: ObjectAccess> Describe for A { fn describe() -> &'static str { "reads" } }
fn read<A: ObjectAccess>(raw: u64) -> u64 { A::read_field(raw) }
fn main() { println!("{} {}", read::<Offset>(0x1234), <Offset as Describe>::describe()); #[cfg(reject)] read::<Table>(1); }
