//! Registry-only tests: native record authentication, cell writes and quarantine
//! admission are caller obligations tested by their respective owners.
use super::*;
use crate::runtime::transaction::direct_address::PersistentDirectRef;

fn object(index: u64) -> ObjectId {
    ObjectId {
        object_index: index,
    }
}
fn key(transaction: u32) -> DirectPublicationKey {
    DirectPublicationKey {
        stream: 7,
        transaction,
    }
}
fn raw(block: u64) -> u64 {
    PersistentDirectRef::new(block * 4096, 1).unwrap().as_raw()
}
fn pending() -> Arc<CommitRecord> {
    Arc::new(CommitRecord::pending())
}
fn committed(timestamp: u64) -> Arc<CommitRecord> {
    let record = pending();
    record.commit(timestamp).unwrap();
    record
}
fn aborted() -> Arc<CommitRecord> {
    let record = pending();
    record.abort().unwrap();
    record
}
fn member(id: u64, block: u64, predecessor: u64, current_chain: bool) -> DirectChainMember {
    DirectChainMember {
        object: object(id),
        raw: raw(block),
        predecessor,
        current_chain,
    }
}
fn append(id: u64, block: u64, predecessor: Option<(u32, u64)>) -> DirectChainAppend {
    DirectChainAppend {
        object: object(id),
        raw: raw(block),
        predecessor: predecessor.map(|(transaction, block)| (key(transaction), raw(block))),
    }
}
fn rank(chain: &DirectChain, transaction: u32, block: u64, id: u64) -> Result<Option<u64>> {
    Ok(chain
        .navigation_position(key(transaction), raw(block), object(id))?
        .ordinal()
        .map(NonZeroU64::get))
}
fn install(chain: &DirectChain, prepared: PreparedDirectChainState) -> Result<()> {
    let displaced = chain.lock_recovered_install()?.install_recovered(prepared);
    drop(displaced);
    Ok(())
}
fn revision(chain: &DirectChain) -> Result<u64> {
    Ok(chain.lock_recovered_install()?.0.revision)
}

#[test]
fn shared_publication_outcome_is_exact_physical_membership() -> Result<()> {
    let chain = DirectChain::default();
    let outcome = pending();
    chain.register_object_members(
        key(1),
        outcome.clone(),
        [append(7, 1, None), append(8, 2, None)],
    )?;
    assert_eq!(chain.outcome(key(1), raw(1))?, CommitState::Pending);
    assert_eq!(rank(&chain, 1, 1, 7)?, Some(1));
    assert_eq!(rank(&chain, 1, 2, 8)?, Some(1));
    outcome.commit(9)?;
    assert_eq!(chain.outcome(key(1), raw(1))?, CommitState::Committed(9));
    assert_eq!(chain.outcome(key(1), raw(2))?, CommitState::Committed(9));
    assert_eq!(chain.latest_object_timestamp(object(7))?, Some(9));
    assert_eq!(chain.latest_object_timestamp(object(8))?, Some(9));
    assert!(chain.outcome(key(1), raw(3)).is_err());
    assert!(chain.outcome(key(2), raw(1)).is_err());
    assert!(
        chain
            .navigation_position(key(1), raw(1), object(8))
            .is_err()
    );
    assert!(
        chain
            .register_object_members(key(1), pending(), [append(7, 1, None)])
            .is_err()
    );
    assert!(Arc::ptr_eq(
        &chain.publication_outcome(key(1))?.unwrap(),
        &outcome
    ));
    assert_eq!(chain.latest_object_timestamp(object(99))?, None);
    Ok(())
}

#[test]
fn aborted_and_pending_versions_get_distinct_ranks_without_erasing_commit_maximum() -> Result<()> {
    let chain = DirectChain::default();
    chain.register_object_members(key(1), committed(9), [append(7, 1, None)])?;
    let failed = pending();
    chain.register_object_members(key(2), failed.clone(), [append(7, 2, Some((1, 1)))])?;
    failed.abort()?;
    assert_eq!(chain.outcome(key(2), raw(2))?, CommitState::Aborted);
    assert_eq!(chain.latest_object_timestamp(object(7))?, Some(9));
    let retry = pending();
    chain.register_object_members(key(3), retry.clone(), [append(7, 3, Some((2, 2)))])?;
    assert_eq!(rank(&chain, 1, 1, 7)?, Some(1));
    assert_eq!(rank(&chain, 2, 2, 7)?, Some(2));
    assert_eq!(rank(&chain, 3, 3, 7)?, Some(3));
    assert_eq!(chain.latest_object_timestamp(object(7))?, Some(9));
    retry.commit(14)?;
    assert_eq!(chain.latest_object_timestamp(object(7))?, Some(14));
    let old = chain.navigation_position(key(1), raw(1), object(7))?;
    let new = chain.navigation_position(key(3), raw(3), object(7))?;
    assert!(new.strictly_after(&old)?);
    assert!(!old.strictly_after(&new)?);
    assert!(!new.strictly_after(&new)?);
    // Reservation timestamps are not registry inputs. These checks deliberately
    // establish rank independence from pending/aborted outcome visibility.
    Ok(())
}

