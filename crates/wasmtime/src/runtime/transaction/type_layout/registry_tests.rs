use super::*;

fn array(id: u32, element_size: u32) -> PersistentTypeLayout {
    PersistentTypeLayout::Array {
        id: TypeLayoutId::new(id).unwrap(),
        fingerprint: 42,
        element_size,
        element_kind: TraceSlotKind::ObjectRef,
    }
}

#[test]
fn shared_registry_clone_is_cheap_and_mutation_preserves_value_isolation() {
    let mut first = TypeLayoutRegistry::default();
    first.insert(array(1, 8)).unwrap();
    let mut second = first.clone();
    assert!(Arc::ptr_eq(&first.layouts, &second.layouts));
    assert!(Arc::ptr_eq(&first.fingerprints, &second.fingerprints));
    second.insert(array(2, 8)).unwrap();
    first.insert(array(3, 8)).unwrap();
    assert!(!first.contains(TypeLayoutId::new(2).unwrap()));
    assert!(!second.contains(TypeLayoutId::new(3).unwrap()));
    assert_eq!(
        first
            .ids_for_fingerprint(42)
            .map(TypeLayoutId::get)
            .collect::<Vec<_>>(),
        [1, 3]
    );
    assert_eq!(
        second
            .ids_for_fingerprint(42)
            .map(TypeLayoutId::get)
            .collect::<Vec<_>>(),
        [1, 2]
    );
}

#[test]
fn representative_checks_reject_collisions_without_changing_aliases() {
    let mut registry = TypeLayoutRegistry::default();
    for id in (1..=100).rev() {
        registry.insert(array(id, 8)).unwrap();
    }
    let shared = registry.clone();
    assert!(registry.insert(array(101, 16)).is_err());
    assert!(registry.insert(array(50, 16)).is_err());
    assert!(Arc::ptr_eq(&registry.layouts, &shared.layouts));
    assert!(Arc::ptr_eq(&registry.fingerprints, &shared.fingerprints));
    assert_eq!(
        registry
            .ids_for_fingerprint(42)
            .map(TypeLayoutId::get)
            .collect::<Vec<_>>(),
        (1..=100).rev().collect::<Vec<_>>()
    );
    let mut last = None;
    for id in 1..=100 {
        let layout = registry.next_layout_after(last).unwrap();
        assert_eq!(layout.id().get(), id);
        last = Some(layout.id());
    }
    assert!(registry.next_layout_after(last).is_none());
}

#[test]
fn registry_insert_rejects_struct_fields_above_existing_schema_bound() {
    let mut registry = TypeLayoutRegistry::default();
    let oversized = PersistentTypeLayout::Struct {
        id: TypeLayoutId::new(1).unwrap(),
        fingerprint: 42,
        body_size: 8,
        fields: vec![
            StructTraceField {
                field_index: 0,
                field_offset: 0,
                value_size: 8,
                kind: TraceSlotKind::ObjectRef
            };
            MAX_STRUCT_TRACE_FIELDS + 1
        ],
    };
    assert!(registry.insert(oversized).is_err());
    assert!(registry.iter().next().is_none());
    assert!(registry.ids_for_fingerprint(42).next().is_none());
}
