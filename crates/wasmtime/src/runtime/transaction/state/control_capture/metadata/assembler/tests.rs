use super::*;

#[test]
fn union_preserves_all_origins_and_deterministic_region_order() {
    let inputs = [
        (1, 9, PHYSICAL),
        (0, 7, SELECTED),
        (1, 9, ISSUED),
        (0, 7, PHYSICAL),
        (1, 11, ISSUED),
        (0, GC_CONTROL_STREAM, FUTURE),
    ];
    let expected = inputs
        .iter()
        .map(|&(r, s, _)| (r, s))
        .collect::<BTreeSet<_>>();
    let mut names = BTreeMap::new();
    for (region, stream, origin) in inputs {
        merge_name(&mut names, region, stream, origin);
    }
    assert_eq!(names[&(1, 9)], PHYSICAL | ISSUED);
    assert_eq!(names[&(0, 7)], PHYSICAL | SELECTED);
    let mut drained = Vec::new();
    while let Some((key, _)) = names.pop_first() {
        drained.push(key);
    }
    assert_eq!(drained, expected.into_iter().collect::<Vec<_>>());
    assert!(names.is_empty());
}

#[test]
fn copied_endpoint_preserves_actual_attempts_and_discharge() -> Result<()> {
    let position = ControlLogPosition {
        block: 2,
        generation: 3,
        sequence: 4,
        entry: 5,
    };
    let discharge = ControlBatchId {
        scope: ControlScope {
            incarnation_high: 11,
            incarnation_low: 22,
            region: 0,
        },
        serial: 7,
        nonce: 8,
    };
    let observed = ObservedCaptureEndpoint {
        endpoint: CapturedEndpoint {
            last_log: Some(position),
            next_log_sequence: 6,
            next_object_data_sequence: 7,
            next_undo_data_sequence: 8,
            application_commits: 9,
            next_txid: 13,
        },
        last_committed: Some(CommittedBoundary { position, txid: 10 }),
        uncommitted_transactions: 2,
        previous_discharge: Some(discharge),
    };
    let result = assemble_stream(7, PHYSICAL | SELECTED, Some(&observed), 20, Some(8))?;
    assert_eq!(result.endpoint, observed.endpoint);
    assert_eq!(result.last_committed, observed.last_committed);
    assert_eq!(result.uncommitted_transactions, 2);
    assert_eq!(result.previous_discharge, Some(discharge));
    Ok(())
}

#[test]
fn present_names_cannot_be_replaced_with_headerless_empty_metadata() {
    for origin in [PHYSICAL, SELECTED, PHYSICAL | ISSUED] {
        assert!(assemble_stream(7, origin, None, 20, Some(8)).is_err());
    }
}

#[test]
fn absent_issued_names_enforce_both_floors_and_maintenance_namespace() -> Result<()> {
    let issued = assemble_stream(8, ISSUED, None, 9, Some(8))?;
    assert_eq!(issued.endpoint.next_txid, 1);
    assert_eq!(issued.endpoint.last_log, None);
    assert_eq!(issued.uncommitted_transactions, 0);
    assert!(assemble_stream(9, ISSUED, None, 9, Some(8)).is_err());
    assert!(assemble_stream(7, ISSUED, None, 9, Some(8)).is_err());
    assert!(assemble_stream(8, FUTURE, None, 9, Some(8)).is_err());
    assert!(assemble_stream(u32::MAX, FUTURE, None, 9, Some(8)).is_err());
    for stream in [
        persist::PAGED_GC_STREAM,
        persist::GC_COPY_STREAM,
        persist::GC_RELOCATION_STREAM,
        GC_CONTROL_STREAM,
        GC_CARRIER_STREAM,
    ] {
        let empty = assemble_stream(stream, FUTURE, None, 9, Some(8))?;
        assert_eq!(empty.endpoint.next_log_sequence, 0);
        assert_eq!(empty.endpoint.next_txid, 1);
        assert_eq!(empty.previous_discharge, None);
    }
    Ok(())
}

#[test]
fn inert_constructor_cannot_mint_a_complete_snapshot() {
    assert!(MetadataSnapshotCursor::new().finish().is_err());
}