#[test]
fn competing_observed_tail_rejects_fork_without_consuming_rank() -> Result<()> {
    let chain = DirectChain::default();
    chain.register_object_members(key(1), committed(3), [append(7, 1, None)])?;
    let stale = append(7, 3, Some((1, 1)));
    chain.register_object_members(key(2), pending(), [append(7, 2, Some((1, 1)))])?;
    let before = revision(&chain)?;
    let error = chain
        .register_object_members(key(3), pending(), [stale])
        .unwrap_err();
    assert!(error.to_string().contains("certified tail"));
    assert_eq!(revision(&chain)?, before);
    assert!(chain.publication_outcome(key(3))?.is_none());
    chain.register_object_members(key(3), pending(), [append(7, 3, Some((2, 2)))])?;
    assert_eq!(rank(&chain, 3, 3, 7)?, Some(3));
    Ok(())
}

#[test]
fn late_batch_failure_leaves_earlier_valid_object_unregistered() -> Result<()> {
    let chain = DirectChain::default();
    chain.register_object_members(key(1), committed(3), [append(7, 1, None)])?;
    chain.register_object_members(key(2), pending(), [append(7, 2, Some((1, 1)))])?;
    let before = revision(&chain)?;
    let epoch = chain
        .navigation_position(key(2), raw(2), object(7))?
        .epoch();
    let error = chain
        .register_object_members(
            key(3),
            pending(),
            [
                append(8, 20, None), // Valid first; must not survive the later failure.
                append(7, 3, Some((1, 1))),
            ],
        )
        .unwrap_err();
    assert!(error.to_string().contains("certified tail"));
    assert_eq!(revision(&chain)?, before);
    assert!(chain.publication_outcome(key(3))?.is_none());
    assert_eq!(chain.latest_object_timestamp(object(8))?, None);
    assert!(chain.outcome(key(3), raw(20)).is_err());
    assert_eq!(
        chain
            .navigation_position(key(2), raw(2), object(7))?
            .epoch(),
        epoch
    );
    assert_eq!(rank(&chain, 2, 2, 7)?, Some(2));
    // Retrying a corrected batch proves the first failure consumed no ranks.
    chain.register_object_members(
        key(3),
        pending(),
        [append(8, 20, None), append(7, 3, Some((2, 2)))],
    )?;
    assert_eq!(rank(&chain, 3, 20, 8)?, Some(1));
    assert_eq!(rank(&chain, 3, 3, 7)?, Some(3));
    Ok(())
}

#[test]
fn exact_predecessor_key_generation_and_object_are_required() -> Result<()> {
    let chain = DirectChain::default();
    chain.register_object_members(key(1), committed(3), [append(7, 1, None)])?;
    let generation_alias = PersistentDirectRef::new(4096, 2)?.as_raw();
    for candidate in [
        append(7, 2, Some((99, 1))),
        DirectChainAppend {
            object: object(7),
            raw: raw(2),
            predecessor: Some((key(1), generation_alias)),
        },
        append(8, 2, Some((1, 1))),
        append(7, 1, Some((1, 1))),
        append(7, 2, None),
    ] {
        assert!(
            chain
                .register_object_members(key(2), pending(), [candidate])
                .is_err()
        );
        assert!(chain.publication_outcome(key(2))?.is_none());
    }
    assert_eq!(rank(&chain, 1, 1, 7)?, Some(1));
    Ok(())
}

#[test]
fn detached_same_id_e_member_cannot_be_an_append_or_navigation_predecessor() -> Result<()> {
    let chain = DirectChain::default();
    install(
        &chain,
        DirectChain::prepare_recovered_state(
            3,
            [(
                key(1),
                committed(3),
                vec![member(7, 1, 0, true), member(7, 5, 0, false)],
            )],
        )?,
    )?;
    let current = chain.navigation_position(key(1), raw(1), object(7))?;
    let detached = chain.navigation_position(key(1), raw(5), object(7))?;
    assert_eq!(detached.ordinal(), None);
    assert_eq!(current.epoch(), detached.epoch());
    assert!(current.strictly_after(&detached).is_err());
    assert!(detached.strictly_after(&current).is_err());
    assert!(detached.strictly_after(&detached).is_err());
    assert!(
        chain
            .register_object_members(key(2), pending(), [append(7, 2, Some((1, 5)))])
            .is_err()
    );
    assert_eq!(chain.outcome(key(1), raw(5))?, CommitState::Committed(3));
    assert_eq!(rank(&chain, 1, 1, 7)?, Some(1));
    Ok(())
}

#[test]
fn idempotent_registration_does_not_rewind_latest_outcome_or_revision() -> Result<()> {
    let chain = DirectChain::default();
    let first = committed(3);
    let second = committed(8);
    chain.register_object_members(key(1), first.clone(), [append(7, 1, None)])?;
    chain.register_object_members(key(2), second.clone(), [append(7, 2, Some((1, 1)))])?;
    let before = revision(&chain)?;
    chain.register_object_members(key(1), first, [append(7, 1, None)])?;
    chain.register_object_members(key(2), second, [append(7, 2, Some((1, 1)))])?;
    assert_eq!(revision(&chain)?, before);
    assert_eq!(chain.latest_object_timestamp(object(7))?, Some(8));
    assert_eq!(rank(&chain, 2, 2, 7)?, Some(2));
    Ok(())
}

