//! Public native overlap/reopen path: an unrooted resident initially belongs to
//! current+E. Cold recovery keeps its frozen E source but omits it from the
//! current directory, making the next move genuinely E-only. No State fields or
//! opaque authorities are manufactured by this fixture.
use super::*;
use crate::runtime::transaction::ObjectId;
use crate::runtime::transaction::commit_record::CommitState;
use crate::runtime::transaction::persist::direct_chain_format::{self, VersionMetadata};
use crate::runtime::transaction::persist::direct_move::{
    DirectMoveRecord, DirectMoveSourceAuthority, MOVE_CURRENT, MOVE_RETAINED_E, direct_raw,
};
use crate::runtime::transaction::persist::{GcObjectRecordRef, read_gc_object_ref_in_view};
use crate::runtime::vm::block_region::ValidatedControlBundle;

fn member_store(directory: &Path, create: bool) -> Result<(Store<()>, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    #[cfg(feature = "debug")]
    config.guest_debug(false);
    let engine = Engine::new(&config)?;
    let marker = "  (tfunc (export \"make-orphan\")";
    let graph = overlap_graph();
    ensure!(
        graph.contains(marker),
        "missing orphan fixture insertion point"
    );
    let graph = graph.replacen(marker,
        "  (tfunc (export \"clear-orphan\") (tglobal.set $orphan (tref.null $N)))\n  (tfunc (export \"make-orphan\")", 1);
    let module = Module::new(&engine, graph)?;
    let mut store = Store::new(&engine, ());
    let (memory, log) = paths(directory);
    let collector = super::super::fixture_collector();
    if create {
        store.create_transaction_storage_with_collector(&module, &memory, &log, 256, collector)?;
    } else {
        store.open_transaction_storage_with_collector(&module, &memory, &log, collector)?;
    }
    Ok((store, module))
}

fn selected(store: &Store<()>) -> Result<ValidatedControlBundle> {
    ValidatedControlBundle::read_selected(
        &store
            .transaction_state()
            .durable_gc_log_for_test()
            .gc_page_reader()?,
        0,
    )?
    .context("member fixture lost selected control")
}

fn e_move(store: &Store<()>, object: u64) -> Result<DirectMoveRecord> {
    selected(store)?
        .moves()
        .find(|w| w.record().replacement.object == object)
        .map(|w| *w.record())
        .context("selected move omitted the unrooted E node")
}

fn assert_retired(store: &Store<()>, block: u32, generation: u32) -> Result<()> {
    store
        .transaction_state()
        .durable_gc_log_for_test()
        .gc_page_reader()?
        .with_region_view(0, |view| {
            let meta = view.block_meta(block)?;
            ensure!(
                !meta.is_active_or_sealed()? || meta.generation != generation,
                "original source/LP block {block} is still allocated at generation {generation}"
            );
            Ok(())
        })
}

fn assert_e_only(
    store: &Store<()>,
    object: u64,
    reference: GcObjectRecordRef,
) -> Result<VersionMetadata> {
    let runtime = store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .context("member fixture lacks shared runtime")?;
    ensure!(
        runtime
            .persistent_object_directory_entry(ObjectId {
                object_index: object
            })?
            .is_none(),
        "cold recovery still installs the unrooted E node as a current object"
    );
    let retained = store.transaction_state().protection_e_winners_for_test()?;
    let e = retained
        .iter()
        .find(|winner| winner.object_id == object)
        .context("cold retained E inventory lost its unrooted member")?;
    ensure!(
        e.version == reference.version
            && e.data_block == reference.block
            && e.data_offset == reference.offset,
        "retained E bound another physical version"
    );
    let record = store
        .transaction_state()
        .durable_gc_log_for_test()
        .gc_page_reader()?
        .with_region_view(0, |view| {
            read_gc_object_ref_in_view(view, view.storage_incarnation()?, reference, false)
        })?;
    // $N's first scalar slot follows the unchanged 24+32-byte native headers.
    assert_eq!(i32::from_le_bytes(record[60..64].try_into().unwrap()), 909);
    let metadata =
        direct_chain_format::metadata(&record)?.context("E member lacks chain footer")?;
    assert_eq!(
        runtime
            .direct_chain()
            .outcome(metadata.publication, direct_raw(reference)?)?,
        CommitState::Committed(metadata.timestamp)
    );
    Ok(metadata)
}

