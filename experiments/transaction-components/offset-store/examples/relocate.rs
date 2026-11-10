use std::path::PathBuf;
use transaction_offset_store::*;

#[cfg(feature = "address-offset")]
type Selected = Offsets;
#[cfg(all(not(feature = "address-offset"), feature = "address-object-table"))]
type Selected = ObjectTable;

fn main() -> std::io::Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .expect("pass a fresh storage directory");
    let nodes = [
        InitialNode {
            value: 10,
            references: [Some(1), None],
        },
        InitialNode {
            value: 20,
            references: [Some(0), None],
        },
        InitialNode {
            value: 99,
            references: [None, None],
        },
    ];
    let mut store = GraphStore::<Selected>::create(&path, &nodes, &[(1, 0)])?;
    let local = store.root(1, RootKind::Local)?;
    let register = store.duplicate_root(&local, RootKind::Register)?;
    store.retain(1, &[&local])?;
    let before = local.raw_reference();
    let report = store.collect()?;
    println!(
        "addressing={:?}, before={before:#x}, after={:#x}",
        Selected::REQUIREMENTS,
        local.raw_reference()
    );
    println!(
        "copied={}, rewritten_slots={}, resident_object_entries={}",
        report.copied_objects,
        report.rewritten_live_slots,
        store.resident_object_entries()
    );
    assert_eq!(local.raw_reference(), register.raw_reference());
    assert_eq!(store.read(&register)?.value, 10);
    drop(store);
    let mut recovered = GraphStore::<Selected>::open(&path)?;
    let root = recovered.retained_root(1, 0, RootKind::Host)?;
    assert_eq!(recovered.read(&root)?.value, 10);
    println!("cycle, aliases and retained graph recovered");
    Ok(())
}