#[test]
fn duplicate_batch_and_invalid_words_do_not_initialize_registry() -> Result<()> {
    let chain = DirectChain::default();
    for candidates in [
        vec![append(7, 1, None), append(7, 2, None)],
        vec![append(7, 1, None), append(8, 1, None)],
        vec![DirectChainAppend {
            object: object(7),
            raw: 0,
            predecessor: None,
        }],
        vec![DirectChainAppend {
            object: object(1 << 60),
            raw: raw(1),
            predecessor: None,
        }],
    ] {
        assert!(
            chain
                .register_object_members(key(1), pending(), candidates)
                .is_err()
        );
        let guard = chain.lock_recovered_install()?;
        assert_eq!(guard.0.epoch, 0);
        assert_eq!(guard.0.revision, 0);
        assert!(guard.0.publications.is_empty());
        assert!(guard.0.objects.is_empty());
    }
    assert!(
        chain
            .register_object_members(key(1), pending(), Vec::<DirectChainAppend>::new())
            .is_err()
    );
    Ok(())
}

#[test]
fn recovery_ranks_follow_full_predecessor_topology_not_input_order() -> Result<()> {
    let chain = DirectChain::default();
    install(
        &chain,
        DirectChain::prepare_recovered_state(
            40,
            [
                (key(3), committed(40), vec![member(7, 3, raw(2), true)]),
                (key(1), committed(11), vec![member(7, 1, 0, true)]),
                (key(2), committed(28), vec![member(7, 2, raw(1), true)]),
                (key(4), aborted(), vec![member(7, 4, raw(3), true)]),
            ],
        )?,
    )?;
    for (transaction, block, expected) in [(1, 1, 1), (2, 2, 2), (3, 3, 3), (4, 4, 4)] {
        assert_eq!(rank(&chain, transaction, block, 7)?, Some(expected));
    }
    assert_eq!(chain.latest_object_timestamp(object(7))?, Some(40));
    assert_eq!(chain.next_timestamp()?, 41);
    assert_eq!(chain.outcome(key(4), raw(4))?, CommitState::Aborted);
    Ok(())
}

#[test]
fn recovery_rejects_sibling_missing_and_cross_object_predecessors() {
    for members in [
        vec![
            member(7, 1, 0, true),
            member(7, 2, raw(1), true),
            member(7, 3, raw(1), true),
        ],
        vec![member(7, 1, 0, true), member(7, 2, raw(99), true)],
        vec![member(7, 1, 0, true), member(8, 2, raw(1), true)],
        vec![member(7, 1, 0, true), member(7, 2, 0, true)],
    ] {
        assert!(
            DirectChain::prepare_recovered_state(3, [(key(1), committed(3), members)]).is_err()
        );
    }
}

#[test]
fn recovery_rejects_disconnected_cycle_even_with_a_valid_root() {
    let result = DirectChain::prepare_recovered_state(
        3,
        [(
            key(1),
            committed(3),
            vec![
                member(7, 1, 0, true),
                member(7, 2, raw(3), true),
                member(7, 3, raw(2), true),
            ],
        )],
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("disconnected or cyclic")
    );
}

#[test]
fn recovery_rejects_duplicate_physical_authority_and_invalid_decisions() {
    assert!(
        DirectChain::prepare_recovered_state(
            3,
            [
                (key(1), committed(3), vec![member(7, 1, 0, true)]),
                (key(2), committed(3), vec![member(7, 1, 0, true)]),
            ]
        )
        .is_err()
    );
    assert!(
        DirectChain::prepare_recovered_state(
            3,
            [
                (key(1), committed(3), vec![member(7, 1, 0, true)]),
                (key(1), committed(3), vec![member(8, 2, 0, true)]),
            ]
        )
        .is_err()
    );
    assert!(
        DirectChain::prepare_recovered_state(3, [(key(1), pending(), vec![member(7, 1, 0, true)])])
            .is_err()
    );
    assert!(
        DirectChain::prepare_recovered_state(
            3,
            [(key(1), committed(4), vec![member(7, 1, 0, true)])]
        )
        .is_err()
    );
    assert!(
        DirectChain::prepare_recovered_state(
            3,
            [(key(1), aborted(), vec![member(7, 1, 0, false)])]
        )
        .is_err()
    );
    assert!(
        DirectChain::prepare_recovered_state(
            3,
            [(key(1), committed(3), vec![member(7, 1, raw(2), false)])]
        )
        .is_err()
    );
    assert!(DirectChain::prepare_recovered_state(3, [(key(1), committed(3), Vec::new())]).is_err());
    assert!(
        DirectChain::prepare_recovered_state(u64::MAX, Vec::<DirectChainPublication>::new())
            .is_err()
    );
}