#[test]
fn moving_offset_gc_overlap_member_only_e_after_lp_retirement_moves_and_cold_recovers() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let object;
    let original_lp;
    let first_destination;
    let trace;
    {
        let (mut store, module) = member_store(directory.path(), true)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        call_void(&mut store, &instance, "seed")?;
        call_void(&mut store, &instance, "make-orphan")?;
        let raw = export_raw(&mut store, &instance, "get-orphan")?;
        object = object_id(&mut store, raw)?;
        call_void(&mut store, &instance, "clear-orphan")?;
        assert!(!facts(&mut store)?.objects.contains_key(&object));
        assert!(
            store
                .transaction_state()
                .shared_region_runtime_for_publication()
                .unwrap()
                .persistent_object_directory_entry(ObjectId {
                    object_index: object
                })?
                .is_some()
        );
        trace = start_partial_source(&mut store)?;
        let baseline = selected(&store)?;
        original_lp = baseline
            .copies()
            .find(|w| w.certificate().replacement.object == object)
            .context("bootstrap omitted unrooted resident provenance")?
            .certificate()
            .origin;
        drop(baseline);
        relocate_checked(&mut store, &trace)?;
        let moved = e_move(&store, object)?;
        assert_eq!(moved.roles, MOVE_CURRENT | MOVE_RETAINED_E);
        assert!(matches!(
            moved.authority,
            DirectMoveSourceAuthority::Ordinary(_)
        ));
        first_destination = moved.replacement;
        assert_retired(
            &store,
            original_lp.final_log_block,
            original_lp.final_log_generation,
        )?;
        assert_retired(
            &store,
            original_lp.initial.block,
            original_lp.initial.generation,
        )?;
    }
    let second_record;
    let original_metadata;
    {
        let (mut store, module) = member_store(directory.path(), false)?;
        original_metadata = assert_e_only(&store, object, first_destination)?;
        assert_retired(
            &store,
            original_lp.final_log_block,
            original_lp.final_log_generation,
        )?;
        let prior = selected(&store)?;
        let prior_batch = prior.id();
        let prior_member = *prior
            .chain_members()
            .find(|m| m.reference == first_destination)
            .context("selected checkpoint lacks the first E destination")?;
        assert!(prior_member.committed);
        assert_eq!(
            checkpoint(&mut store)?.context("cold open lost unfinished trace")?,
            trace
        );
        relocate_checked(&mut store, &trace)?;
        second_record = e_move(&store, object)?;
        assert_eq!(second_record.roles, MOVE_RETAINED_E);
        match second_record.authority {
            DirectMoveSourceAuthority::SelectedCommittedMember { batch, member } => {
                assert_eq!(batch, prior_batch);
                assert_eq!(member, prior_member);
                assert_eq!(member.reference, first_destination);
            }
            DirectMoveSourceAuthority::Ordinary(_) => {
                bail!("E-only copy fabricated/reused ordinary authority")
            }
        }
        assert_eq!(second_record.expected, first_destination);
        let destination = selected(&store)?
            .chain_members()
            .find(|m| m.reference == second_record.replacement)
            .copied()
            .context("second move lacks exact closed-output membership")?;
        assert!(destination.committed && !destination.current_chain);
        assert_eq!(destination.predecessor, 0);
        assert_eq!(destination.publication, original_metadata.publication);
        assert_eq!(destination.timestamp, original_metadata.timestamp);
        assert_e_only(&store, object, second_record.replacement)?;
        assert_retired(
            &store,
            first_destination.block,
            first_destination.generation,
        )?;
        assert!(Instance::new(&mut store, &module, &[]).is_err());
    }
    let third_record;
    {
        let (mut store, module) = member_store(directory.path(), false)?;
        assert_eq!(e_move(&store, object)?, second_record);
        let recovered = assert_e_only(&store, object, second_record.replacement)?;
        assert_eq!(
            recovered,
            VersionMetadata {
                predecessor: 0,
                ..original_metadata
            }
        );
        assert_retired(
            &store,
            original_lp.final_log_block,
            original_lp.final_log_generation,
        )?;
        assert_retired(
            &store,
            first_destination.block,
            first_destination.generation,
        )?;
        assert_eq!(
            checkpoint(&mut store)?.context("second cold open lost E trace")?,
            trace
        );
        // Renew a member-backed source after another cold open. Reusing the
        // previous descriptor's old provenance would address retired storage.
        let prior = selected(&store)?;
        let prior_member = *prior
            .chain_members()
            .find(|member| member.reference == second_record.replacement)
            .context("second E destination lost its selected member")?;
        relocate_checked(&mut store, &trace)?;
        third_record = e_move(&store, object)?;
        assert_eq!(third_record.roles, MOVE_RETAINED_E);
        assert_eq!(third_record.expected, second_record.replacement);
        match third_record.authority {
            DirectMoveSourceAuthority::SelectedCommittedMember { batch, member } => {
                assert_eq!(batch, prior.id());
                assert_eq!(member, prior_member);
            }
            DirectMoveSourceAuthority::Ordinary(_) => {
                bail!("renewed E copy reused an ordinary origin")
            }
        }
        assert_eq!(
            assert_e_only(&store, object, third_record.replacement)?,
            recovered
        );
        assert_retired(
            &store,
            second_record.replacement.block,
            second_record.replacement.generation,
        )?;
        assert!(Instance::new(&mut store, &module, &[]).is_err());
    }
    {
        let (mut store, module) = member_store(directory.path(), false)?;
        assert_eq!(e_move(&store, object)?, third_record);
        assert_eq!(
            assert_e_only(&store, object, third_record.replacement)?,
            VersionMetadata {
                predecessor: 0,
                ..original_metadata
            }
        );
        assert_retired(
            &store,
            second_record.replacement.block,
            second_record.replacement.generation,
        )?;
        assert_eq!(
            checkpoint(&mut store)?.context("third cold open lost E trace")?,
            trace
        );
        finish_trace(&mut store)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        overlap_read(&mut store, &instance)?;
        assert!(!facts(&mut store)?.objects.contains_key(&object));
    }
    let (mut store, module) = member_store(directory.path(), false)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    overlap_read(&mut store, &instance)?;
    assert!(!facts(&mut store)?.objects.contains_key(&object));
    Ok(())
}
