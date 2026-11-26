//! Heap edits of the offset moving epoch (`transaction-gc-offset-moving`):
//! the prepared rebind of moved survivors' mapped records.
use super::*;

#[derive(Debug)]
struct DirectMoveHeapEdit {
    handle: TxRecordHandle,
    expected: ObjectRecord,
    // Before installation: destination metadata. After installation: displaced
    // source metadata. Neither side owns or copies an object body.
    replacement: Option<ObjectRecord>,
    removed: Option<ObjectRecord>,
}

#[derive(Debug)]
pub(crate) struct PreparedDirectMoveHeap {
    edits: Vec<DirectMoveHeapEdit>,
    expected_cells: cells::Usage,
    expected_mapped: usize,
}

impl PreparedDirectMoveHeap {
    pub(in crate::runtime::transaction) fn validate(&self, heap: &ObjectHeap) -> Result<()> {
        ensure!(
            heap.records.usage() == self.expected_cells
                && heap.mapped_records == self.expected_mapped,
            "moving RAM record inventory changed after preparation"
        );
        for edit in &self.edits {
            let current = heap.record(edit.handle)?;
            ensure!(
                same_direct_mapped_record(current, &edit.expected),
                "moving RAM record cell changed after preparation"
            );
        }
        Ok(())
    }

    /// The complete plan was validated under continuous exclusive admission.
    /// Every affected cell is mapped: removal needs neither arena release nor
    /// any body/source read. All displaced Arcs remain owned by this plan.
    pub(in crate::runtime::transaction) unsafe fn apply(&mut self, heap: &mut ObjectHeap) {
        for edit in &mut self.edits {
            if let Some(replacement) = &mut edit.replacement {
                core::mem::swap(
                    heap.records
                        .get_mut(edit.handle)
                        .expect("prepared mapped record cell"),
                    replacement,
                );
            } else {
                edit.removed = Some(
                    heap.records
                        .remove(edit.handle)
                        .expect("prepared obsolete mapped record cell"),
                );
                heap.mapped_records -= 1;
            }
        }
    }
}

fn same_direct_mapped_record(a: &ObjectRecord, b: &ObjectRecord) -> bool {
    if a.header != b.header || a.array_length != b.array_length {
        return false;
    }
    match (&a.storage, &b.storage) {
        (
            ObjectRecordStorage::PersistentMapped {
                source: a,
                data_record_offset: ao,
                record_len: al,
                location: ap,
            },
            ObjectRecordStorage::PersistentMapped {
                source: b,
                data_record_offset: bo,
                record_len: bl,
                location: bp,
            },
        ) => {
            Arc::ptr_eq(a, b)
                && ao == bo
                && al == bl
                && ap.data_block == bp.data_block
                && ap.data_offset == bp.data_offset
                && ap.record_len == bp.record_len
        }
        _ => false,
    }
}

impl ObjectHeap {
    pub(in crate::runtime::transaction) fn prepare_direct_move_heap(
        &self,
        mappings: &[super::super::direct_move_install::DirectMoveMapping],
        resident: &BTreeMap<super::super::persist::GcObjectRecordRef, TxRecordHandle>,
        current: &alloc::collections::BTreeSet<TxRecordHandle>,
    ) -> Result<PreparedDirectMoveHeap> {
        let obsolete = self
            .records
            .iter()
            .filter(|(handle, record)| {
                !current.contains(handle)
                    && matches!(
                        &record.storage,
                        ObjectRecordStorage::PersistentMapped { .. }
                    )
            })
            .count();
        let capacity = resident
            .len()
            .checked_add(obsolete)
            .context("moving RAM record edit count overflow")?;
        let mut edits = Vec::new();
        edits.try_reserve_exact(capacity)?;
        for mapping in mappings {
            // The producer proof authenticated incarnation/generation and the
            // full exact graph transformation. Recheck both mapped records now
            // while that preparation is still held, and stage ONLY metadata.
            let old = Self::prepare_direct_mapped_record(
                mapping.expected,
                mapping.kind,
                &mapping.expected_source,
            )?;
            let new = Self::prepare_direct_mapped_record(
                mapping.replacement,
                mapping.kind,
                &mapping.replacement_source,
            )?;
            ensure!(
                old.header == new.header && old.array_length == new.array_length,
                "moving RAM replacement changes application header or array shape"
            );
            if let Some(&handle) = resident.get(&mapping.expected) {
                let expected = self.record(handle)?;
                ensure!(
                    expected.header == old.header
                        && expected.array_length == old.array_length
                        && self.record_matches_mapped_source(handle, &mapping.expected_source)?,
                    "moving RAM current record differs from the verified source"
                );
                edits.push(DirectMoveHeapEdit {
                    handle,
                    expected: expected.clone(),
                    replacement: Some(new),
                    removed: None,
                });
            }
        }
        // The first supported admission has fully rebased MVCC and no active
        // historical reader. Remove every non-current mapped cell, including
        // old versions unrelated to a moved current cell. Otherwise a later
        // obsolete-record walk could read already retired physical sources.
        for (handle, record) in self.records.iter() {
            if !current.contains(&handle)
                && matches!(
                    &record.storage,
                    ObjectRecordStorage::PersistentMapped { .. }
                )
            {
                edits.push(DirectMoveHeapEdit {
                    handle,
                    expected: record.clone(),
                    replacement: None,
                    removed: None,
                });
            }
        }
        Ok(PreparedDirectMoveHeap {
            edits,
            expected_cells: self.records.usage(),
            expected_mapped: self.mapped_records,
        })
    }

