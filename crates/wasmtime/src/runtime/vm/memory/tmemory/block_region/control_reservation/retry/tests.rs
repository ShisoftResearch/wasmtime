//! Native I/O faults and retries for complete grouped carrier LPs and seals.
use super::super::verification_tests::{fixture, full_plan, reserve, write_all};
use super::*;
use crate::runtime::transaction::persist::{
    GcPageReader, TxDurableLog, gc_control::ControlCarrier,
};
use crate::runtime::vm::block_region::RecoveredGcRecord;

#[derive(Clone, Copy, Debug)]
enum Stage {
    Extent,
    Carrier,
    Seal,
}

#[test]
fn control_retry_actual_file_all_extent_carrier_seal_io_boundaries() -> Result<()> {
    let mut fault_cases = 0;
    for stage in [Stage::Extent, Stage::Carrier, Stage::Seal] {
        for kind in [
            MappingIoFaultKind::Write,
            MappingIoFaultKind::Flush,
            MappingIoFaultKind::FenceData,
        ] {
            let count = match (stage, kind) {
                (Stage::Extent, _) => 2,
                (_, MappingIoFaultKind::Write) => 4,
                _ => 3,
            };
            for nth in 1..=count {
                for timing in [MappingIoFaultTiming::Before, MappingIoFaultTiming::After] {
                    let (directory, mut native, runtime) = fixture()?;
                    let _store = runtime.attach_store_for_test();
                    // Bootstrap the real backing's shared issuer and current
                    // runtime revision before capture. Online installation
                    // advances that authority; it cannot create it from none.
                    {
                        let log = TxDurableLog::open_file_backed_for_execution(
                            &directory.path().join("verification"),
                            runtime.storage_execution_owner()?,
                        )?;
                        log.bootstrap_publication_allocator(&runtime)?;
                    }
                    let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
                        &directory.path().join("verification"),
                        Some(runtime.storage_execution_owner()?),
                    )?;
                    let plan = full_plan(&native, 100)?;
                    let expected = plan.envelope().clone();
                    // Exercise the unchanged native fault matrix on a whole
                    // two-frame LP, not merely on a single carrier frame.
                    assert_eq!(plan.records().len(), 2);
                    assert_eq!(expected.total, 2);
                    let record = &plan.records()[0];
                    let lp = record.lp_metadata();
                    let mut entry =
                        TxLogEntry::new(lp.logical_id(), lp.version(), lp.tx_meta(), 0, 0);
                    entry.set_role(lp.role());
                    entry.seal_crc32();
                    let decoded = RecoveredGcRecord::decode_record(
                        record.encoded_data(),
                        record.stream(),
                        entry,
                    )?;
                    let group = ControlCarrier::decode_group(&decoded.payload)?;
                    assert_eq!(group.len(), 2);
                    assert_eq!(decoded.sequence, group[0].ordinal);
                    let permit = runtime.begin_persistent_gc_for_test()?;
                    let mut reservation = reserve(&mut native, &runtime, &permit, plan)?;
                    if !matches!(stage, Stage::Extent) {
                        while reservation.next_extent().is_some() {
                            reservation
                                .initialize_next_extent(ControlRegionWriter::File(&mut native))?;
                        }
                    }
                    if matches!(stage, Stage::Seal) {
                        while reservation.next_record + 1
                            < reservation.publication().records().len()
                        {
                            reservation
                                .append_next_record(ControlRegionWriter::File(&mut native))?;
                        }
                    }
                    let before_extent = reservation.next_extent;
                    let before_record = reservation.next_record;
                    {
                        let _fault = inject_mapping_io_fault(
                            native.storage_coordination_key()?,
                            kind,
                            nth,
                            timing,
                        );
                        let result = if matches!(stage, Stage::Extent) {
                            reservation
                                .initialize_next_extent(ControlRegionWriter::File(&mut native))
                        } else {
                            reservation
                                .append_next_record(ControlRegionWriter::File(&mut native))
                                .map(|_| ())
                        };
                        assert!(result.is_err(), "{stage:?} {kind:?} #{nth} {timing:?}");
                    }
                    assert!(reservation.failed);
                    assert_eq!(reservation.next_extent, before_extent);
                    assert_eq!(reservation.next_record, before_record);
                    assert!(alias.refresh_from_image().is_err());
                    reservation.retry_current_step(ControlRegionWriter::File(&mut native))?;
                    assert!(!reservation.failed);
                    assert_eq!(
                        reservation.next_extent,
                        before_extent + usize::from(matches!(stage, Stage::Extent))
                    );
                    assert_eq!(
                        reservation.next_record,
                        before_record + usize::from(!matches!(stage, Stage::Extent))
                    );
                    write_all(&mut reservation, &mut native)?;
                    let verified = ControlReservation::verify_finish(&mut Some(reservation))?;
                    assert_eq!(verified.selected().envelope(), &expected);
                    assert_eq!(
                        verified.selected().floors().next().unwrap().next_object_id,
                        100
                    );
                    assert_eq!(verified.selected().streams().count(), 3);
                    let mut installed = Some(VerifiedControlPublication::prepare_install(
                        &mut Some(verified),
                        vec![ControlRegionWriter::File(&mut native)],
                    )?);
                    let installation = installed.as_ref().unwrap();
                    let authority = runtime.prepare_control_runtime_authority(
                        installation.session()?,
                        installation.selected(),
                        installation.projected_revisions().to_vec(),
                    )?;
                    PreparedControlInstall::commit_with_runtime(&mut installed, authority, || {})?;
                    drop(installed);
                    runtime.set_durable_gc_pending(false)?;
                    // Release every original mapping, owner and runtime before
                    // checking that both facts survive each fault/retry case.
                    drop(permit);
                    drop(alias);
                    drop(native);
                    drop(_store);
                    drop(runtime);
                    let reopened = FileBackedMemoryBlockRegion::open_for_test(
                        &directory.path().join("verification"),
                    )?;
                    let reader = GcPageReader::from_region_view(&reopened.view())?;
                    let selected = ValidatedControlBundle::read_selected(&reader, 0)?
                        .context("missing grouped control after fault retry and reopen")?;
                    assert_eq!(selected.envelope(), &expected);
                    assert_eq!(selected.floors().next().unwrap().next_object_id, 100);
                    assert_eq!(selected.streams().count(), 3);
                    fault_cases += 1;
                }
            }
        }
    }
    assert_eq!(fault_cases, 52);
    Ok(())
}
