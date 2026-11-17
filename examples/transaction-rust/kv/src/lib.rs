//! A key-value store on a persistent `BTreeMap`.
//!
//! This probes whether ordinary `alloc` collections with internal node
//! pointers survive the transactional rewrite: inserts split nodes, removals
//! merge them, and every node lives in the persistent heap.
#![no_std]

extern crate alloc;

use alloc::collections::BTreeMap;
use wasmtime_transaction_sdk::marker::abort;
use wasmtime_transaction_sdk::{Persist, StaticRoot};

pub const NOT_FOUND: u32 = 2;
pub const REQUESTED: u32 = 3;

/// `Persist` lists the types the SDK has vetted; this store vouches for its
/// own map.
#[repr(C)]
pub struct Map(BTreeMap<u64, i64>);

unsafe impl Persist for Map {
    const TYPE_NAME: &'static str = "Map";
}

#[derive(Persist)]
#[repr(C)]
pub struct Store {
    pub map: Map,
}

static STORE: StaticRoot<Store> = StaticRoot::new();

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    wasmtime_transaction_sdk::transaction!(tx, {
        tx.write_root(
            &STORE,
            Store {
                map: Map(BTreeMap::new()),
            },
        );
    })
}

/// Inserts `value`, returning the previous value or `i64::MIN`.
#[unsafe(no_mangle)]
pub extern "C" fn put(key: u64, value: i64) -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        let store = tx.root_mut(&STORE);
        store.as_mut().map.0.insert(key, value).unwrap_or(i64::MIN)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn put_then_abort(key: u64, value: i64) {
    wasmtime_transaction_sdk::transaction!(tx, {
        let store = tx.root_mut(&STORE);
        store.as_mut().map.0.insert(key, value);
        abort(REQUESTED)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn get(key: u64) -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        match tx.root_ref(&STORE).as_ref().map.0.get(&key) {
            Some(value) => *value,
            None => abort(NOT_FOUND),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn remove(key: u64) -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        let store = tx.root_mut(&STORE);
        match store.as_mut().map.0.remove(&key) {
            Some(value) => value,
            None => abort(NOT_FOUND),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn len() -> u32 {
    wasmtime_transaction_sdk::transaction!(tx, {
        tx.root_ref(&STORE).as_ref().map.0.len() as u32
    })
}

/// Sum of values with keys in `lo..hi`, in key order.
#[unsafe(no_mangle)]
pub extern "C" fn range_sum(lo: u64, hi: u64) -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        tx.root_ref(&STORE)
            .as_ref()
            .map
            .0
            .range(lo..hi)
            .map(|(_, value)| *value)
            .sum()
    })
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}