#[test]
fn cold_recovery_rebases_clock_and_invalidates_old_physical_positions() -> Result<()> {
    let chain = DirectChain::default();
    chain.register_object_members(key(1), committed(3), [append(7, 1, None)])?;
    chain.observe_timestamp(99)?;
    let old = chain.navigation_position(key(1), raw(1), object(7))?;
    install(
        &chain,
        DirectChain::prepare_recovered_state(
            4,
            [(key(2), committed(4), vec![member(7, 10, 0, true)])],
        )?,
    )?;
    let new = chain.navigation_position(key(2), raw(10), object(7))?;
    assert_ne!(old.epoch(), new.epoch());
    assert!(new.strictly_after(&old).is_err());
    assert!(old.strictly_after(&new).is_err());
    assert!(chain.outcome(key(1), raw(1)).is_err());
    assert_eq!(chain.timestamp_floor()?, 4);
    assert_eq!(chain.next_timestamp()?, 5);
    assert_eq!(chain.latest_object_timestamp(object(7))?, Some(4));
    Ok(())
}

#[test]
fn navigation_cannot_compare_different_objects_or_registry_epochs() -> Result<()> {
    let first = DirectChain::default();
    let second = DirectChain::default();
    first.register_object_members(
        key(1),
        committed(3),
        [append(7, 1, None), append(8, 2, None)],
    )?;
    second.register_object_members(key(1), committed(3), [append(7, 1, None)])?;
    let a = first.navigation_position(key(1), raw(1), object(7))?;
    let b = first.navigation_position(key(1), raw(2), object(8))?;
    let c = second.navigation_position(key(1), raw(1), object(7))?;
    assert_ne!(a.epoch(), 0);
    assert_ne!(a.epoch(), c.epoch());
    assert!(a.strictly_after(&b).is_err());
    assert!(a.strictly_after(&c).is_err());
    Ok(())
}

struct SuffixFixture {
    chain: DirectChain,
    root: Arc<CommitRecord>,
    committed_suffix: Arc<CommitRecord>,
    aborted_suffix: Arc<CommitRecord>,
    pending_suffix: Arc<CommitRecord>,
}
impl SuffixFixture {
    fn new() -> Result<Self> {
        let chain = DirectChain::default();
        let root = committed(3);
        let committed_suffix = committed(8);
        let aborted_suffix = aborted();
        let pending_suffix = pending();
        chain.register_object_members(key(1), root.clone(), [append(7, 1, None)])?;
        chain.register_object_members(
            key(2),
            committed_suffix.clone(),
            [append(7, 2, Some((1, 1)))],
        )?;
        chain.register_object_members(
            key(3),
            aborted_suffix.clone(),
            [append(7, 3, Some((2, 2)))],
        )?;
        chain.register_object_members(
            key(4),
            pending_suffix.clone(),
            [append(7, 4, Some((3, 3))), append(8, 5, None)],
        )?;
        chain.observe_timestamp(8)?;
        Ok(Self {
            chain,
            root,
            committed_suffix,
            aborted_suffix,
            pending_suffix,
        })
    }
    fn selected_root(&self) -> Result<PreparedDirectChainState> {
        DirectChain::prepare_recovered_state(
            3,
            [(key(1), self.root.clone(), vec![member(7, 1, 0, true)])],
        )
    }
}

#[test]
fn unchanged_checkpoint_retains_epoch_all_ranks_and_shared_pending_aborted_suffix() -> Result<()> {
    let fixture = SuffixFixture::new()?;
    let epoch = fixture
        .chain
        .navigation_position(key(1), raw(1), object(7))?
        .epoch();
    let prepared = fixture
        .chain
        .preserve_uncovered_checkpoint_members(fixture.selected_root()?, |k| {
            Ok(k.transaction <= 1)
        })?;
    prepared.validate_checkpoint(&fixture.chain)?;
    let displaced = {
        let mut guard = fixture.chain.lock_recovered_install()?;
        guard.validate_checkpoint(&prepared)?;
        guard.install(prepared)
    };
    drop(displaced);
    for transaction in 1..=4 {
        let position = fixture.chain.navigation_position(
            key(transaction),
            raw(u64::from(transaction)),
            object(7),
        )?;
        assert_eq!(position.epoch(), epoch);
        assert_eq!(position.ordinal().unwrap().get(), u64::from(transaction));
    }
    assert_eq!(rank(&fixture.chain, 4, 5, 8)?, Some(1));
    for (transaction, outcome) in [
        (2, &fixture.committed_suffix),
        (3, &fixture.aborted_suffix),
        (4, &fixture.pending_suffix),
    ] {
        assert!(Arc::ptr_eq(
            &fixture
                .chain
                .publication_outcome(key(transaction))?
                .unwrap(),
            outcome
        ));
    }
    assert_eq!(fixture.chain.outcome(key(3), raw(3))?, CommitState::Aborted);
    assert_eq!(fixture.chain.outcome(key(4), raw(4))?, CommitState::Pending);
    assert_eq!(fixture.chain.latest_object_timestamp(object(7))?, Some(8));
    assert_eq!(fixture.chain.timestamp_floor()?, 8);
    fixture.pending_suffix.commit(11)?;
    assert_eq!(fixture.chain.latest_object_timestamp(object(7))?, Some(11));
    assert_eq!(fixture.chain.latest_object_timestamp(object(8))?, Some(11));
    Ok(())
}

