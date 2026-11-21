// contracts (experimental): pre/postconditions on a hook, checked when contract checks are enabled.
#![feature(contracts)]
#![allow(dead_code, incomplete_features)]
use core::contracts::{ensures, requires};
#[requires(handle < (1 << 30))]
#[ensures(|raw: &u64| *raw & 1 == 0 && *raw != 0)]
fn encode_volatile(handle: u32) -> u64 { ((handle as u64) + 1) << 1 }
fn main() { println!("{}", encode_volatile(5)); }
