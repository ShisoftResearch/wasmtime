//! Transaction-local lifetime checks for single-version table read backoff.
use super::*;

#[test]
fn workspace_round_trip_keeps_backoff_with_its_transaction() -> Result<()> {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();
    let a = state.begin()?;
    state.table_restore_read_backoff(true);
    assert!(state.table_mutator_backed_off_for_test());

    let b = TransactionId::from_raw(a.as_raw() + 100);
    assert_eq!(state.enter_transaction(b)?, Some(a));
    assert!(!state.table_mutator_backed_off_for_test());
    assert_eq!(state.enter_transaction(a)?, Some(b));
    assert!(state.table_mutator_backed_off_for_test());
    assert_eq!(state.enter_transaction(b)?, Some(a));
    assert!(!state.table_mutator_backed_off_for_test());
    assert_eq!(state.enter_transaction(a)?, Some(b));
    assert!(state.table_mutator_backed_off_for_test());

    state.abort()?;
    state.restore_transaction(Some(b))?;
    state.abort()?;
    clear_current_thread_transaction_for_test();
    Ok(())
}

#[test]
fn failed_enter_restoration_preserves_backoff() -> Result<()> {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();
    let a = state.begin()?;
    state.table_restore_read_backoff(true);
    let previous = state.suspend_active_workspace()?;
    assert_eq!(previous, Some(a));
    assert!(!state.table_mutator_backed_off_for_test());
    // This is the restoration branch used when entering B cannot begin its
    // visibility snapshot, after A has already been suspended.
    state.restore_after_failed_enter(previous)?;
    assert_eq!(state.active_transaction(), Some(a));
    assert!(state.table_mutator_backed_off_for_test());
    state.abort()?;
    clear_current_thread_transaction_for_test();
    Ok(())
}

#[test]
fn ordinary_boundaries_and_staged_read_preserve_backoff() -> Result<()> {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let object = objects.allocate_struct(vec![ObjectValue::I32(17)])?;
    state.begin()?;
    state.table_restore_read_backoff(true);
    state.set_mutator_enabled(false);
    state.set_mutator_enabled(true);
    state.invalidate_mutator();
    state.bump_mutator_workspace();
    state.suspend_mutator_segment()?;
    state.resume_mutator_segment()?;
    assert!(state.table_mutator_backed_off_for_test());
    assert!(!state.table_mutator_segment_active_for_test());

    state.stage_struct_field(&mut objects, object, 0, ObjectValue::I32(29))?;
    assert_eq!(
        state.read_struct_field(&mut objects, object, 0)?,
        ObjectValue::I32(29)
    );
    assert!(state.table_mutator_backed_off_for_test());
    state.abort()?;
    state.begin()?;
    assert!(!state.table_mutator_backed_off_for_test());
    state.abort()?;
    clear_current_thread_transaction_for_test();
    Ok(())
}