#[test]
fn unchanged_checkpoint_rejects_missing_middle_and_terminal_suffix_ranks() -> Result<()> {
    let chain = DirectChain::default();
    let root = committed(3);
    chain.register_object_members(key(1), root.clone(), [append(7, 1, None)])?;
    chain.register_object_members(key(2), committed(4), [append(7, 2, Some((1, 1)))])?;
    chain.register_object_members(key(3), aborted(), [append(7, 3, Some((2, 2)))])?;
    let selected = || {
        DirectChain::prepare_recovered_state(
            3,
            [(key(1), root.clone(), vec![member(7, 1, 0, true)])],
        )
    };
    let before = revision(&chain)?;
    // Covered rank 2 disappears while uncovered rank 3 survives.
    let middle = chain
        .preserve_uncovered_checkpoint_members(selected()?, |k| Ok(k.transaction <= 2))
        .unwrap_err();
    assert!(middle.to_string().contains("predecessor rank"));
    // All later ranks disappear even though a root still exists.
    let suffix = chain
        .preserve_uncovered_checkpoint_members(selected()?, |_| Ok(true))
        .unwrap_err();
    assert!(suffix.to_string().contains("suffix rank"));
    assert_eq!(revision(&chain)?, before);
    assert_eq!(rank(&chain, 3, 3, 7)?, Some(3));
    Ok(())
}

#[test]
fn unchanged_checkpoint_rejects_missing_prefix_even_if_remaining_chain_is_well_formed() -> Result<()>
{
    let chain = DirectChain::default();
    let root = committed(3);
    chain.register_object_members(key(1), root, [append(7, 1, None)])?;
    chain.register_object_members(key(2), aborted(), [append(7, 2, Some((1, 1)))])?;
    // No selected current members, but an uncovered ordinal-2 member survives.
    let selected = DirectChain::prepare_recovered_state(3, Vec::<DirectChainPublication>::new())?;
    let error = chain
        .preserve_uncovered_checkpoint_members(selected, |k| Ok(k.transaction == 1))
        .unwrap_err();
    assert!(error.to_string().contains("predecessor rank"));
    assert_eq!(rank(&chain, 1, 1, 7)?, Some(1));
    assert_eq!(rank(&chain, 2, 2, 7)?, Some(2));
    Ok(())
}

#[test]
fn unchanged_checkpoint_can_drop_an_entire_covered_dead_object() -> Result<()> {
    let chain = DirectChain::default();
    let root = committed(3);
    chain.register_object_members(key(1), root.clone(), [append(7, 1, None)])?;
    chain.register_object_members(key(2), committed(4), [append(8, 2, None)])?;
    let old = chain.navigation_position(key(1), raw(1), object(7))?;
    let prepared =
        DirectChain::prepare_recovered_state(3, [(key(1), root, vec![member(7, 1, 0, true)])])?;
    let prepared = chain.preserve_uncovered_checkpoint_members(prepared, |_| Ok(true))?;
    let displaced = chain.lock_recovered_install()?.install(prepared);
    drop(displaced);
    assert_eq!(chain.navigation_position(key(1), raw(1), object(7))?, old);
    assert!(chain.outcome(key(2), raw(2)).is_err());
    assert_eq!(chain.latest_object_timestamp(object(8))?, None);
    Ok(())
}

#[test]
fn checkpoint_rejects_conflicting_shared_outcome_and_pending_coverage() -> Result<()> {
    let fixture = SuffixFixture::new()?;
    let before = revision(&fixture.chain)?;
    let wrong_outcome = DirectChain::prepare_recovered_state(
        3,
        [(key(1), committed(3), vec![member(7, 1, 0, true)])],
    )?;
    assert!(
        fixture
            .chain
            .preserve_uncovered_checkpoint_members(wrong_outcome, |_| Ok(false))
            .is_err()
    );
    let error = fixture
        .chain
        .preserve_uncovered_checkpoint_members(fixture.selected_root()?, |_| Ok(true))
        .unwrap_err();
    assert!(error.to_string().contains("pending publication"));
    assert_eq!(revision(&fixture.chain)?, before);
    assert!(Arc::ptr_eq(
        &fixture.chain.publication_outcome(key(4))?.unwrap(),
        &fixture.pending_suffix
    ));
    Ok(())
}

#[test]
fn normalized_checkpoint_prefers_exact_preservation_when_possible() -> Result<()> {
    let fixture = SuffixFixture::new()?;
    let before = fixture
        .chain
        .navigation_position(key(1), raw(1), object(7))?;
    let prepared = fixture
        .chain
        .prepare_normalized_checkpoint(
            fixture.selected_root()?,
            |k| Ok(k.transaction <= 1),
            |_| Ok(false),
        )?;
    prepared.validate_checkpoint(&fixture.chain)?;
    let displaced = fixture.chain.lock_recovered_install()?.install(prepared);
    drop(displaced);
    assert_eq!(
        fixture
            .chain
            .navigation_position(key(1), raw(1), object(7))?,
        before
    );
    assert_eq!(rank(&fixture.chain, 4, 4, 7)?, Some(4));
    assert_eq!(fixture.chain.outcome(key(4), raw(4))?, CommitState::Pending);
    Ok(())
}

