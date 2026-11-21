//! Real committed certificates survive repeated complete captures in one finite
//! file. Body validation remains ranged; an ordinary logical update still needs
//! a fresh copy and preserves the existing ObjectId/alias.
use super::*;
use crate::runtime::vm::block_region::io_measurement;

const ELEMENTS: usize = 512 * 1024 / 20 + 1;

fn array_publication(id: u64, version: u32, value: i32) -> Result<PendingPublication> {
    let payload = encode_object_record_for_test(
        id,
        version,
        201,
        &ObjectPayload::Array(vec![ObjectValue::I32(value); ELEMENTS]),
    )?;
    ensure!(
        payload.len() >= 512 * 1024,
        "large reuse fixture is too small"
    );
    PendingPublication::persistent_object(PackedGranuleDomain::TArray, id, version, 201, payload)
}

fn seed_large(log: &mut TxDurableLog) -> Result<()> {
    log.ensure_type_layout(&PersistentTypeLayout::Array {
        id: TypeLayoutId::new(201).unwrap(),
        fingerprint: 201,
        element_size: 20,
        element_kind: TraceSlotKind::Scalar,
    })?;
    for id in [1, 2] {
        publish(log, array_publication(id, 1, 17 + id as i32)?, id as u32)?;
    }
    publish(
        log,
        PendingPublication::persistent_global_root(0, 1, [Some(1)])?,
        3,
    )?;
    publish(
        log,
        PendingPublication::persistent_global_root(1, 1, [Some(2)])?,
        4,
    )
}

struct Round {
    certificates: Vec<GcCopyCertificate>,
    copied: u64,
    reused: u64,
}

fn capture_round(
    log: &mut TxDurableLog,
    runtime: &TransactionRegionRuntime,
    objects: &mut ObjectTable,
    epoch: u64,
    read_only_preparation: bool,
) -> Result<Round> {
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    #[cfg(feature = "transaction-address-offset")]
    refresh_direct_chain(log, runtime, &permit)?;
    // Mirror admitted winner reconciliation after a real ordinary publication,
    // refreshing slots in place rather than rebuilding and losing aliases.
    log.with_recovered_region_snapshot(&mut |recovered, mapped| {
        let source = mapped.context("reuse fixture is unmapped")?;
        let (frontier, versions) = recovered.committed_object_floors()?;
        runtime.observe_persistent_object_allocation_frontier(frontier)?;
        runtime.observe_recovered_object_versions(
            versions
                .into_iter()
                .map(|(id, version)| (ObjectId { object_index: id }, version)),
        )?;
        for winner in recovered.materialize_reachable_objects_with_roots(&[])? {
            if let Some(entry) =
                runtime.reconcile_recovered_persistent_object_winner(&winner, source.clone())?
            {
                objects.install_persistent_object_directory_entry(entry)?;
            }
        }
        Ok(())
    })?;
    let mut prepared = PreparedControlCapture::begin(log, runtime, &permit, epoch)?;
    let mut copied = 0;
    let mut reused = 0;
    let mut ready = false;
    {
        let _measurement = io_measurement::begin();
        for _ in 0..20_000 {
            let progress = prepared.step(log, runtime, objects, 4096)?;
            assert!(progress.bytes <= 4096);
            copied += progress.copied_objects;
            reused += progress.reused_certificates;
            if progress.ready {
                ready = true;
                break;
            }
        }
        if read_only_preparation {
            let measured = io_measurement::snapshot();
            assert_eq!(measured.write_attempted_calls, 0);
            assert_eq!(measured.flush_attempted_calls, 0);
            assert_eq!(measured.fence_data_attempted_calls, 0);
            assert_eq!(measured.fence_all_attempted_calls, 0);
        }
    }
    assert!(ready, "finite large-object preparation did not finish");
    let mut finalizing =
        FinalControlCapture::from_prepared(&mut prepared, &permit, &log.gc_page_reader()?)?;
    let mut verified = false;
    for _ in 0..1000 {
        if finalizing
            .step(
                log,
                runtime,
                &permit,
                &TransactionConfig::default(),
                runtime.persistent_object_allocation_frontier()?,
                epoch + 1,
            )?
            .install_ready
        {
            verified = true;
            break;
        }
    }
    assert!(verified);
    let certificates = finalizing
        .verified
        .as_ref()
        .unwrap()
        .selected()
        .copies()
        .map(|witness| *witness.certificate())
        .collect::<Vec<_>>();
    log.install_control_publication(runtime, &mut finalizing.verified, || {})?;
    let mut retirement = log.prepare_control_retirement(runtime, &permit)?;
    let mut retired = false;
    for _ in 0..1000 {
        let progress = log.retire_control_history_step(&mut retirement, runtime, &permit, 1)?;
        assert!(!progress.blocked);
        if progress.done {
            retired = true;
            break;
        }
    }
    assert!(retired);
    drop(retirement);
    runtime.set_durable_gc_pending(false)?;
    Ok(Round {
        certificates,
        copied,
        reused,
    })
}

fn check_arrays(objects: &mut ObjectTable, first_value: i32) -> Result<()> {
    for (id, expected) in [(1, first_value), (2, 19)] {
        let ObjectPayload::Array(values) = objects.payload(ObjectId { object_index: id })? else {
            bail!("reuse fixture changed object kind");
        };
        assert_eq!(values.len(), ELEMENTS);
        assert!(
            values
                .iter()
                .all(|value| *value == ObjectValue::I32(expected))
        );
    }
    Ok(())
}

