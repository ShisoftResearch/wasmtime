// cfg_select! (stable 1.95): one block per selection instead of N cfg-gated aliases.
// Build with: (nothing) | --cfg offset | --cfg cc_nowait | --cfg cc_occ | --cfg cc_nowait --cfg cc_occ (must fail)
#![allow(dead_code, unexpected_cfgs)]
pub struct ObjectTable; pub struct PersistentOffset;
pub struct LockBased; pub struct NoWaitAbort; pub struct Optimistic;

// Two-way selection, with the facts mirror chosen in the same arm.
cfg_select! {
    offset => {
        pub type SelectedAddressing = PersistentOffset;
        pub const SELECTED_IS_OFFSET: bool = true;
        pub type RefBits = u64;
    }
    _ => {
        pub type SelectedAddressing = ObjectTable;
        pub const SELECTED_IS_OFFSET: bool = false;
        pub type RefBits = u32;
    }
}
// N-way selection. First match wins, so exclusivity is NOT checked by the macro itself:
// an explicit first arm (or build.rs) must reject two features.
cfg_select! {
    any(all(cc_nowait, cc_occ), all(cc_nowait, cc_lock), all(cc_occ, cc_lock)) => {
        compile_error!("select exactly one concurrency-control feature");
    }
    cc_nowait => { pub type SelectedCc = NoWaitAbort; }
    cc_occ => { pub type SelectedCc = Optimistic; }
    _ => { pub type SelectedCc = LockBased; }   // or `_ => compile_error!(...)` when there is no default
}
// Expression position works too.
pub const CC_NAME: &str = cfg_select! { cc_nowait => "nowait", cc_occ => "occ", _ => "lock" };
fn main() {
    println!("{} {} {} {}", SELECTED_IS_OFFSET, core::mem::size_of::<RefBits>(), core::any::type_name::<SelectedCc>(), CC_NAME);
}
