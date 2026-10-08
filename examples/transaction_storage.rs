use std::path::PathBuf;
use wasmtime::error::Context;
use wasmtime::{Config, Engine, Instance, Module, Result, Store, ensure};

fn main() -> Result<()> {
    let mut arguments = std::env::args_os().skip(1);
    let mode = arguments
        .next()
        .context("usage: transaction_storage <create|open> <directory>")?;
    let directory = PathBuf::from(
        arguments
            .next()
            .context("usage: transaction_storage <create|open> <directory>")?,
    );
    ensure!(arguments.next().is_none(), "unexpected extra argument");
    ensure!(
        mode == "create" || mode == "open",
        "mode must be create or open"
    );
    if mode == "create" {
        std::fs::create_dir_all(&directory)?;
    }
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, include_str!("transaction_storage.wat"))?;
    let mut store = Store::new(&engine, ());
    let memory_path = directory.join("bank.memory");
    let log_path = directory.join("bank.log");
    if mode == "create" {
        store.create_transaction_storage(&module, &memory_path, &log_path, 64)?;
    } else {
        store.open_transaction_storage(&module, &memory_path, &log_path)?;
    }
    let instance = Instance::new(&mut store, &module, &[])?;
    let balance = instance.get_typed_func::<(), i64>(&mut store, "balance")?;
    let before = balance.call(&mut store, ())?;
    let committed = instance
        .get_typed_func::<i64, i64>(&mut store, "withdraw")?
        .call(&mut store, 25)?;
    let abort_code = instance
        .get_typed_func::<i64, i32>(&mut store, "abort")?
        .call(&mut store, 100)?;
    ensure!(
        abort_code == 7 && balance.call(&mut store, ())? == committed,
        "abort did not restore the committed balance"
    );
    ensure!(
        instance
            .get_typed_func::<(), i32>(&mut store, "aliases")?
            .call(&mut store, ())?
            == 1,
        "account aliases lost identity"
    );
    println!("balance: {before} -> {committed}; abort: {abort_code}; aliases: preserved");
    Ok(())
}