#[test]
fn normalized_changed_topology_rejects_undischarged_uncovered_aborted_suffix() -> Result<()> {
    let chain = DirectChain::default();
    let root = committed(3);
    let suffix = aborted();
    chain.register_object_members(key(1), root.clone(), [append(7, 1, None)])?;
    chain.register_object_members(key(2), suffix.clone(), [append(7, 2, Some((1, 1)))])?;
    let before = revision(&chain)?;
    let old = chain.navigation_position(key(2), raw(2), object(7))?;
    let replacement =
        DirectChain::prepare_recovered_state(3, [(key(1), root, vec![member(7, 10, 0, true)])])?;
    assert!(
        chain
            .prepare_normalized_checkpoint(replacement, |k| Ok(k.transaction == 1), |_| Ok(false))
            .is_err()
    );
    assert_eq!(revision(&chain)?, before);
    assert_eq!(chain.navigation_position(key(2), raw(2), object(7))?, old);
    assert!(Arc::ptr_eq(
        &chain.publication_outcome(key(2))?.unwrap(),
        &suffix
    ));
    assert_eq!(chain.outcome(key(2), raw(2))?, CommitState::Aborted);
    Ok(())
}

#[test]
fn normalized_changed_topology_drops_only_discharged_aborted_suffix() -> Result<()> {
    // An interrupted commit on a stream the selected bundle abandons recovers
    // as an aborted suffix that the bundle's transaction floor does not cover.
    let root = committed(3);
    let replacement = || {
        DirectChain::prepare_recovered_state(
            3,
            [(key(1), root.clone(), vec![member(7, 10, 0, true)])],
        )
    };
    // A pending uncovered publication is never dropped, discharged or not.
    let held = DirectChain::default();
    held.register_object_members(key(1), root.clone(), [append(7, 1, None)])?;
    held.register_object_members(key(3), pending(), [append(8, 3, None)])?;
    assert!(
        held.prepare_normalized_checkpoint(replacement()?, |k| Ok(k.transaction == 1), |_| Ok(
            true
        ))
        .is_err()
    );
    assert_eq!(held.outcome(key(3), raw(3))?, CommitState::Pending);

    let chain = DirectChain::default();
    chain.register_object_members(key(1), root.clone(), [append(7, 1, None)])?;
    chain.register_object_members(key(2), aborted(), [append(7, 2, Some((1, 1)))])?;
    let before = revision(&chain)?;
    assert!(
        chain
            .prepare_normalized_checkpoint(replacement()?, |k| Ok(k.transaction == 1), |_| Ok(
                false
            ))
            .is_err()
    );
    assert_eq!(revision(&chain)?, before);
    assert_eq!(chain.outcome(key(2), raw(2))?, CommitState::Aborted);
    let prepared = chain.prepare_normalized_checkpoint(
        replacement()?,
        |k| Ok(k.transaction == 1),
        |k| Ok(k.transaction == 2),
    )?;
    prepared.validate_checkpoint(&chain)?;
    let displaced = chain.lock_recovered_install()?.install(prepared);
    drop(displaced);
    assert_eq!(chain.outcome(key(1), raw(10))?, CommitState::Committed(3));
    assert!(chain.outcome(key(2), raw(2)).is_err());
    assert_eq!(rank(&chain, 1, 10, 7)?, Some(1));
    Ok(())
}

#[test]
fn normalized_replacement_changes_epoch_and_demotes_old_same_id_member_to_e() -> Result<()> {
    let chain = DirectChain::default();
    let outcome = committed(3);
    chain.register_object_members(key(1), outcome.clone(), [append(7, 1, None)])?;
    let old = chain.navigation_position(key(1), raw(1), object(7))?;
    let selected = || {
        DirectChain::prepare_recovered_state(
            3,
            [(
                key(1),
                outcome.clone(),
                vec![member(7, 10, 0, true), member(7, 1, 0, false)],
            )],
        )
    };
    assert!(
        chain
            .preserve_uncovered_checkpoint_members(selected()?, |_| Ok(true))
            .is_err()
    );
    assert_eq!(chain.navigation_position(key(1), raw(1), object(7))?, old);
    let prepared = chain.prepare_normalized_checkpoint(selected()?, |_| Ok(true), |_| Ok(false))?;
    prepared.validate_checkpoint(&chain)?;
    let displaced = chain.lock_recovered_install()?.install(prepared);
    drop(displaced);
    let new = chain.navigation_position(key(1), raw(10), object(7))?;
    let historical = chain.navigation_position(key(1), raw(1), object(7))?;
    assert_ne!(new.epoch(), old.epoch());
    assert_eq!(new.ordinal().unwrap().get(), 1);
    assert_eq!(historical.ordinal(), None);
    assert!(new.strictly_after(&old).is_err());
    assert!(new.strictly_after(&historical).is_err());
    assert!(
        chain
            .register_object_members(key(2), pending(), [append(7, 2, Some((1, 1)))])
            .is_err()
    );
    chain.register_object_members(key(2), pending(), [append(7, 2, Some((1, 10)))])?;
    assert_eq!(rank(&chain, 2, 2, 7)?, Some(2));
    Ok(())
}

