//! Full producer A -> authorized retirement -> real allocator reuse -> reserved
//! forget-only B -> cold recovery. No hand-built seal, fake source certificate,
//! cleared Retired metadata, or synthetic anonymous stream key is used.
use super::*;
use crate::runtime::transaction::persist::{AutomaticForgetControl, ForgetProgress, ForgetStart};
use crate::runtime::vm::block_region::{GcBlockKind, ValidatedControlBundle};

#[test]
fn automatic_forget_after_actual_retirement_and_reuse_preserves_counts_and_cold_winner()
-> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("automatic-forget");
    let expected_batch;
    {
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &path,
            256,
            None,
            runtime.storage_execution_owner()?,
        )?;
        seed(&mut log)?;
        // An actual null global publication has no canonical live-object origin
        // pin. Its keyed/versioned fact must survive solely in the two seals.
        {
            let publication = PendingPublication::persistent_global_root(9, 1, [None])?;
            let mut sink = log.stream_sink(8);
            let mut publisher = StreamPublisher::new(&mut sink, 8, 1);
            let marker = publisher.publish_object_publication_before_commit(&publication)?;
            publisher.publish_commit_lp(marker)?;
        }
        let originals = log.gc_page_reader()?.with_region_view(0, |view| {
            let mut cells = Vec::new();
            for block in 0..view.num_blocks() {
                let meta = view.block_meta(u32::try_from(block)?)?;
                if meta.is_active_or_sealed()? && meta.owner_thread & 0x3fff_ffff == 8 {
                    cells.push((block as u32, meta.generation, meta.kind()?));
                }
            }
            Ok(cells)
        })?;
        assert!(originals.iter().any(|(_, _, k)| *k == GcBlockKind::Log));
        assert!(
            originals
                .iter()
                .any(|(_, _, k)| *k == GcBlockKind::ObjectData)
        );
        let mut objects = install(&mut log, &runtime)?;
        runtime.set_durable_gc_pending(true)?;
        let permit = runtime.begin_durable_gc_for_test()?;
        let mut preparation = PreparedControlCapture::begin(&mut log, &runtime, &permit, 1)?;
        let mut ready = false;
        for _ in 0..1000 {
            if preparation
                .step(&mut log, &runtime, &mut objects, 64)?
                .ready
            {
                ready = true;
                break;
            }
        }
        assert!(ready);
        let mut full =
            FinalControlCapture::from_prepared(&mut preparation, &permit, &log.gc_page_reader()?)?;
        ready = false;
        for _ in 0..1000 {
            if full
                .step(
                    &mut log,
                    &runtime,
                    &permit,
                    &TransactionConfig::default(),
                    runtime.persistent_object_allocation_frontier()?,
                    2,
                )?
                .install_ready
            {
                ready = true;
                break;
            }
        }
        assert!(ready);
        let a = full.verified.as_ref().unwrap().selected();
        assert!(a.streams().any(|s| s.stream == 8));
        assert_eq!(a.floors().map(|f| f.application_commits).sum::<u64>(), 4);
        let a_id = a.id();
        let a_copies = a.copies().map(|c| *c.certificate()).collect::<Vec<_>>();
        log.install_control_publication(&runtime, &mut full.verified, || {})?;
        let mut retirement = log.prepare_control_retirement(&runtime, &permit)?;
        let mut done = false;
        for _ in 0..1000 {
            let progress =
                log.retire_control_history_step(&mut retirement, &runtime, &permit, 1)?;
            assert!(!progress.blocked);
            if progress.done {
                done = true;
                break;
            }
        }
        assert!(done);
        // Retirement leaves genuine Retired cells, not Free zero-generation
        // placeholders. Forgetting cannot omit stream 8 yet.
        log.gc_page_reader()?.with_region_view(0, |view| {
            for &(block, generation, _) in &originals {
                let meta = view.block_meta(block)?;
                assert!(!meta.is_active_or_sealed()?);
                assert_eq!(meta.generation, generation);
                assert_eq!(meta.owner_thread & 0x3fff_ffff, 8);
            }
            Ok(())
        })?;
        // Exercise the real native allocator under retirement's owned ordinary
        // maintenance grants. Empty copy-data / certificate-log successors have
        // no new object or PGC publication. No allocation cell is edited by test.
        for attempt in 0..32 {
            let (need_log, need_data) = log.gc_page_reader()?.with_region_view(0, |view| {
                let mut logs = false;
                let mut data = false;
                for &(block, _, kind) in &originals {
                    let meta = view.block_meta(block)?;
                    if meta.owner_thread & 0x3fff_ffff == 8 {
                        logs |= kind == GcBlockKind::Log;
                        data |= kind == GcBlockKind::ObjectData;
                    }
                }
                Ok((logs, data))
            })?;
            if !need_log && !need_data {
                break;
            }
            assert!(
                attempt < 31,
                "actual allocator did not reuse the retired identities"
            );
            if need_log {
                log.force_gc_stream_rollover_for_test(persist::GC_RELOCATION_STREAM, true, false)?;
            }
            if need_data {
                log.force_gc_stream_rollover_for_test(persist::GC_COPY_STREAM, false, true)?;
            }
        }
        log.gc_page_reader()?.with_region_view(0, |view| {
            for &(block, generation, _) in &originals {
                let meta = view.block_meta(block)?;
                assert_ne!(meta.owner_thread & 0x3fff_ffff, 8);
                assert!(
                    meta.generation > generation,
                    "reuse must preserve generation history"
                );
            }
            Ok(())
        })?;
        let mut barrier = Some(retirement.into_capture(&permit)?);
        drop(retirement);
        let ForgetStart::Reserved(mut forget) =
            AutomaticForgetControl::try_reserve(&log, &mut barrier)?
        else {
            bail!("actual absent unpinned stream must produce a forget-only successor");
        };
        assert!(barrier.is_none());
        ready = false;
        for _ in 0..1000 {
            if forget.step(&mut log)? == ForgetProgress::ReadyToInstall {
                ready = true;
                break;
            }
        }
        assert!(ready);
        forget.install(&mut log, &runtime)?;
        let b = ValidatedControlBundle::read_selected(&log.gc_page_reader()?, 0)?.unwrap();
        assert!(b.id().serial > a_id.serial);
        assert!(!b.streams().any(|s| s.stream == 8));
        // Stream 7 remains canonical provenance for the two genuine live copies.
        assert!(b.streams().any(|s| s.stream == 7));
        assert_eq!(
            b.copies().map(|c| *c.certificate()).collect::<Vec<_>>(),
            a_copies
        );
        assert_eq!(b.floors().map(|f| f.application_commits).sum::<u64>(), 4);
        assert_eq!(
            b.floors()
                .map(|f| f.forgotten_application_commits)
                .sum::<u64>(),
            1
        );
        assert!(b.roots().any(|r| matches!(
            r.key(),
            PersistentRootKey::Global {
                global_index: 9,
                ..
            }
        ) && r.version() == 1
            && r.roots().is_empty()));
        expected_batch = b.id();
        assert_eq!(
            objects.payload(ObjectId { object_index: 2 })?,
            ObjectPayload::Struct(vec![ObjectValue::I32(72)])
        );
        runtime.set_durable_gc_pending(false)?;
    }
    // Drop every previous runtime, mapping, native policy and host handle before
    // reopening. Anonymous counts and the selected root winner must be durable.
    let runtime = TransactionRegionRuntime::default();
    let mut reopened =
        TxDurableLog::open_file_backed_for_execution(&path, runtime.storage_execution_owner()?)?;
    reopened.with_recovered_region_snapshot(&mut |recovered, _| {
        assert_eq!(recovered.selected_control().unwrap().id(), expected_batch);
        assert_eq!(recovered.forgotten_application_commits, 1);
        assert!(!recovered.application_frontier.contains_key(&8));
        assert_eq!(recovered.total_application_commits()?, 4);
        assert_eq!(recovered.root_object_ids, vec![1]);
        let winners = recovered.materialize_reachable_objects_with_roots(&[])?;
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].object_id, 1);
        Ok(())
    })?;
    Ok(())
}

#[cfg(feature = "transaction-address-offset")]
#[path = "forget_suffix_tests.rs"]
mod suffix;
