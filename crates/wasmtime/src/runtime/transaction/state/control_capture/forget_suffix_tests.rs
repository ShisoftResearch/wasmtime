//! Real selected capture plus a subsequently committed native suffix. Optional
//! forgetting must defer; the common registry replacement must retain the exact
//! uncovered registrations even when its selected inventory is the older cut.
use super::*;
use crate::runtime::transaction::commit_record::CommitState;
use crate::runtime::transaction::direct_chain::DirectChainAppend;
use crate::runtime::transaction::persist::test_support::{
    PublicationFixture, publish_bound_publications_for_test,
};
use crate::runtime::transaction::persist::{ForgetDeferred, direct_chain_recovery};

#[test]
fn native_uncovered_suffix_defers_forget_and_survives_checkpoint_registry_replacement() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    let mut log = TxDurableLog::create_file_backed_for_execution(
        &directory.path().join("forget-suffix"),
        128,
        None,
        runtime.storage_execution_owner()?,
    )?;
    let mut fixture = PublicationFixture::with_runtime(runtime.clone());
    publish_bound_publications_for_test(
        &mut log,
        &mut fixture,
        1,
        &[PendingPublication::persistent_global_root(9, 1, [None])?],
    )?;
    let initial_stream = fixture.stream_id(0);
    seed(&mut log)?;
    let mut objects = install(&mut log, &runtime)?;
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    prior_copy(&mut log, &runtime, &mut objects, &permit)?;
    let selected = ValidatedControlBundle::read_selected(&log.gc_page_reader()?, 0)?.unwrap();
    drop(permit);
    runtime.set_durable_gc_pending(false)?;

    let publication = runtime.begin_direct_chain_publication(false)?;
    publish_bound_publications_for_test(
        &mut log,
        &mut fixture,
        2,
        &[PendingPublication::persistent_object(
            PackedGranuleDomain::TStruct,
            2,
            2,
            101,
            encode_object_record_for_test(
                2,
                2,
                101,
                &ObjectPayload::Struct(vec![ObjectValue::I32(99)]),
            )?,
        )?],
    )?;
    // Full capture may discharge the old segment and force the native issuer
    // to bind a successor. Both a same-stream suffix and a born stream are
    // outside the selected cut and must retain their exact registrations.
    let stream = fixture.stream_id(0);
    assert!(selected.streams().any(|s| s.stream == initial_stream));
    if stream != initial_stream {
        assert!(!selected.streams().any(|s| s.stream == stream));
        assert!(stream >= selected.birth_floor());
    }
    let reader = log.gc_page_reader()?;
    let mut suffix = None;
    log.with_recovered_region_snapshot(&mut |recovered, _| {
        let plan = direct_chain_recovery::plan(recovered, &reader)?;
        let version = plan
            .versions
            .iter()
            .find(|v| v.metadata.publication.stream == stream)
            .context("native suffix was not recovered")?;
        let group = plan
            .publications
            .iter()
            .find(|p| p.key == version.metadata.publication)
            .context("native suffix has no authenticated decision")?;
        runtime.direct_chain().register_object_members(
            group.key,
            group.outcome.clone(),
            [DirectChainAppend {
                object: ObjectId {
                    object_index: version.object,
                },
                raw: version.raw,
                predecessor: if version.metadata.predecessor == 0 {
                    None
                } else {
                    Some((
                        plan.versions
                            .iter()
                            .find(|v| v.raw == version.metadata.predecessor)
                            .context("native suffix predecessor was not recovered")?
                            .metadata
                            .publication,
                        version.metadata.predecessor,
                    ))
                },
            }],
        )?;
        runtime
            .direct_chain()
            .observe_timestamp(version.metadata.timestamp)?;
        suffix = Some((
            group.key,
            version.raw,
            group.outcome.clone(),
            version.metadata.timestamp,
        ));
        Ok(())
    })?;
    drop(publication);
    let (key, raw, outcome, timestamp) = suffix.unwrap();
    assert_eq!(outcome.state(), CommitState::Committed(timestamp));
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    let session = runtime.begin_capture_session(&permit)?;
    let mut preparation = log.begin_control_preparation(&permit, session)?;
    let mut barrier = Some(preparation.into_capture(&permit)?);
    assert!(
        matches!(AutomaticForgetControl::try_reserve(&log, &mut barrier)?,
        ForgetStart::Deferred(ForgetDeferred::UncapturedStream { stream: found, .. }
            | ForgetDeferred::UncoveredHistory { stream: found, .. }) if found == stream)
    );
    assert!(barrier.is_some());
    let prepared = runtime.prepare_checkpoint_direct_chain(&selected)?;
    let displaced = runtime
        .direct_chain()
        .lock_recovered_install()?
        .install(prepared);
    drop(displaced);
    assert!(Arc::ptr_eq(
        &runtime.direct_chain().publication_outcome(key)?.unwrap(),
        &outcome
    ));
    assert_eq!(
        runtime.direct_chain().outcome(key, raw)?,
        CommitState::Committed(timestamp)
    );
    assert_eq!(
        runtime
            .direct_chain()
            .latest_object_timestamp(ObjectId { object_index: 2 })?,
        Some(timestamp)
    );
    assert_eq!(runtime.direct_chain().next_timestamp()?, timestamp + 1);
    assert_eq!(
        ValidatedControlBundle::read_selected(&reader, 0)?
            .unwrap()
            .id(),
        selected.id()
    );
    Ok(())
}
