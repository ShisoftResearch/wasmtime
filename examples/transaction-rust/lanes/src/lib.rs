//! Per-worker lanes of persistent linked lists.
//!
//! Each worker pushes only to its own lane, and every lane sits in its own
//! conflict granule, so the workers share no application data. Every push
//! allocates a node, so whatever conflicts remain come from the persistent
//! allocator.
#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use wasmtime_transaction_sdk::marker::abort;
use wasmtime_transaction_sdk::{Persist, StaticRoot};

pub const LANES: usize = 8;
pub const NO_SUCH_LANE: u32 = 2;

#[repr(C)]
pub struct Node {
    pub value: i64,
    pub next: Option<Box<Node>>,
}

/// One cache line, which is one tmemory conflict granule.
#[repr(C, align(64))]
pub struct Lane {
    pub head: Option<Box<Node>>,
    pub len: u32,
    pub sum: i64,
}

#[repr(C)]
pub struct Lanes {
    pub lanes: [Lane; LANES],
}

unsafe impl Persist for Lanes {
    const TYPE_NAME: &'static str = "Lanes";
}

static LANES_ROOT: StaticRoot<Lanes> = StaticRoot::new();

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    wasmtime_transaction_sdk::transaction!(tx, {
        tx.write_root(
            &LANES_ROOT,
            Lanes {
                lanes: [const {
                    Lane {
                        head: None,
                        len: 0,
                        sum: 0,
                    }
                }; LANES],
            },
        );
    })
}

/// Pushes `value` onto `lane`, returning the lane's new length.
#[unsafe(no_mangle)]
pub extern "C" fn push(lane: u32, value: i64) -> u32 {
    wasmtime_transaction_sdk::transaction!(tx, {
        let root = tx.root_mut(&LANES_ROOT);
        let Some(lane) = root.as_mut().lanes.get_mut(lane as usize) else {
            abort(NO_SUCH_LANE)
        };
        let next = lane.head.take();
        lane.head = Some(Box::new(Node { value, next }));
        lane.len += 1;
        lane.sum += value;
        lane.len
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn len(lane: u32) -> u32 {
    wasmtime_transaction_sdk::transaction!(tx, {
        match tx.root_ref(&LANES_ROOT).as_ref().lanes.get(lane as usize) {
            Some(lane) => lane.len,
            None => abort(NO_SUCH_LANE),
        }
    })
}

/// Walks the lane's nodes: their count, and whether their values add up to the
/// running sum kept beside the head. Returns the walked sum, or aborts.
#[unsafe(no_mangle)]
pub extern "C" fn walk(lane: u32) -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        let Some(lane) = tx.root_ref(&LANES_ROOT).as_ref().lanes.get(lane as usize) else {
            abort(NO_SUCH_LANE)
        };
        let mut count = 0u32;
        let mut sum = 0i64;
        let mut node = lane.head.as_deref();
        while let Some(current) = node {
            count += 1;
            sum += current.value;
            node = current.next.as_deref();
        }
        if count != lane.len || sum != lane.sum {
            abort(1)
        }
        sum
    })
}

/// The chunk this instance allocates from (zero before its first committed
/// claim). The hint is a transactional global, so it is read in a transaction.
#[unsafe(no_mangle)]
pub extern "C" fn current_chunk() -> u32 {
    wasmtime_transaction_sdk::transaction!(_tx, {
        wasmtime_transaction_sdk::alloc::current_chunk()
    })
}

/// Aborts inside a transaction with code 7 (allocator-depth regression test).
#[unsafe(no_mangle)]
pub extern "C" fn abort_inside() -> u32 {
    wasmtime_transaction_sdk::transaction!(_tx, {
        let _scratch = Box::new(0u64);
        abort(7)
    })
}

/// Allocates outside any transaction and returns the address; volatile
/// addresses carry no persistent-pointer tag.
#[unsafe(no_mangle)]
pub extern "C" fn volatile_probe() -> u32 {
    Box::into_raw(Box::new(0x5a_u64)) as u32
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}
