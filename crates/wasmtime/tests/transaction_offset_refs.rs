#![cfg(all(
    feature = "transaction-address-offset",
    feature = "cranelift",
    feature = "wat",
    unix
))]

use std::collections::BTreeMap;
use std::path::Path;
use wasmtime::_internal::transaction_persistence::{
    module_fingerprint_bytes_for_test, reopen_and_recover_file_backed_region,
};
use wasmtime::{
    Config, Engine, Instance, Module, Result, Store, TransactionBuildComponents,
    TransactionLoggingScheme, TransactionModuleNamespace, TransactionVisibilityMode, ValRaw,
};

const GRAPH: &str = r#"
(module
  (type $Node (tstruct
    (field $value (mut i32))
    (field $next (mut (tref null $Node)))
    (field $alias (mut (tref null $Node)))))
  (type $References (tarray (mut (tref null $Node))))
  (pglobal $root (mut (tref null $Node)) (tref.null $Node))
  (pglobal $references (mut (tref null $References)) (tref.null $References))
  (tfunc $initialize
    (local $r (tref null write $Node))
    (local $c (tref null write $Node))
    (if (tref.is_null (tglobal.get $root))
      (then
        (local.set $r (tstruct.new $Node (i32.const 10) (tref.null $Node) (tref.null $Node)))
        (local.set $c (tstruct.new $Node (i32.const 20) (local.get $r) (local.get $r)))
        (tstruct.set $Node $next (local.get $r) (local.get $c))
        (tstruct.set $Node $alias (local.get $r) (local.get $c))
        (tglobal.set $root (local.get $r))
        (tglobal.set $references (tarray.new_fixed $References 3
          (local.get $r) (local.get $c) (local.get $c))))))
  (func $start (tblock ((tcall $initialize)) (else (drop) unreachable)))
  (start $start)
  (tfunc (export "read") (result i32 i32 i32 i32)
    (local $r (tref null read $Node))
    (local $c (tref null read $Node))
    (local $a (tref null read $References))
    (local.set $r (tref.cast_read (tglobal.get $root)))
    (local.set $c (tref.cast_read (tstruct.get $Node $next (local.get $r))))
    (local.set $a (tref.cast_read (tglobal.get $references)))
    (tstruct.get $Node $value (local.get $r))
    (tstruct.get $Node $value (local.get $c))
    (i32.and
      (i32.and
        (tref.eq (local.get $c) (tstruct.get $Node $alias (local.get $r)))
        (tref.eq (local.get $r) (tstruct.get $Node $next (local.get $c))))
      (i32.and
        (tref.eq (local.get $r) (tarray.get $References (local.get $a) (i32.const 0)))
        (tref.eq (tarray.get $References (local.get $a) (i32.const 1))
          (tarray.get $References (local.get $a) (i32.const 2)))))
    (tarray.len (local.get $a)))
  (tfunc $write (export "write") (param $value i32) (param $child i32)
    (local $r (tref null write $Node))
    (local $c (tref null write $Node))
    (local.set $r (tref.cast_write (tglobal.get $root)))
    (local.set $c (tref.cast_write (tstruct.get $Node $next (local.get $r))))
    (tstruct.set $Node $value (local.get $r) (local.get $value))
    (tstruct.set $Node $value (local.get $c) (local.get $child))
    (tarray.set $References (tref.cast_write (tglobal.get $references))
      (i32.const 2) (local.get $c)))
  (tfunc $root_ref (export "raw_root") (result (tref null $Node)) (tglobal.get $root))
  (func (export "write_with_live_aliases")
    (param $value i32) (param $child i32) (param $scalar i64)
    (result (tref null $Node) (tref null $Node) i64)
    (local $alias (tref null $Node))
    (local.set $alias
      (tblock (result (tref null $Node))
        ((tcall $root_ref)) (else (drop) unreachable)))
    ;; Keep both an operand and a local live across a real file-backed LP.
    (local.get $alias)
    (tblock ((tcall $write (local.get $value) (local.get $child)))
      (else (drop) unreachable))
    (local.get $alias)
    ;; Its bits deliberately equal the old physical root; it is not a root.
    (local.get $scalar)))
"#;

const BLOCK_SIZE: usize = 512 * 1024;
const OFFSET_MASK: u64 = (1 << 51) - 4;

