// fn_delegation (`reuse`): the forwarding layers (state/mutator.rs wrappers; impl bodies that
// only call `state.direct_*`) written as one line each, with signatures taken from the target.
#![feature(fn_delegation)]
#![allow(dead_code, incomplete_features)]
struct State { enabled: core::cell::Cell<bool>, epoch: core::cell::Cell<u32> }
mod direct {
    use super::State;
    pub fn set_mutator_enabled(state: &State, enabled: bool) -> bool { state.enabled.replace(enabled) }
    pub fn bump_mutator_workspace(state: &State) { state.epoch.set(state.epoch.get() + 1) }
}
trait MutatorHooks {
    fn set_mutator_enabled(state: &State, enabled: bool) -> bool;
    fn bump_mutator_workspace(state: &State);
}
struct Offset;
impl MutatorHooks for Offset {
    reuse direct::{set_mutator_enabled, bump_mutator_workspace};
}
// The other direction: inherent wrappers on the state that forward to the selected mode.
impl State {
    reuse <Offset as MutatorHooks>::{set_mutator_enabled, bump_mutator_workspace};
}
fn main() {
    let s = State { enabled: false.into(), epoch: 0.into() };
    // The targets take `state`, not `self`, so the reused items are associated functions.
    let was = State::set_mutator_enabled(&s, true); State::bump_mutator_workspace(&s);
    println!("{was} {} {}", s.enabled.get(), s.epoch.get());
}