#[test]
fn two_large_current_certificates_reuse_across_captures_and_copy_only_updated_version() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("two-large-current-certificates");
    let first_certificates;
    let updated_certificates;
    {
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &path,
            64,
            None,
            runtime.storage_execution_owner()?,
        )?;
        seed_large(&mut log)?;
        let mut objects = install(&mut log, &runtime)?;
        let aliases = [1, 2].map(|id| {
            objects
                .transaction_ref_handle_for_object_id(ObjectId { object_index: id })
                .unwrap()
        });
        let first = capture_round(&mut log, &runtime, &mut objects, 1, false)?;
        assert_eq!(
            (first.copied, first.reused),
            (
                if matches!(
                    crate::TransactionBuildComponents::compiled().addressing,
                    crate::TransactionAddressingMode::PersistentOffset
                ) {
                    0
                } else {
                    2
                },
                0
            )
        );
        assert_eq!(first.certificates.len(), 2);
        first_certificates = first.certificates;
        let finite_length = std::fs::metadata(&path)?.len();
        for epoch in 2..=4 {
            let round = capture_round(&mut log, &runtime, &mut objects, epoch, true)?;
            assert_eq!((round.copied, round.reused), (0, 2));
            assert_eq!(
                round.certificates, first_certificates,
                "serial/origin/expected/destination/content must remain exact"
            );
            assert_eq!(std::fs::metadata(&path)?.len(), finite_length);
            check_arrays(&mut objects, 18)?;
        }
        // A real ordinary version-2 commit in a fresh selected-bound stream.
        // The prior version-1 certificate cannot certify these changed bytes.
        {
            let target = log.prepare_publication_target(&runtime)?;
            let lease = runtime.acquire_log_segment()?;
            let (lease, binding) = target.bind(&runtime, lease, 1)?;
            {
                #[cfg(feature = "transaction-address-offset")]
                let chain_plan =
                    persist::test_support::prepare_direct_publication_plan_for_test(&log)?;
                let mut sink = log.bound_stream_sink(&binding)?;
                let publisher = StreamPublisher::new(&mut sink, lease.stream_id(), 1);
                #[cfg(feature = "transaction-address-offset")]
                let publisher = publisher.with_direct_chain(chain_plan);
                let mut publisher = publisher;
                let mut drafts = vec![array_publication(1, 2, 31)?];
                if matches!(
                    crate::TransactionBuildComponents::compiled().addressing,
                    crate::TransactionAddressingMode::PersistentOffset
                ) {
                    drafts.push(PendingPublication::persistent_global_root(0, 2, [Some(1)])?);
                }
                let markers =
                    publisher.publish_object_publications_before_commit_with_markers(&drafts)?;
                publisher.publish_commit_lp(*markers.last().unwrap())?;
            }
            drop(binding);
            runtime.release_log_segment_reusable(lease)?;
        }
        let updated = capture_round(&mut log, &runtime, &mut objects, 5, false)?;
        assert_eq!(
            (updated.copied, updated.reused),
            (
                if matches!(
                    crate::TransactionBuildComponents::compiled().addressing,
                    crate::TransactionAddressingMode::PersistentOffset
                ) {
                    0
                } else {
                    1
                },
                1
            )
        );
        assert_eq!(updated.certificates[1], first_certificates[1]);
        assert_eq!(updated.certificates[0].replacement.object, 1);
        assert_eq!(updated.certificates[0].replacement.version, 2);
        assert_ne!(updated.certificates[0].origin, first_certificates[0].origin);
        assert_ne!(
            updated.certificates[0].replacement.checksum,
            first_certificates[0].replacement.checksum
        );
        updated_certificates = updated.certificates;
        for (index, id) in [1, 2].into_iter().enumerate() {
            assert_eq!(
                objects.known_object_id_for_transaction_ref_handle(aliases[index]),
                Some(ObjectId { object_index: id })
            );
        }
        check_arrays(&mut objects, 31)?;
        let last = capture_round(&mut log, &runtime, &mut objects, 6, true)?;
        assert_eq!((last.copied, last.reused), (0, 2));
        assert_eq!(last.certificates, updated_certificates);
        assert_eq!(std::fs::metadata(&path)?.len(), finite_length);
    }
    // All original LP/source bodies have been eligible for real retirement;
    // the latest self-contained batch remains sufficient for cold selection.
    let runtime = TransactionRegionRuntime::default();
    let mut reopened =
        TxDurableLog::open_file_backed_for_execution(&path, runtime.storage_execution_owner()?)?;
    reopened.with_recovered_region_snapshot(&mut |recovered, _| {
        assert_eq!(recovered.root_object_ids, vec![1, 2]);
        let current = recovered.materialize_reachable_objects_with_roots(&[])?;
        assert_eq!(current.len(), 2);
        assert_eq!(current[0].version, 2);
        assert_eq!(current[1].version, 1);
        let selected = recovered.selected_control().unwrap();
        assert_eq!(
            selected
                .copies()
                .map(|w| *w.certificate())
                .collect::<Vec<_>>(),
            updated_certificates
        );
        Ok(())
    })?;
    Ok(())
}