    /// Strict direct-record admission for the moving metadata plan. This is
    /// separate from the object-table format's mapped reader; there is no
    /// fallback which treats an old logical-ID slot as a physical reference.
    fn prepare_direct_mapped_record(
        reference: super::super::persist::GcObjectRecordRef,
        kind: ObjectKind,
        source: &super::super::PersistentObjectRecordSource,
    ) -> Result<ObjectRecord> {
        use super::super::persist::direct_address::{
            DIRECT_OBJECT_VALUE_ABI_TAG_REF, decode_direct_root_slot,
        };
        reference.validate()?;
        let mut admitted = None;
        source.mapped_source.with_mapped_slice(
            usize::try_from(source.location.data_record_offset)?,
            usize::try_from(reference.len)?,
            &mut |bytes| {
                ensure!(
                    admitted.is_none() && bytes.len() == reference.len as usize,
                    "invalid moving RAM mapping callback"
                );
                ensure!(
                    super::super::persist::gc_record_checksum(bytes) == reference.checksum,
                    "moving RAM source checksum differs from verified record"
                );
                let outer =
                    TxDataRecordHeader::from_bytes(&bytes[..size_of::<TxDataRecordHeader>()])?;
                let domain = match kind {
                    ObjectKind::Struct => crate::runtime::vm::PackedGranuleDomain::TStruct,
                    ObjectKind::Array => crate::runtime::vm::PackedGranuleDomain::TArray,
                    _ => bail!("moving RAM source is not a struct or array"),
                };
                ensure!(
                    outer.logical_id
                        == crate::runtime::vm::pack_object_granule_id(domain, reference.object)?
                        && outer.version == reference.version
                        && outer.kind == domain as u16
                        && outer.type_info == reference.layout
                        && outer.role == TX_DATA_RECORD_ROLE_OBJECT_PUBLICATION,
                    "moving RAM source data header differs from verified identity"
                );
                let inner =
                    TxObjectHeader::read_from_prefix(&bytes[size_of::<TxDataRecordHeader>()..])?;
                ensure!(
                    super::super::persist::gc_object_immutable_len(outer, inner)? == bytes.len(),
                    "moving RAM source immutable bundle length mismatch"
                );
                super::super::persist::direct_chain_format::metadata(bytes)?;
                let object_end = size_of::<TxDataRecordHeader>()
                    .checked_add(outer.payload_len as usize)
                    .context("moving RAM application frame overflow")?;
                let body = &bytes[size_of::<TxDataRecordHeader>()..object_end];
                let (header, array_length) = decode_record_metadata(body)?;
                ensure!(
                    header.object_id == reference.object
                        && header.version == reference.version
                        && header.kind == kind as u16
                        && header.type_layout_id == reference.layout
                        && header.record_len == source.location.record_len
                        && header.flags & super::super::direct_address::DIRECT_OBJECT_RECORD_FLAG != 0,
                    "moving RAM source object header differs from verified identity"
                );
                for slot in
                    body[payload_offset(array_length)..].chunks_exact(OBJECT_VALUE_RECORD_LEN)
                {
                    let tag = u32::from_le_bytes(slot[..4].try_into().unwrap());
                    if tag == DIRECT_OBJECT_VALUE_ABI_TAG_REF {
                        decode_direct_root_slot(&slot[4..])?;
                    } else {
                        ensure!(
                            tag != super::super::object_value::OBJECT_VALUE_ABI_TAG_REF,
                            "logical object-ID reference in moving direct record"
                        );
                        decode_object_value(slot)?;
                    }
                }
                admitted = Some(ObjectRecord {
                    header,
                    array_length,
                    storage: ObjectRecordStorage::PersistentMapped {
                        source: source.mapped_source.clone(),
                        data_record_offset: usize::try_from(source.location.data_record_offset)?,
                        record_len: source.location.record_len,
                        location: ObjectRecordLocation {
                            chunk_start_block: reference.chunk,
                            chunk_blocks: 0,
                            data_block: reference.block,
                            data_offset: reference.offset,
                            record_len: source.location.record_len,
                        },
                    },
                });
                Ok(())
            },
        )?;
        admitted.context("moving RAM mapping callback did not provide the record")
    }
}