#[test]
fn stale_checkpoint_revision_is_rejected_without_installing_or_losing_new_append() -> Result<()> {
    let chain = DirectChain::default();
    let root = committed(3);
    chain.register_object_members(key(1), root.clone(), [append(7, 1, None)])?;
    let selected =
        DirectChain::prepare_recovered_state(3, [(key(1), root, vec![member(7, 1, 0, true)])])?;
    let prepared = chain.preserve_uncovered_checkpoint_members(selected, |_| Ok(true))?;
    prepared.validate_checkpoint(&chain)?;
    let suffix = pending();
    chain.register_object_members(key(2), suffix.clone(), [append(7, 2, Some((1, 1)))])?;
    assert!(prepared.validate_checkpoint(&chain).is_err());
    {
        let guard = chain.lock_recovered_install()?;
        assert!(guard.validate_checkpoint(&prepared).is_err());
        // Do not invoke the infallible installer after a failed validation.
    }
    assert_eq!(rank(&chain, 2, 2, 7)?, Some(2));
    assert!(Arc::ptr_eq(
        &chain.publication_outcome(key(2))?.unwrap(),
        &suffix
    ));
    Ok(())
}

#[test]
fn fresh_normalized_checkpoint_also_binds_live_revision() -> Result<()> {
    let chain = DirectChain::default();
    let root = committed(3);
    chain.register_object_members(key(1), root.clone(), [append(7, 1, None)])?;
    let selected =
        DirectChain::prepare_recovered_state(3, [(key(1), root, vec![member(7, 10, 0, true)])])?;
    let prepared = chain.prepare_normalized_checkpoint(selected, |_| Ok(true), |_| Ok(false))?;
    prepared.validate_checkpoint(&chain)?;
    chain.observe_timestamp(4)?;
    assert!(prepared.validate_checkpoint(&chain).is_err());
    assert!(chain.outcome(key(1), raw(10)).is_err());
    assert_eq!(rank(&chain, 1, 1, 7)?, Some(1));
    Ok(())
}

#[test]
fn checkpoint_epoch_binding_rejects_another_registry_with_same_revision() -> Result<()> {
    let first = DirectChain::default();
    let second = DirectChain::default();
    let root = committed(3);
    first.register_object_members(key(1), root.clone(), [append(7, 1, None)])?;
    second.register_object_members(key(1), root.clone(), [append(7, 1, None)])?;
    assert_eq!(revision(&first)?, revision(&second)?);
    let selected =
        DirectChain::prepare_recovered_state(3, [(key(1), root, vec![member(7, 1, 0, true)])])?;
    let prepared = first.preserve_uncovered_checkpoint_members(selected, |_| Ok(true))?;
    prepared.validate_checkpoint(&first)?;
    assert!(prepared.validate_checkpoint(&second).is_err());
    Ok(())
}

#[test]
fn clock_is_monotone_and_overflow_does_not_wrap() -> Result<()> {
    let chain = DirectChain::default();
    assert_eq!(chain.next_timestamp()?, 1);
    chain.observe_timestamp(30)?;
    let before = revision(&chain)?;
    chain.observe_timestamp(10)?;
    assert_eq!(revision(&chain)?, before);
    assert_eq!(chain.next_timestamp()?, 31);
    assert!(chain.observe_timestamp(u64::MAX).is_err());
    assert_eq!(chain.timestamp_floor()?, 30);
    chain.observe_timestamp(u64::MAX - 1)?;
    assert!(chain.next_timestamp().is_err());
    Ok(())
}

#[test]
fn ordinal_exhaustion_fails_before_registering_any_batch_member() -> Result<()> {
    let chain = DirectChain::default();
    chain.register_object_members(key(1), committed(3), [append(7, 1, None)])?;
    // Boundary injection avoids constructing u64::MAX physical predecessors.
    {
        let mut guard = chain.lock_recovered_install()?;
        let maximum = NonZeroU64::new(u64::MAX).unwrap();
        guard
            .0
            .publications
            .get_mut(&key(1))
            .unwrap()
            .members
            .get_mut(&raw(1))
            .unwrap()
            .ordinal = Some(maximum);
        guard.0.objects.get_mut(&object(7)).unwrap().tail_ordinal = Some(maximum);
    }
    let before = revision(&chain)?;
    let error = chain
        .register_object_members(
            key(2),
            pending(),
            [append(8, 20, None), append(7, 2, Some((1, 1)))],
        )
        .unwrap_err();
    assert!(error.to_string().contains("ordinal exhausted"));
    assert_eq!(revision(&chain)?, before);
    assert!(chain.publication_outcome(key(2))?.is_none());
    assert_eq!(chain.latest_object_timestamp(object(8))?, None);
    assert_eq!(rank(&chain, 1, 1, 7)?, Some(u64::MAX));
    Ok(())
}

#[test]
fn revision_exhaustion_leaves_membership_and_timestamp_unchanged() -> Result<()> {
    let chain = DirectChain::default();
    chain.register_object_members(key(1), committed(3), [append(7, 1, None)])?;
    {
        chain.lock_recovered_install()?.0.revision = u64::MAX;
    }
    assert!(
        chain
            .register_object_members(key(2), pending(), [append(7, 2, Some((1, 1)))])
            .is_err()
    );
    assert!(chain.observe_timestamp(4).is_err());
    assert_eq!(chain.timestamp_floor()?, 0);
    assert!(chain.publication_outcome(key(2))?.is_none());
    assert_eq!(rank(&chain, 1, 1, 7)?, Some(1));
    assert_eq!(revision(&chain)?, u64::MAX);
    Ok(())
}