fn engine() -> Result<Engine> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    // Direct reference fixups require real compiler safepoints, not debug frames.
    #[cfg(feature = "debug")]
    config.guest_debug(false);
    Engine::new(&config)
}

fn instantiate(store: &mut Store<()>, module: &Module, bytes: &[u8]) -> Result<Instance> {
    Instance::new_with_transaction_module_namespace(
        store,
        module,
        &[],
        TransactionModuleNamespace::new(module_fingerprint_bytes_for_test(bytes)),
    )
}

fn read(store: &mut Store<()>, instance: &Instance) -> Result<(i32, i32, i32, i32)> {
    instance
        .get_typed_func::<(), (i32, i32, i32, i32)>(&mut *store, "read")?
        .call(store, ())
}

fn raw_root(store: &mut Store<()>, instance: &Instance) -> Result<u64> {
    let function = instance.get_func(&mut *store, "raw_root").unwrap();
    let ty = function.ty(&*store);
    assert_eq!(ty.params().len(), 0);
    assert_eq!(ty.results().len(), 1);
    let mut result = [ValRaw::null()];
    // SAFETY: the fixed module export takes no parameters and returns exactly
    // one transactional reference. Inspect the raw result immediately; it is
    // never fed back into Wasm or retained as a live GC root across a call.
    unsafe {
        function.call_unchecked(&mut *store, &mut result[..])?;
    }
    Ok(result[0].get_transactionref())
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// Verify the raw word by reading its addressed native header directly. No
/// identity directory supplies an address, even in this assertion helper.
fn addressed_record<'a>(image: &'a [u8], raw: u64, cached_identity: Option<u64>) -> &'a [u8] {
    assert_eq!(raw & 3, 2);
    let offset = usize::try_from(raw & OFFSET_MASK).unwrap();
    assert!(
        offset >= BLOCK_SIZE,
        "raw reference {raw:#x} addresses metadata, not an object record"
    );
    assert_eq!(offset & 3, 0);
    let generation = (raw >> 51) as u32;
    assert!(generation <= 8191);
    let block_table = u32_at(image, 12) as usize * BLOCK_SIZE;
    let block_meta = block_table + offset / BLOCK_SIZE * 32;
    assert_eq!(u32_at(image, block_meta + 4), generation);
    let outer_len = u32_at(image, offset + 16) as usize;
    let inner = &image[offset + 24..offset + 24 + outer_len];
    assert_eq!(u64_at(inner, 0) as usize, outer_len);
    assert_ne!(
        u16::from_le_bytes(inner[22..24].try_into().unwrap()) & 0x8000,
        0
    );
    let id = u64_at(inner, 8);
    if let Some(cached) = cached_identity {
        assert_eq!(id, cached);
    }
    assert_ne!(
        raw,
        id + 1,
        "durable address is still a logical ID encoding"
    );
    inner
}

fn inspect_cold_file(path: &Path, raw_root: u64) -> Result<Vec<u64>> {
    let recovered = reopen_and_recover_file_backed_region(path)?;
    assert_eq!(recovered.root_object_ids.len(), 2);
    assert_eq!(recovered.object_winners.len(), 3);
    let image = std::fs::read(path)?;
    let current = recovered
        .object_winners
        .iter()
        .map(|winner| (winner.object_id, winner))
        .collect::<BTreeMap<_, _>>();
    let root = addressed_record(&image, raw_root, None);
    let root_id = u64_at(root, 8);
    assert!(recovered.root_object_ids.contains(&root_id));
    // A root alias addresses the first physical version; after updates it is
    // the head of a forward chain whose tip is the recovered winner.
    let winner = &current[&root_id].record_bytes;
    if root != winner.as_slice() {
        assert_eq!(u64_at(winner, 8), root_id);
        assert!(
            u32_at(winner, 16) > u32_at(root, 16),
            "recovered root winner is not a newer version of the root alias"
        );
    }
    let mut edges = 0;
    let mut four_aligned_only = false;
    for winner in &recovered.object_winners {
        let bytes = &winner.record_bytes;
        let kind = u16::from_le_bytes(bytes[20..22].try_into().unwrap());
        let start = if kind == 1 {
            40
        } else {
            assert_eq!(kind, 0);
            32
        };
        assert_eq!((bytes.len() - start) % 20, 0);
        for slot in bytes[start..].chunks_exact(20) {
            let tag = u32_at(slot, 0);
            assert_ne!(tag, 5, "legacy durable ID reference survived serialization");
            if tag != 9 {
                continue;
            }
            let raw = u64_at(slot, 4);
            let encoded_identity = u64_at(slot, 12);
            if raw == 0 {
                assert_eq!(encoded_identity, 0);
                continue;
            }
            let id = encoded_identity.checked_sub(1).unwrap();
            let child = addressed_record(&image, raw, Some(id));
            assert_eq!(child, current[&id].record_bytes);
            four_aligned_only |= (raw & OFFSET_MASK) & 7 == 4;
            edges += 1;
        }
    }
    assert_eq!(edges, 7); // two cyclic struct edges each, plus three array edges
    assert!(
        four_aligned_only,
        "test did not exercise a four-byte-only native offset"
    );
    Ok(recovered.root_object_ids)
}

