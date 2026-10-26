use super::*;

fn insert<T>(cells: &mut RecordCells<T>, value: T) -> TxRecordHandle {
    cells.prepare().unwrap();
    cells.insert_prepared(value)
}

#[test]
fn record_cells_reuse_for_one_hundred_capacity_turnovers() {
    let bytes = 3 * size_of::<Cell<u64>>();
    let mut cells = RecordCells::new(3, bytes, 1).unwrap();
    assert_eq!(cells.usage().bytes, 0);
    let mut stale = Vec::new();
    for turn in 0..100 {
        let handles: Vec<_> = (0..3).map(|i| insert(&mut cells, turn * 3 + i)).collect();
        assert_eq!(cells.usage().cells, 3);
        assert_eq!(cells.usage().occupied, 3);
        assert!(cells.usage().bytes <= bytes);
        for handle in &stale {
            assert!(cells.get(*handle).is_none());
            assert!(cells.remove(*handle).is_none());
        }
        for (i, handle) in handles.into_iter().enumerate() {
            assert_eq!(cells.remove(handle), Some(turn * 3 + i as u64));
            stale.push(handle);
        }
        assert_eq!(cells.usage().free, 3);
        assert_eq!(cells.iter().count(), 0);
        assert!(cells.candidate(3).is_none());
    }
    assert_eq!(cells.usage().cells, 3);
}

#[test]
fn record_cells_stale_handles_cannot_read_or_remove_a_new_occupant() {
    let mut cells = RecordCells::new(1, size_of::<Cell<u64>>(), 1).unwrap();
    let old = insert(&mut cells, 11);
    assert_eq!(cells.remove(old), Some(11));
    let current = insert(&mut cells, 22);
    assert_eq!(parts(old).unwrap().0, parts(current).unwrap().0);
    assert_ne!(parts(old).unwrap().1, parts(current).unwrap().1);
    assert!(cells.get(old).is_none());
    assert!(cells.remove(old).is_none());
    assert_eq!(cells.get(current), Some(&22));
    assert_eq!(cells.usage().occupied, 1);
    assert!(cells.get(TxRecordHandle(0)).is_none());
    assert!(cells.remove(TxRecordHandle(u64::MAX)).is_none());
}

#[test]
fn record_cells_exhausted_generations_disable_without_wrapping_or_replacement_growth() {
    let mut cells = RecordCells::new(2, 2 * size_of::<Cell<u64>>(), u32::MAX - 1).unwrap();
    let old = insert(&mut cells, 11);
    assert_eq!(cells.remove(old), Some(11));
    let final_handle = insert(&mut cells, 22);
    assert_eq!(parts(final_handle).unwrap().1, u32::MAX);
    assert_eq!(cells.remove(final_handle), Some(22));
    let before = cells.usage();
    assert_eq!((before.cells, before.disabled, before.free), (1, 1, 0));
    assert!(cells.prepare_bytes().is_err());
    assert!(cells.prepare().is_err());
    assert!(cells.next_generation_floor().is_err());
    assert_eq!(cells.usage(), before);
    assert!(cells.get(old).is_none());
    assert!(cells.get(final_handle).is_none());
}

#[test]
fn record_cells_byte_limit_and_cell_limit_preflight_without_partial_install() {
    let mut cells = RecordCells::new(10, 2 * size_of::<Cell<u64>>(), 1).unwrap();
    insert(&mut cells, 1);
    insert(&mut cells, 2);
    let before = cells.usage();
    assert!(cells.prepare_bytes().is_err());
    assert!(cells.prepare().is_err());
    assert_eq!(cells.usage(), before);
    assert_eq!(
        cells.iter().map(|(_, value)| *value).collect::<Vec<_>>(),
        vec![1, 2]
    );
    let empty = RecordCells::<u64>::new(0, usize::MAX, 1).unwrap();
    assert!(empty.prepare_bytes().is_err());
    let no_bytes = RecordCells::<u64>::new(10, size_of::<Cell<u64>>() - 1, 1).unwrap();
    assert!(no_bytes.prepare_bytes().is_err());
}

#[test]
fn record_cells_sparse_holes_and_candidate_cursors_are_bounded_by_cells() {
    let mut cells = RecordCells::new(5, 5 * size_of::<Cell<u64>>(), 1).unwrap();
    let handles: Vec<_> = (0..5).map(|i| insert(&mut cells, i)).collect();
    cells.remove(handles[1]);
    cells.remove(handles[3]);
    assert!(cells.candidate(1).unwrap().is_none());
    assert!(cells.candidate(3).unwrap().is_none());
    assert_eq!(cells.iter().count(), 3);
    let replacement = insert(&mut cells, 99);
    assert_eq!(parts(replacement).unwrap().0, 3);
    assert_eq!(cells.candidate(3).unwrap().unwrap(), (replacement, &99));
    assert!(cells.candidate(5).is_none());
    assert_eq!(cells.usage().cells, 5);
}

#[test]
fn record_cells_compaction_generation_floor_covers_all_old_cells_including_holes() {
    let mut source = RecordCells::new(2, 2 * size_of::<Cell<u64>>(), 1).unwrap();
    let old = insert(&mut source, 11);
    source.remove(old);
    let newer = insert(&mut source, 22);
    source.remove(newer);
    let floor = source.next_generation_floor().unwrap();
    assert!(floor > parts(newer).unwrap().1);
    let mut replacement = RecordCells::new(2, 2 * size_of::<Cell<u64>>(), floor).unwrap();
    let current = insert(&mut replacement, 33);
    assert!(replacement.get(old).is_none());
    assert!(replacement.remove(newer).is_none());
    assert_eq!(replacement.get(current), Some(&33));
}
