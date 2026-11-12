//! Actual-file execution-ownership integration; hook after the ownership API is
//! frozen. Fixtures contain one rooted scalar object and a complete mixed LP
//! transaction, not synthetic storage identity or an owner permission boolean.
#![cfg(unix)]

use super::super::*;
use super::*;
use crate::runtime::transaction::persist::{TxDurableLog, shared_allocator_lock_for_storage};
use crate::runtime::transaction::region_runtime::SourceKey;
use crate::runtime::transaction::{TransactionConfig, TransactionRegionRuntime};
use crate::runtime::vm::block_region::{
    FileBackedMemoryBlockRegion, StorageBackingPin, file_backed_region_storage_incarnation,
    io_measurement,
};
use crate::{Engine, Store};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

struct ExecutionFiles {
    _directory: tempfile::TempDir,
    path: PathBuf,
    hard_link: PathBuf,
    cloned: PathBuf,
    source: SourceKey,
}
impl ExecutionFiles {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("authority");
        let hard_link = directory.path().join("same-inode");
        let cloned = directory.path().join("copied-incarnation");
        let source = {
            let mut log = TxDurableLog::create_file_backed(&path, 32)?;
            let layout = test_layout();
            log.ensure_type_layout(&layout)?;
            let values = [
                test_publication_with(41, 7, layout.id().get(), 99),
                PendingPublication::persistent_global_root(0, 1, [Some(41)])?,
            ];
            let mut fixture =
                crate::runtime::transaction::persist::test_support::PublicationFixture::default();
            let markers = crate::runtime::transaction::persist::test_support::publish_bound_publications_for_test(
                &mut log, &mut fixture, 11, &values,
            )?;
            let first = markers[0];
            drop(log);
            let region = FileBackedMemoryBlockRegion::open_for_test(&path)?;
            let meta = region.block_meta(first.chunk_start_block)?;
            let inc = region.storage_incarnation()?;
            let source = Some(SourceKey {
                incarnation_high: inc.high,
                incarnation_low: inc.low,
                region: 0,
                chunk: first.chunk_start_block,
                span_blocks: meta.chunk_blocks,
                generation: meta.generation,
            });
            let source = source.context("fixture did not publish object data")?;
            source.validate()?;
            source
        }; // No mapping survives fixture construction.
        std::fs::hard_link(&path, &hard_link)?;
        std::fs::copy(&path, &cloned)?;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&cloned)?
            .sync_all()?;
        Ok(Self {
            _directory: directory,
            path,
            hard_link,
            cloned,
            source,
        })
    }
    fn bytes(&self) -> Result<Vec<u8>> {
        Ok(std::fs::read(&self.path)?)
    }
}

/// A real Store owns the runtime attachment. Do not replace this with an
/// invented attached-store count or a metadata-only execution permission.
fn attached_store(engine: &Engine, runtime: TransactionRegionRuntime) -> Result<Store<()>> {
    let mut store = Store::new(engine, ());
    store.transaction_attach_region_runtime_for_test(runtime, TransactionConfig::default())?;
    Ok(store)
}

/// Measurements begin outside all callbacks so an ownership rejection cannot
/// hide an allocator repair or materialization callback before returning Err.
fn without_repair_io<T>(action: impl FnOnce() -> T) -> T {
    let _measure = io_measurement::begin();
    let result = action();
    let io = io_measurement::snapshot();
    assert_eq!(io.write_attempted_calls, 0);
    assert_eq!(io.flush_attempted_calls, 0);
    assert_eq!(io.fence_data_attempted_calls, 0);
    assert_eq!(io.fence_all_attempted_calls, 0);
    result
}