#[test]
fn native_wasm_cyclic_direct_graph_survives_updates_and_cold_recovery() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("objects");
    let bytes = wat::parse_str(GRAPH)?;
    let first_raw;
    let updated_raw;
    let stable_root_id;
    {
        let engine = engine()?;
        let module = Module::new(&engine, &bytes)?;
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 128)?;
        let instance = instantiate(&mut store, &module, &bytes)?;
        assert_eq!(read(&mut store, &instance)?, (10, 20, 1, 3));
        first_raw = raw_root(&mut store, &instance)?;
        let image = std::fs::read(&log)?;
        stable_root_id = u64_at(addressed_record(&image, first_raw, None), 8);
        assert_eq!(
            u32_at(
                addressed_record(&image, first_raw, Some(stable_root_id)),
                36
            ),
            10
        );
        let update = instance
            .get_func(&mut store, "write_with_live_aliases")
            .unwrap();
        let mut slots = [
            ValRaw::i32(42),
            ValRaw::i32(99),
            ValRaw::i64(first_raw as i64),
        ];
        // SAFETY: three initialized scalar parameters match the fixed fixture;
        // the same allocation has space for its two TRef results and one i64.
        unsafe {
            update.call_unchecked(&mut store, &mut slots[..])?;
        }

        assert_eq!(read(&mut store, &instance)?, (42, 99, 1, 3));
        updated_raw = raw_root(&mut store, &instance)?;
        // Forward-chain publication appends a fresh physical record for the
        // new version and never relocates a persistent word: the live operand
        // and local keep the alias they held, which still addresses the root.
        assert_eq!(
            slots[0].get_transactionref(),
            first_raw,
            "live operand alias was rewritten at commit"
        );
        assert_eq!(
            slots[1].get_transactionref(),
            first_raw,
            "live local alias was rewritten at commit"
        );
        assert_eq!(
            slots[2].get_i64() as u64,
            first_raw,
            "pointer-shaped scalar was rewritten"
        );
        let image = std::fs::read(&log)?;
        let old = addressed_record(&image, first_raw, Some(stable_root_id));
        if TransactionBuildComponents::compiled().logging == TransactionLoggingScheme::Zero {
            assert_eq!(
                u32_at(old, 36),
                10,
                "the superseded physical version was overwritten"
            );
        } else {
            // Undo/Redo: the object's one record is its home, overwritten in
            // place (in-place offset design, D1).
            assert_eq!(u32_at(old, 36), 42, "the in-place home was not overwritten");
        }
        let fresh = addressed_record(&image, updated_raw, Some(stable_root_id));
        match TransactionBuildComponents::compiled().visibility {
            // A single-version pglobal holds the guest's word, so the
            // unchanged root keeps the alias it was published with.
            TransactionVisibilityMode::SingleVersion => assert_eq!(
                updated_raw, first_raw,
                "forward-chain publication moved the root alias"
            ),
            // An MVCC pglobal version holds the object identity (snapshots
            // are shared across Stores) and each read names the newest
            // committed record of the chain. Both words are aliases of one
            // identity; `tref.eq` compares identities (`read` checks it).
            // Zero appends a fresh record, so the newest record has a new
            // word. Undo/Redo keep one record per object, its home,
            // overwritten in place (in-place offset design, D1): the chain
            // stays a singleton and the newest record is the home itself.
            TransactionVisibilityMode::Mvcc => {
                if TransactionBuildComponents::compiled().logging == TransactionLoggingScheme::Zero
                {
                    assert_ne!(updated_raw, first_raw, "MVCC root read kept the old record");
                } else {
                    assert_eq!(updated_raw, first_raw, "the in-place home's word changed");
                }
                assert_eq!(
                    u32_at(fresh, 36),
                    42,
                    "MVCC root read missed the new version"
                );
            }
        }
    }
    let root_ids = inspect_cold_file(&log, updated_raw)?;
    let final_raw;
    {
        // A fresh Engine and Store force native-file recovery and type rebinding.
        let engine = engine()?;
        let _unrelated = Module::new(&engine, "(module (type (struct (field f64))))")?;
        let module = Module::new(&engine, &bytes)?;
        let mut store = Store::new(&engine, ());
        store.open_transaction_storage(&module, &memory, &log)?;
        let instance = instantiate(&mut store, &module, &bytes)?;
        assert_eq!(read(&mut store, &instance)?, (42, 99, 1, 3));
        instance
            .get_typed_func::<(i32, i32), ()>(&mut store, "write")?
            .call(&mut store, (77, 88))?;
        assert_eq!(read(&mut store, &instance)?, (77, 88, 1, 3));
        final_raw = raw_root(&mut store, &instance)?;
        addressed_record(&std::fs::read(&log)?, final_raw, Some(stable_root_id));
    }
    assert_eq!(inspect_cold_file(&log, final_raw)?, root_ids);
    {
        let engine = engine()?;
        let module = Module::new(&engine, &bytes)?;
        let mut store = Store::new(&engine, ());
        store.open_transaction_storage(&module, &memory, &log)?;
        let instance = instantiate(&mut store, &module, &bytes)?;
        assert_eq!(read(&mut store, &instance)?, (77, 88, 1, 3));
    }
    Ok(())
}

