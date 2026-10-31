use super::*;
use crate::runtime::transaction::object_access::ResourceLimits;

fn resources(bytes: usize) -> ResourceBudget {
    ResourceBudget::new(ResourceLimits {
        total_bytes: bytes,
        class_bytes: [bytes; 8],
        max_reservations: 16,
    })
    .unwrap()
}

#[test]
fn charged_payload_remains_charged_after_its_producer_handle_is_dropped() {
    let observer = resources(4096);
    let payload = {
        let producer = observer.clone();
        let mut builder =
            PayloadBuilder::new(&producer, ResourceClass::Payload, ObjectKind::Array, 2).unwrap();
        builder
            .extend(&[ObjectValue::I32(10), ObjectValue::I32(20)])
            .unwrap();
        builder.finish().unwrap()
    };
    assert_eq!(
        payload.values(),
        &[ObjectValue::I32(10), ObjectValue::I32(20)]
    );
    assert_eq!(observer.usage().unwrap().live_reservations, 1);
    assert!(observer.usage().unwrap().reserved_bytes >= 2 * size_of::<ObjectValue>());
    drop(payload);
    assert_eq!(observer.usage().unwrap().reserved_bytes, 0);
}

#[test]
fn charged_payload_clone_reserves_the_additional_live_copy() {
    let budget = resources(4096);
    let mut builder =
        PayloadBuilder::new(&budget, ResourceClass::Workspace, ObjectKind::Struct, 1).unwrap();
    builder.push(ObjectValue::I64(50)).unwrap();
    let payload = builder.finish().unwrap();
    let single = budget.usage().unwrap().reserved_bytes;
    let clone = payload.try_clone().unwrap();
    assert_eq!(budget.usage().unwrap().reserved_bytes, 2 * single);
    assert_eq!(payload.as_payload(), clone.as_payload());
    drop(payload);
    assert_eq!(clone.values(), &[ObjectValue::I64(50)]);
    assert_eq!(budget.usage().unwrap().reserved_bytes, single);
    drop(clone);
    assert_eq!(budget.usage().unwrap().reserved_bytes, 0);
}

#[test]
fn charged_payload_clone_quota_failure_preserves_original_and_usage() {
    let budget = resources(bytes(4).unwrap() + size_of::<ResourceReservation>());
    let mut builder =
        PayloadBuilder::new(&budget, ResourceClass::Snapshot, ObjectKind::Array, 4).unwrap();
    builder
        .extend(&[
            ObjectValue::I32(7),
            ObjectValue::I32(7),
            ObjectValue::I32(7),
            ObjectValue::I32(7),
        ])
        .unwrap();
    let payload = builder.finish().unwrap();
    let before = budget.usage().unwrap();
    assert!(payload.try_clone().is_err());
    assert_eq!(budget.usage().unwrap(), before);
    assert_eq!(payload.values().len(), 4);
}

#[test]
fn charged_payload_admission_accounts_spare_capacity_and_transfer_keeps_charge() {
    let budget = resources(8192);
    let mut values = Vec::with_capacity(100);
    values.push(ObjectValue::I32(1));
    let mut payload = ChargedPayload::try_adopt(
        ObjectPayload::Struct(values),
        &budget,
        ResourceClass::Payload,
    )
    .unwrap();
    assert_eq!(payload.reserved_bytes(), bytes(payload.capacity()).unwrap());
    let charged = budget.usage().unwrap().reserved_bytes;
    payload.reclassify(ResourceClass::Snapshot).unwrap();
    let usage = budget.usage().unwrap();
    assert_eq!(usage.reserved_bytes, charged);
    assert_eq!(usage.by_class[ResourceClass::Payload as usize], 0);
    assert_eq!(usage.by_class[ResourceClass::Snapshot as usize], charged);
}

#[test]
fn charged_payload_failed_or_incomplete_decode_releases_capacity_without_growth() {
    let budget = resources(4096);
    let mut builder =
        PayloadBuilder::new(&budget, ResourceClass::Recovery, ObjectKind::Array, 1).unwrap();
    builder.push(ObjectValue::I32(1)).unwrap();
    let full = budget.usage().unwrap();
    assert!(builder.push(ObjectValue::I32(2)).is_err());
    assert_eq!(budget.usage().unwrap(), full);
    drop(builder);
    assert_eq!(budget.usage().unwrap().reserved_bytes, 0);
    let builder =
        PayloadBuilder::new(&budget, ResourceClass::Recovery, ObjectKind::Array, 1).unwrap();
    assert!(builder.finish().is_err());
    assert_eq!(budget.usage().unwrap().reserved_bytes, 0);
    assert!(
        PayloadBuilder::new(
            &budget,
            ResourceClass::Payload,
            ObjectKind::Array,
            usize::MAX
        )
        .is_err()
    );
    assert!(PayloadBuilder::new(&budget, ResourceClass::Metadata, ObjectKind::Array, 1).is_err());
    assert!(PayloadBuilder::new(&budget, ResourceClass::Payload, ObjectKind::I31, 1).is_err());
    assert_eq!(budget.usage().unwrap().live_reservations, 0);
}
