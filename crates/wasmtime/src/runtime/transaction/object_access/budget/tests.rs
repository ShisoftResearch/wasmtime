use super::*;

fn budget(total: usize, owners: usize) -> ResourceBudget {
    ResourceBudget::new(ResourceLimits {
        total_bytes: total,
        class_bytes: [total; CLASSES],
        max_reservations: owners,
    })
    .unwrap()
}

#[test]
fn access_budget_cloned_consumers_share_aggregate_capacity() {
    let header = size_of::<ResourceReservation>();
    let first = budget(2 * header + 100, 8);
    let second = first.clone();
    let a = first.reserve(ResourceClass::Workspace, 70).unwrap();
    let b = second.reserve(ResourceClass::Snapshot, 30).unwrap();
    let full = first.usage().unwrap();
    assert_eq!(full.reserved_bytes, first.limits().total_bytes);
    assert!(second.reserve(ResourceClass::Payload, 0).is_err());
    assert_eq!(first.usage().unwrap(), full);
    drop(a);
    let c = second.reserve(ResourceClass::Payload, 70).unwrap();
    assert_eq!(first.usage().unwrap().reserved_bytes, full.reserved_bytes);
    drop((b, c));
    let final_usage = first.usage().unwrap();
    assert_eq!(
        (final_usage.reserved_bytes, final_usage.live_reservations),
        (0, 0)
    );
    assert_eq!(final_usage.peak_reserved_bytes, full.reserved_bytes);
}

#[test]
fn access_budget_resize_and_transfer_fail_atomically_without_losing_old_charge() {
    let header = size_of::<ResourceReservation>();
    let mut limits = ResourceLimits {
        total_bytes: 1024,
        class_bytes: [1024; CLASSES],
        max_reservations: 8,
    };
    limits.class_bytes[ResourceClass::Snapshot as usize] = header + 20;
    let budget = ResourceBudget::new(limits).unwrap();
    let mut owner = budget.reserve(ResourceClass::Workspace, 80).unwrap();
    let before = budget.usage().unwrap();
    assert!(owner.resize(1024).is_err());
    assert!(owner.reclassify(ResourceClass::Snapshot).is_err());
    assert_eq!(budget.usage().unwrap(), before);
    assert_eq!(
        (owner.bytes(), owner.class()),
        (80, ResourceClass::Workspace)
    );
    owner.resize(20).unwrap();
    let reduced = budget.usage().unwrap().reserved_bytes;
    owner.reclassify(ResourceClass::Snapshot).unwrap();
    let moved = budget.usage().unwrap();
    assert_eq!(moved.reserved_bytes, reduced);
    assert_eq!(moved.by_class[ResourceClass::Workspace as usize], 0);
    assert_eq!(
        moved.by_class[ResourceClass::Snapshot as usize],
        header + 20
    );
    drop(owner);
    assert_eq!(budget.usage().unwrap().reserved_bytes, 0);
}

#[test]
fn access_budget_zero_byte_owners_are_bounded_and_overflow_is_rejected() {
    let budget = budget(4096, 1);
    let owner = budget.reserve(ResourceClass::Scratch, 0).unwrap();
    assert!(budget.reserve(ResourceClass::Scratch, 0).is_err());
    assert!(owner.try_clone().is_err());
    drop(owner);
    let before = budget.usage().unwrap();
    assert!(budget.reserve(ResourceClass::Scratch, usize::MAX).is_err());
    assert_eq!(budget.usage().unwrap(), before);
}

#[test]
fn access_budget_concurrent_consumers_cannot_multiply_owner_quota() {
    let budget = budget(4096, 4);
    let gate = Arc::new(std::sync::Barrier::new(9));
    std::thread::scope(|scope| {
        let mut jobs = Vec::new();
        for _ in 0..8 {
            let budget = budget.clone();
            let gate = gate.clone();
            jobs.push(scope.spawn(move || {
                let reservation = budget.reserve(ResourceClass::Payload, 100).ok();
                gate.wait();
                reservation.is_some()
            }));
        }
        gate.wait();
        let successful = jobs
            .into_iter()
            .map(|job| job.join().unwrap())
            .filter(|success| *success)
            .count();
        assert_eq!(successful, 4);
    });
    let usage = budget.usage().unwrap();
    assert_eq!((usage.live_reservations, usage.reserved_bytes), (0, 0));
    assert_eq!(usage.peak_reservations, 4);
}

#[test]
fn access_budget_poison_refuses_new_owners_but_drop_releases_existing_charge() {
    let budget = budget(4096, 4);
    let owner = budget.reserve(ResourceClass::Payload, 128).unwrap();
    let _ = std::panic::catch_unwind(|| {
        let _lock = budget.0.state.lock().unwrap();
        panic!("fault while holding resource owner");
    });
    assert!(budget.reserve(ResourceClass::Payload, 1).is_err());
    drop(owner);
    let state = budget.0.state.lock().unwrap_err().into_inner();
    assert_eq!((state.reserved_bytes, state.live_reservations), (0, 0));
}