fn materialize_fixture(
    recovered: &crate::runtime::vm::RecoveredRegion,
    source: &dyn crate::runtime::vm::block_region::MappedRegionSource,
    recoveries: &AtomicUsize,
    materializations: &AtomicUsize,
) -> Result<()> {
    recoveries.fetch_add(1, Ordering::SeqCst);
    assert_eq!(recovered.root_object_ids, [41]);
    materializations.fetch_add(1, Ordering::SeqCst);
    let live = recovered.materialize_reachable_objects()?;
    assert_eq!(live.len(), 1);
    assert_eq!((live[0].object_id, live[0].version), (41, 7));
    let expected = test_publication_with(41, 7, test_layout().id().get(), 99);
    // A scalar native record keeps its body and sets both DIRECT and CHAIN bits.
    #[cfg(feature = "transaction-address-offset")]
    let expected = {
        let mut expected = expected;
        let mut header =
            crate::runtime::transaction::TxObjectHeader::read_from_prefix(&expected.payload)?;
        header.flags |= crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG
            | crate::runtime::transaction::persist::direct_chain_format::CHAIN_RECORD_FLAG;
        expected.payload[..core::mem::size_of_val(&header)].copy_from_slice(&header.as_bytes());
        expected
    };
    live[0].with_source_record_bytes(source, &mut |bytes| {
        assert_eq!(bytes, expected.payload.as_slice());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn execution_owner_independent_attached_stores_reject_before_callback_or_repair_io() -> Result<()> {
    let files = ExecutionFiles::new()?;
    let engine = Engine::default();
    let first = TransactionRegionRuntime::default();
    let second = TransactionRegionRuntime::default();
    let _first_store = attached_store(&engine, first.clone())?;
    let _second_store = attached_store(&engine, second.clone())?;
    let operation = shared_allocator_lock_for_storage(
        StorageBackingPin::open_existing(&files.path)?.key().clone(),
        None,
    )?;
    let recoveries = AtomicUsize::new(0);
    let materializations = AtomicUsize::new(0);
    let log = TxDurableLog::open_file_backed_with_allocator_lock_during_transition(
        &files.path,
        operation.clone(),
        first.storage_execution_owner()?,
        |log, recovered, source, _, _| {
            materialize_fixture(recovered, source.as_ref(), &recoveries, &materializations)?;
            Ok(log)
        },
    )?;
    assert_eq!(recoveries.load(Ordering::SeqCst), 1);
    assert_eq!(materializations.load(Ordering::SeqCst), 1);
    let before = files.bytes()?;
    // A hard-link locator aliases the SAME actual backing. The second Store
    // must fail before the recovery/materialization closure or allocator I/O.
    let result = without_repair_io(|| {
        TxDurableLog::open_file_backed_with_allocator_lock_during_transition(
            &files.hard_link,
            operation,
            second.storage_execution_owner()?,
            |_, recovered, source, _, _| {
                materialize_fixture(recovered, source.as_ref(), &recoveries, &materializations)
            },
        )
    });
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("another execution runtime"),
        "{error:#}"
    );
    assert_eq!(recoveries.load(Ordering::SeqCst), 1);
    assert_eq!(materializations.load(Ordering::SeqCst), 1);
    assert_eq!(files.bytes()?, before);
    drop(log);
    Ok(())
}

#[test]
fn execution_owner_same_runtime_arc_adoption_allows_both_attached_stores() -> Result<()> {
    let files = ExecutionFiles::new()?;
    let engine = Engine::default();
    let runtime = TransactionRegionRuntime::default();
    let first_store = attached_store(&engine, runtime.clone())?;
    let second_store = attached_store(&engine, runtime.clone())?;
    assert!(first_store.transaction_region_runtime_is_same_for_test(&second_store));
    let first_owner = runtime.storage_execution_owner()?;
    let adopted_owner = runtime.clone().storage_execution_owner()?;
    assert!(Arc::ptr_eq(&first_owner, &adopted_owner));
    let first = TxDurableLog::open_file_backed_for_execution(&files.path, first_owner)?;
    let adopted = TxDurableLog::open_file_backed_for_execution(&files.hard_link, adopted_owner)?;
    let recoveries = AtomicUsize::new(0);
    let materializations = AtomicUsize::new(0);
    adopted.with_recovered_region_snapshot(&mut |recovered, source| {
        materialize_fixture(
            recovered,
            source.context("missing adopted source")?.as_ref(),
            &recoveries,
            &materializations,
        )
    })?;
    assert_eq!(recoveries.load(Ordering::SeqCst), 1);
    assert_eq!(materializations.load(Ordering::SeqCst), 1);
    drop((adopted, first));
    Ok(())
}

#[test]
fn execution_owner_metadata_numeric_issuer_does_not_claim_user_execution() -> Result<()> {
    let files = ExecutionFiles::new()?;
    let metadata_runtime = TransactionRegionRuntime::default(); // attached_stores = 0.
    let metadata_owner = metadata_runtime.storage_execution_owner()?;
    let mut log = TxDurableLog::open_file_backed(&files.path)?;
    let pin = StorageBackingPin::open_existing(&files.path)?;
    assert!(metadata_owner.validate(pin.key()).is_err());
    let prepared = log.prepare_publication_target(&metadata_runtime)?;
    let segment = metadata_runtime.acquire_log_segment()?;
    let (segment, binding) = prepared.bind(&metadata_runtime, segment, 13)?;
    assert_eq!(binding.stream_id(), segment.stream_id());
    assert!(metadata_owner.validate(pin.key()).is_err());
    drop(binding); // Numeric issuance/admission is not an execution claim.
    let engine = Engine::default();
    let executing_runtime = TransactionRegionRuntime::default();
    let _store = attached_store(&engine, executing_runtime.clone())?;
    let executing_log = TxDurableLog::open_file_backed_for_execution(
        &files.path,
        executing_runtime.storage_execution_owner()?,
    )?;
    assert!(metadata_owner.validate(pin.key()).is_err());
    executing_runtime
        .storage_execution_owner()?
        .validate(pin.key())?;
    // A previously opened ownerless metadata handle cannot mutate after the
    // attached execution runtime claims the backing, even via an old locator.
    let before = files.bytes()?;
    let denied = without_repair_io(|| log.ensure_type_layout(&test_layout()));
    assert!(denied.is_err());
    assert_eq!(files.bytes()?, before);
    drop(executing_log);
    Ok(())
}

#[test]
fn execution_owner_copied_incarnation_requires_distinct_actual_backing_claim() -> Result<()> {
    let files = ExecutionFiles::new()?;
    assert_eq!(
        file_backed_region_storage_incarnation(&files.path)?,
        file_backed_region_storage_incarnation(&files.cloned)?
    );
    let original_pin = StorageBackingPin::open_existing(&files.path)?;
    let alias_pin = StorageBackingPin::open_existing(&files.hard_link)?;
    let clone_pin = StorageBackingPin::open_existing(&files.cloned)?;
    assert_eq!(original_pin.key(), alias_pin.key());
    assert_ne!(original_pin.key(), clone_pin.key());
    let engine = Engine::default();
    let original_runtime = TransactionRegionRuntime::default();
    let clone_runtime = TransactionRegionRuntime::default();
    let _original_store = attached_store(&engine, original_runtime.clone())?;
    let _clone_store = attached_store(&engine, clone_runtime.clone())?;
    let original_owner = original_runtime.storage_execution_owner()?;
    let original =
        TxDurableLog::open_file_backed_for_execution(&files.path, original_owner.clone())?;
    original_owner.validate(original_pin.key())?;
    original_owner.validate(alias_pin.key())?;
    without_repair_io(|| assert!(original_owner.validate(clone_pin.key()).is_err()));
    // No global UUID uniqueness rule: a fresh runtime may explicitly claim the
    // copied file as independent storage, without adopting the original owner.
    let cloned = TxDurableLog::open_file_backed_for_execution(
        &files.cloned,
        clone_runtime.storage_execution_owner()?,
    )?;
    clone_runtime
        .storage_execution_owner()?
        .validate(clone_pin.key())?;
    assert!(original_owner.validate(clone_pin.key()).is_err());
    drop((cloned, original));
    Ok(())
}

#[cfg(target_os = "linux")]
fn open_available_owned_window(
    path: &Path,
    owner: Arc<crate::runtime::vm::block_region::StorageExecutionOwner>,
) -> Result<(
    FileBackedMemoryBlockRegion,
    crate::runtime::vm::block_region::MappedAddressWindow,
)> {
    use crate::runtime::vm::block_region::MappedAddressWindow;
    let len = usize::try_from(std::fs::metadata(path)?.len())?;
    // Discover an available address without a globally reused hard-coded
    // window. Native open uses NOREPLACE; a racing claimant cannot be clobbered.
    // Sixteen attempts are a fixture bound, not a runtime admission limit.
    for _ in 0..16 {
        let candidate = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if candidate == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("reserve ownership-test window");
        }
        let window = MappedAddressWindow {
            base: candidate as usize,
            reserved_len: len,
        };
        let unmapped = unsafe { libc::munmap(candidate, len) };
        ensure!(unmapped == 0, "release ownership-test candidate window");
        match FileBackedMemoryBlockRegion::open_in_window_with_execution_owner(
            path,
            window,
            Some(owner.clone()),
        ) {
            Ok(region) => return Ok((region, window)),
            Err(error)
                if error.to_string().contains("File exists")
                    || format!("{error:#}").contains("os error 17") =>
            {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
    bail!("ownership fixture could not claim a collision-free fixed window")
}

#[cfg(target_os = "linux")]
#[test]
fn execution_owner_source_pin_outlives_runtime_and_mappings_but_not_fixed_window() -> Result<()> {
    const CHILD: &str = "WASMTIME_TEST_EXECUTION_OWNER_FIXED_WINDOW_CHILD";
    let qualified = concat!(
        module_path!(),
        "::execution_owner_source_pin_outlives_runtime_and_mappings_but_not_fixed_window"
    );
    // libtest names omit the leading crate component in module_path!().
    let (_, exact) = qualified
        .split_once("::")
        .context("fixed-window fixture has no qualified test name")?;
    if std::env::var(CHILD).as_deref() != Ok(exact) {
        // Other libtest threads share this process's mmap address space. Run
        // this same body exactly once in its own process, preserving the exact
        // post-drop address reuse assertion rather than retrying its EEXIST.
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                exact,
                "--test-threads=1",
                "--nocapture",
                "--color=never",
            ])
            .env(CHILD, exact)
            .output()
            .context("launch isolated exact fixed-window lifetime fixture")?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let expected = format!("test {exact} ... ok");
        let summaries = stdout
            .lines()
            .filter(|line| line.starts_with("test result:"))
            .collect::<Vec<_>>();
        ensure!(
            output.status.success()
                && stdout.lines().any(|line| line == "running 1 test")
                && stdout.lines().any(|line| line == expected.as_str())
                && summaries.len() == 1
                && summaries[0].starts_with("test result: ok. 1 passed; 0 failed; 0 ignored;"),
            "isolated fixed-window fixture failed or did not run exactly its one test ({status}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            status = output.status,
        );
        return Ok(());
    }
    let files = ExecutionFiles::new()?;
    let engine = Engine::default();
    let runtime = TransactionRegionRuntime::default();
    let store = attached_store(&engine, runtime.clone())?;
    // Allocate the full-file snapshot and foreign Store BEFORE selecting the
    // fixed window. A large Vec allocated after dropping the mapping can occupy
    // that exact newly freed address itself, independently of owner FD pins.
    let before = files.bytes()?;
    let foreign_runtime = TransactionRegionRuntime::default();
    let _foreign_store = attached_store(&engine, foreign_runtime.clone())?;
    let owner = runtime.storage_execution_owner()?;
    let weak_owner = Arc::downgrade(&owner);
    // Authenticate and retain only an actual FD pin before native opening.
    owner.claim(vec![StorageBackingPin::open_existing(&files.path)?])?;
    let (region, window) = open_available_owned_window(&files.path, owner.clone())?;
    region.view().with_mapped_slice(0, 8, &mut |bytes| {
        assert_eq!(bytes.as_ptr() as usize, window.base);
        Ok(())
    })?;
    let snapshot_start = before.as_ptr() as usize;
    let snapshot_end = snapshot_start
        .checked_add(before.len())
        .context("snapshot address overflow")?;
    let window_end = window
        .base
        .checked_add(window.reserved_len)
        .context("window address overflow")?;
    assert!(
        snapshot_end <= window.base || window_end <= snapshot_start,
        "fixture byte snapshot overlaps the reserved mapping window"
    );
    let user = runtime.begin_user_transaction_region()?;
    let meta = region.block_meta(files.source.chunk)?;
    assert_eq!(meta.generation, files.source.generation);
    assert_eq!(meta.chunk_start, files.source.chunk);
    assert_eq!(meta.chunk_blocks, files.source.span_blocks);
    let pin = runtime.acquire_source_lease(files.source, &user)?;
    assert_eq!(pin.key(), files.source);
    drop(user);
    drop(region); // No mapped reader/source/log/region handle survives.
    drop(store);
    drop(runtime);
    drop(owner);
    // Immediately reclaim the EXACT released window before any file reads or
    // Store creation can allocate into it. The retained owner pins an FD, not
    // the old fixed address reservation. No address substitution is permitted.
    let same_owner = weak_owner
        .upgrade()
        .context("source guard no longer retains owner")?;
    let reopened = FileBackedMemoryBlockRegion::open_in_window_with_execution_owner(
        &files.path,
        window,
        Some(same_owner.clone()),
    )?;
    reopened.view().with_mapped_slice(0, 8, &mut |bytes| {
        assert_eq!(bytes.as_ptr() as usize, window.base);
        Ok(())
    })?;
    assert_eq!(
        reopened.storage_incarnation()?.high,
        files.source.incarnation_high
    );
    assert_eq!(
        reopened.storage_incarnation()?.low,
        files.source.incarnation_low
    );
    drop(reopened);
    drop(same_owner);
    assert!(weak_owner.upgrade().is_some());
    // Drop both reopened handles before rejection: ONLY the source guard now
    // retains the original owner, not the successful reopening itself.
    let denied = without_repair_io(|| {
        TxDurableLog::open_file_backed_for_execution(
            &files.hard_link,
            foreign_runtime.storage_execution_owner()?,
        )
    });
    let error = match denied {
        Ok(_) => bail!("source guard allowed a second execution owner"),
        Err(e) => e,
    };
    assert!(
        error.to_string().contains("another execution runtime"),
        "{error:#}"
    );
    // Compare only after the positive exact-window reopen. A fixed stack
    // buffer avoids introducing unrelated file-sized mapping allocations.
    let mut observed = std::fs::File::open(&files.path)?;
    assert_eq!(usize::try_from(observed.metadata()?.len())?, before.len());
    let mut block = [0u8; 4096];
    for expected in before.chunks(block.len()) {
        observed.read_exact(&mut block[..expected.len()])?;
        assert_eq!(&block[..expected.len()], expected);
    }
    drop(observed);
    drop(pin);
    assert!(
        weak_owner.upgrade().is_none(),
        "owner survived its runtime, mappings and last source guard"
    );
    // Only after the last guard is gone can another attached runtime own it.
    let adopted = TxDurableLog::open_file_backed_for_execution(
        &files.path,
        foreign_runtime.storage_execution_owner()?,
    )?;
    drop(adopted);
    Ok(())
}
