use super::*;

fn key() -> SourceKey {
    SourceKey {
        incarnation_high: 1,
        incarnation_low: 2,
        region: 0,
        chunk: 10,
        span_blocks: 3,
        generation: 7,
    }
}

fn rejects<T>(result: Result<T>, message: &str) {
    match result {
        Ok(_) => panic!("expected rejection: {message}"),
        Err(error) => assert!(
            format!("{error:#}").contains(message),
            "unexpected rejection: {error:#}"
        ),
    }
}

#[test]
fn exclusive_trace_blocks_users_and_physical_maintenance() {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    runtime.set_durable_gc_pending(true).unwrap();
    runtime
        .set_retained_gc_admission(RetainedGcAdmission::ExclusiveTrace)
        .unwrap();
    rejects(runtime.ensure_quiescent_cleaner_admission(), "exclusive");
    rejects(
        runtime.begin_source_retirement(key(), gc.permit()),
        "source retirement requires",
    );
    rejects(
        runtime.source_retirement_authority(gc.permit()),
        "source retirement requires",
    );
    rejects(
        runtime.begin_capture_session(gc.permit()),
        "capture session requires",
    );
    drop(gc);
    rejects(
        runtime.begin_user_transaction_region(),
        "durable persistent GC",
    );
    rejects(
        runtime.ensure_durable_gc_mutation_allowed(),
        "durable persistent GC",
    );
    rejects(runtime.acquire_log_segment(), "user admission");
    rejects(runtime.begin_persistent_gc(), "durable persistent GC");
    rejects(
        runtime.begin_persistent_gc_with_policy(),
        "durable persistent GC",
    );
    assert!(runtime.source_lease_usage().unwrap().is_none());
}

#[test]
fn open_trace_admits_users_leases_and_binding_but_not_retirement() {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    runtime.set_durable_gc_pending(true).unwrap();
    runtime
        .set_retained_gc_admission(RetainedGcAdmission::OpenTrace)
        .unwrap();
    drop(gc);

    let user = runtime.begin_user_transaction_region().unwrap();
    runtime.ensure_durable_gc_mutation_allowed().unwrap();
    runtime.allocate_transaction_id().unwrap();
    let segment = runtime.acquire_log_segment().unwrap();
    let scope = ControlScope {
        incarnation_high: key().incarnation_high,
        incarnation_low: key().incarnation_low,
        region: key().region,
    };
    let bound = runtime
        .bind_unsealed_log_segment_for_scope(segment, scope)
        .unwrap();
    assert_eq!(segment, bound);
    let lease = runtime.acquire_source_lease(key(), &user).unwrap();
    rejects(
        runtime.begin_durable_gc_with_policy(),
        "user transaction commit",
    );
    drop(user);
    runtime.release_log_segment_reusable(bound).unwrap();
    rejects(runtime.begin_persistent_gc(), "durable persistent GC");
    rejects(
        runtime.begin_persistent_gc_with_policy(),
        "durable persistent GC",
    );

    // An actual exclusive GC permit does not itself grant physical maintenance
    // while the retained phase is OpenTrace. Use a disjoint key so rejection
    // cannot be attributed to the live source lease.
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    let disjoint = SourceKey { region: 1, ..key() };
    rejects(
        runtime.begin_source_retirement(disjoint, gc.permit()),
        "source retirement requires",
    );
    rejects(
        runtime.source_retirement_authority(gc.permit()),
        "source retirement requires",
    );
    rejects(runtime.ensure_quiescent_cleaner_admission(), "exclusive");
    rejects(
        runtime.begin_capture_session(gc.permit()),
        "capture session requires",
    );
    let usage = runtime.source_lease_usage().unwrap().unwrap();
    assert_eq!((usage.live_leases, usage.live_intents), (1, 0));
    drop(gc);
    drop(lease);
    let _user = runtime.begin_user_transaction_region().unwrap();
}

#[test]
fn gc_entry_close_latches_admission_until_explicit_reopen() {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    runtime.set_durable_gc_pending(true).unwrap();
    runtime
        .set_retained_gc_admission(RetainedGcAdmission::OpenTrace)
        .unwrap();
    drop(gc);
    drop(runtime.begin_user_transaction_region().unwrap());

    // Match the durable GC entry path: acquire its real permit, then close
    // before work that could fail. Dropping the permit cannot reopen users.
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    runtime.close_retained_gc_admission().unwrap();
    drop(gc);
    rejects(
        runtime.begin_user_transaction_region(),
        "durable persistent GC",
    );
    rejects(
        runtime.set_retained_gc_admission(RetainedGcAdmission::OpenTrace),
        "exclusive pending GC",
    );
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    runtime.close_retained_gc_admission().unwrap();
    rejects(
        runtime.begin_source_retirement(key(), gc.permit()),
        "source retirement requires",
    );
    runtime
        .set_retained_gc_admission(RetainedGcAdmission::OpenTrace)
        .unwrap();
    drop(gc);
    let _user = runtime.begin_user_transaction_region().unwrap();
}

#[test]
fn finalized_keeps_users_closed_and_allows_cleaner_and_capture() {
    let runtime = TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    runtime.set_durable_gc_pending(true).unwrap();
    runtime
        .set_retained_gc_admission(RetainedGcAdmission::ExclusiveTrace)
        .unwrap();
    // The caller establishes the durable F seal; these guards only authorize
    // subsequent maintenance and do not prove that publication themselves.
    runtime
        .set_retained_gc_admission(RetainedGcAdmission::Finalized)
        .unwrap();
    runtime.ensure_quiescent_cleaner_admission().unwrap();
    runtime
        .source_retirement_authority(gc.permit())
        .unwrap()
        .try_begin(key())
        .unwrap()
        .unwrap()
        .finish_rejected()
        .unwrap();
    let session = runtime.begin_capture_session(gc.permit()).unwrap();
    session.validate().unwrap();
    drop(gc);
    rejects(
        runtime.begin_user_transaction_region(),
        "durable persistent GC",
    );
    rejects(runtime.begin_persistent_gc(), "durable persistent GC");

    let gc = runtime.begin_durable_gc_with_policy().unwrap();
    session.validate().unwrap();
    drop(session);
    runtime.set_durable_gc_pending(false).unwrap();
    drop(gc);
    let _user = runtime.begin_user_transaction_region().unwrap();
}