#[test]
fn native_recovery_rejects_root_address_or_generation_mismatch_before_rebinding() -> Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("objects");
    let bytes = wat::parse_str(GRAPH)?;
    let raw;
    {
        let engine = engine()?;
        let module = Module::new(&engine, &bytes)?;
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 128)?;
        let instance = instantiate(&mut store, &module, &bytes)?;
        raw = raw_root(&mut store, &instance)?;
    }
    let original = std::fs::read(&log)?;
    let root = addressed_record(&original, raw, None);
    let identity = u64_at(root, 8);
    let other_address = u64_at(root, 32 + 20 + 4);
    assert_ne!(other_address, raw);
    let recovered = reopen_and_recover_file_backed_region(&log)?;
    // The public recovery summary deliberately omits addresses. Find the
    // descriptor in the image and require its outer header to be a selected
    // winner; no test-only runtime address resolver is needed.
    let mut descriptor = [0_u8; 16];
    descriptor[..8].copy_from_slice(&raw.to_le_bytes());
    descriptor[8..].copy_from_slice(&(identity + 1).to_le_bytes());
    let root_slots = original
        .windows(16)
        .enumerate()
        .filter_map(|(payload, bytes)| {
            if payload < 24 || payload % 4 != 0 || bytes != descriptor {
                return None;
            }
            let record = payload - 24;
            (u32_at(&original, record + 16) == 16
                && recovered.winners.iter().any(|winner| {
                    winner.logical_id == u64_at(&original, record)
                        && winner.version == u32_at(&original, record + 8)
                }))
            .then_some(payload)
        })
        .collect::<Vec<_>>();
    assert_eq!(root_slots.len(), 1, "one selected physical root descriptor");
    let root_slot = root_slots[0];
    for (bad, expected_error) in [
        (raw ^ (1 << 51), "direct root physical generation"),
        (
            other_address,
            "direct root physical address does not match cached identity",
        ),
    ] {
        // Keep the durable cached identity unchanged. Only the physical word is
        // corrupted; identity-based reconstruction must not conceal the error.
        let mut file = std::fs::OpenOptions::new().write(true).open(&log)?;
        file.seek(SeekFrom::Start(root_slot as u64))?;
        file.write_all(&bad.to_le_bytes())?;
        file.sync_data()?;
        drop(file);
        let before = std::fs::read(&log)?;
        let engine = engine()?;
        let module = Module::new(&engine, &bytes)?;
        let mut store = Store::new(&engine, ());
        let error = store
            .open_transaction_storage(&module, &memory, &log)
            .unwrap_err();
        assert!(format!("{error:#}").contains(expected_error), "{error:#}");
        assert_eq!(
            std::fs::read(&log)?,
            before,
            "invalid root recovery changed storage"
        );
    }
    Ok(())
}