#[test]
fn scoped_certificate_keeps_exact_membership_and_a_fresh_shared_decision() -> Result<()> {
    let chain = DirectChain::default();
    let decision = pending();
    chain.register_object_members(key(1), decision.clone(), [append(7, 1, None)])?;
    let certificate = chain.read_certificate(key(1), raw(1), object(7))?;
    assert_eq!(
        certificate.position,
        chain.navigation_position(key(1), raw(1), object(7))?
    );
    assert!(Arc::ptr_eq(&certificate.outcome, &decision));
    assert_eq!(certificate.outcome.state(), CommitState::Pending);
    for (publication, address, identity) in [
        (key(2), raw(1), object(7)),
        (key(1), raw(2), object(7)),
        (key(1), raw(1), object(8)),
    ] {
        assert!(
            chain
                .read_certificate(publication, address, identity)
                .is_err()
        );
    }
    decision.commit(9)?;
    assert_eq!(certificate.outcome.state(), CommitState::Committed(9));
    chain.register_object_members(key(2), pending(), [append(7, 2, Some((1, 1)))])?;
    // Appending cannot invalidate a scoped old member's position. A checkpoint
    // can replace it only outside User admission, where this cache is discarded.
    assert_eq!(
        certificate.position,
        chain.navigation_position(key(1), raw(1), object(7))?
    );
    Ok(())
}

/// `UniqueStamps` (single-version clock): two commits that reserve before
/// either publishes get distinct timestamps. The old `floor + 1` gave both
/// the same one (`WriteSetChain.tla`, fault `floor-plus-one`).
#[test]
fn reserved_chain_timestamps_are_unique_before_any_commit() -> Result<()> {
    let chain = DirectChain::default();
    assert_eq!(chain.next_timestamp()?, 1);
    assert_eq!(chain.reserve_timestamp()?, 1);
    assert_eq!(chain.reserve_timestamp()?, 2);
    assert_eq!(chain.timestamp_floor()?, 0);
    assert_eq!(chain.next_timestamp()?, 3);
    Ok(())
}

/// Commits of disjoint objects may publish out of timestamp order: the
/// floor is the greatest committed timestamp, never lowered, and an aborted
/// reservation is not handed out again.
#[test]
fn out_of_order_commits_keep_the_greatest_floor_and_burn_aborted_values() -> Result<()> {
    let chain = DirectChain::default();
    let first = chain.reserve_timestamp()?;
    let second = chain.reserve_timestamp()?;
    let aborted = chain.reserve_timestamp()?;
    chain.observe_timestamp(second)?;
    chain.observe_timestamp(first)?;
    assert_eq!(chain.timestamp_floor()?, second);
    assert_eq!(chain.reserve_timestamp()?, aborted + 1);
    Ok(())
}

/// Reservations from many threads at once are distinct.
#[test]
fn concurrent_chain_reservations_are_unique() -> Result<()> {
    let chain = Arc::new(DirectChain::default());
    let threads = (0..8)
        .map(|_| {
            let chain = chain.clone();
            std::thread::spawn(move || {
                (0..500)
                    .map(|_| chain.reserve_timestamp().unwrap())
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Vec<_>>();
    let mut all = threads
        .into_iter()
        .flat_map(|thread| thread.join().unwrap())
        .collect::<Vec<_>>();
    all.sort_unstable();
    let count = all.len();
    all.dedup();
    assert_eq!(all.len(), count);
    assert_eq!(*all.last().unwrap(), 4000);
    Ok(())
}

/// Recovery: the clock is RAM and restarts at the recovered floor (the
/// greatest durable committed timestamp), so every later timestamp is above
/// every committed one. A live checkpoint install keeps the clock, so values
/// reserved before it stay burned.
#[test]
fn the_chain_clock_restarts_at_the_recovered_floor_and_survives_checkpoints() -> Result<()> {
    let chain = DirectChain::default();
    for _ in 0..50 {
        chain.reserve_timestamp()?;
    }
    install(&chain, DirectChain::prepare_recovered_state(30, Vec::<DirectChainPublication>::new())?)?;
    assert_eq!(chain.timestamp_floor()?, 30);
    assert_eq!(chain.reserve_timestamp()?, 31);
    for _ in 0..9 {
        chain.reserve_timestamp()?;
    }
    let prepared = DirectChain::prepare_recovered_state(35, Vec::<DirectChainPublication>::new())?;
    let prepared = chain.preserve_uncovered_checkpoint_members(prepared, |_| Ok(true))?;
    let displaced = chain.lock_recovered_install()?.install(prepared);
    drop(displaced);
    assert_eq!(chain.timestamp_floor()?, 35);
    assert_eq!(chain.reserve_timestamp()?, 41);
    Ok(())
}

/// The clock never hands out `u64::MAX`.
#[test]
fn the_chain_clock_refuses_exhaustion() -> Result<()> {
    let chain = DirectChain::default();
    install(&chain, DirectChain::prepare_recovered_state(u64::MAX - 2, Vec::<DirectChainPublication>::new())?)?;
    assert_eq!(chain.reserve_timestamp()?, u64::MAX - 1);
    assert!(chain.reserve_timestamp().is_err());
    assert!(chain.reserve_timestamp().is_err());
    Ok(())
}
