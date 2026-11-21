// #[diagnostic::on_unimplemented] on the traits only the selected variant implements
// (ObjectAccessAddressing for the selected mode, CommitDriver for the selected visibility).
#![allow(dead_code, unexpected_cfgs)]
pub trait Addressing {} pub trait Visibility {}
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not the addressing mode selected for this build",
    label = "object reads exist only for `SelectedAddressing`",
    note = "`ObjectAccessAddressing` is implemented in the mode's own module (`addressing/offset.rs`, `state/table_mutator.rs`), which is compiled only when the mode is selected",
    note = "call it through `SelectedAddressing`, or add the impl next to the mode's state read paths"
)]
pub trait ObjectAccessAddressing: Addressing { fn read_field(raw: u64) -> u64; }
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no commit driver in this build",
    note = "`CommitDriver` is implemented for `SelectedVisibility` only: in `vm/libcalls/single_version_commit.rs` or `vm/libcalls/mvcc_commit.rs`"
)]
pub trait CommitDriver: Visibility { fn commit() -> u32; }
pub struct Table; pub struct Offset; pub struct SingleVersion; pub struct Mvcc;
impl Addressing for Table {} impl Addressing for Offset {}
impl Visibility for SingleVersion {} impl Visibility for Mvcc {}
impl ObjectAccessAddressing for Offset { fn read_field(raw: u64) -> u64 { raw & 0xff } }
impl CommitDriver for SingleVersion { fn commit() -> u32 { 1 } }
fn main() {
    println!("{} {}", <Offset as ObjectAccessAddressing>::read_field(0x1234), <SingleVersion as CommitDriver>::commit());
    #[cfg(reject)] { <Table as ObjectAccessAddressing>::read_field(1); <Mvcc as CommitDriver>::commit(); }
}
