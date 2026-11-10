//! Disk-backed GC relocation experiment with compile-selected addressing.
//!
//! This crate exercises the storage/collector contract. Wasmtime still requires
//! a stack-map adapter before raw offsets can be exposed to Wasm code.
mod addressing;
mod storage;

#[cfg(feature = "address-object-table")]
pub use addressing::object_table::ObjectTable;
#[cfg(feature = "address-offset")]
pub use addressing::offset::{DirectReferenceRewriter, Offsets};
pub use addressing::{Addressing, GcRelocation, RelocationRequirements};
pub use storage::{
    CopyPlan, EXTENT_BYTES, GcReport, GraphStore, InitialNode, Location, PreparedCopy, Record,
    Root, RootKind, Stats,
};

#[cfg(not(any(feature = "address-offset", feature = "address-object-table")))]
compile_error!("select one addressing policy");
#[cfg(all(
    feature = "address-offset",
    feature = "address-object-table",
    not(feature = "comparison")
))]
compile_error!("select one addressing policy, or comparison explicitly");
