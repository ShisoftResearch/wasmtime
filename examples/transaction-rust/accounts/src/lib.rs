//! A bank with any number of accounts, kept in a persistent `Vec`.
//!
//! Every export is one transaction. A failed check aborts it: nothing it
//! staged takes effect, and the host sees an uncaught transaction failure
//! carrying the abort code. `transfer` credits before it checks the debit, so
//! an aborted transfer also tests that a partial update is rolled back.
#![no_std]

extern crate alloc;

use alloc::vec::Vec;
use wasmtime_transaction_sdk::marker::abort;
use wasmtime_transaction_sdk::{Persist, StaticRoot};

/// Abort codes the host can observe.
pub const INSUFFICIENT_FUNDS: u32 = 1;
pub const NO_SUCH_ACCOUNT: u32 = 2;
pub const REQUESTED: u32 = 3;

#[derive(Persist)]
#[repr(C)]
pub struct Bank {
    pub balances: Vec<i64>,
}

static BANK: StaticRoot<Bank> = StaticRoot::new();

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    wasmtime_transaction_sdk::transaction!(tx, {
        tx.write_root(
            &BANK,
            Bank {
                balances: Vec::new(),
            },
        );
    })
}

/// Opens an account and returns its id.
#[unsafe(no_mangle)]
pub extern "C" fn open_account(initial: i64) -> u32 {
    wasmtime_transaction_sdk::transaction!(tx, {
        let bank = tx.root_mut(&BANK);
        let bank = bank.as_mut();
        bank.balances.push(initial);
        (bank.balances.len() - 1) as u32
    })
}

/// Opens an account, then aborts: the allocation and the push are discarded.
#[unsafe(no_mangle)]
pub extern "C" fn open_account_then_abort(initial: i64) {
    wasmtime_transaction_sdk::transaction!(tx, {
        let bank = tx.root_mut(&BANK);
        bank.as_mut().balances.push(initial);
        abort(REQUESTED)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn count() -> u32 {
    wasmtime_transaction_sdk::transaction!(tx, {
        tx.root_ref(&BANK).as_ref().balances.len() as u32
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn balance(id: u32) -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        match tx.root_ref(&BANK).as_ref().balances.get(id as usize) {
            Some(balance) => *balance,
            None => abort(NO_SUCH_ACCOUNT),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn total() -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        tx.root_ref(&BANK).as_ref().balances.iter().sum()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn deposit(id: u32, amount: i64) -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        let bank = tx.root_mut(&BANK);
        match bank.as_mut().balances.get_mut(id as usize) {
            Some(balance) => {
                *balance += amount;
                *balance
            }
            None => abort(NO_SUCH_ACCOUNT),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn withdraw(id: u32, amount: i64) -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        let bank = tx.root_mut(&BANK);
        match bank.as_mut().balances.get_mut(id as usize) {
            Some(balance) if *balance >= amount => {
                *balance -= amount;
                *balance
            }
            Some(_) => abort(INSUFFICIENT_FUNDS),
            None => abort(NO_SUCH_ACCOUNT),
        }
    })
}

/// Moves `amount` from `from` to `to`, crediting first.
#[unsafe(no_mangle)]
pub extern "C" fn transfer(from: u32, to: u32, amount: i64) {
    wasmtime_transaction_sdk::transaction!(tx, {
        let bank = tx.root_mut(&BANK);
        let balances = &mut bank.as_mut().balances;
        let (from, to) = (from as usize, to as usize);
        if from >= balances.len() || to >= balances.len() {
            abort(NO_SUCH_ACCOUNT);
        }
        balances[to] += amount;
        if balances[from] < amount {
            abort(INSUFFICIENT_FUNDS);
        }
        balances[from] -= amount;
    })
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}
