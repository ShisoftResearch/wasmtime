//! Cold selection of an installed current object record for bounded table reads.
use super::*;
use crate::runtime::vm::block_region::ImmutableMappedRange;

#[derive(Debug)]
pub(crate) struct TableBorrowedRecord {
    pub(crate) header: TxObjectHeader,
    pub(crate) array_length: Option<u32>,
    range: ImmutableMappedRange,
}

pub(super) fn borrow_current_record(
    heap: &ObjectHeap,
    handle: TxRecordHandle,
) -> Result<Option<TableBorrowedRecord>> {
    let record = heap.record(handle)?;
    let ObjectRecordStorage::PersistentMapped {
        source,
        data_record_offset,
        record_len,
        ..
    } = &record.storage
    else {
        return Ok(None);
    };
    ensure!(
        *record_len == record.header.record_len,
        "installed mapped object record extent changed"
    );
    let start = payload_offset(record.array_length);
    let len = usize::try_from(*record_len)?
        .checked_sub(start)
        .context("installed object payload extent underflow")?;
    if len == 0 {
        return Ok(None);
    }
    project_object_record(record.header, record.array_length, ObjectRead::Payload)?;
    let absolute = data_record_offset
        .checked_add(size_of::<TxDataRecordHeader>())
        .and_then(|n| n.checked_add(start))
        .context("installed object payload offset overflow")?;
    let Some(range) = source.pin_immutable_range(absolute, len)? else {
        return Ok(None);
    };
    let (backing, local) = source
        .storage_coordination_key_for_range(absolute, len)?
        .context("installed object source lacks authenticated range identity")?;
    ensure!(
        range.backing_key() == &backing && range.source_offset() == local && range.len() == len,
        "installed object pin changed backing or extent"
    );
    Ok(Some(TableBorrowedRecord {
        header: record.header,
        array_length: record.array_length,
        range,
    }))
}

impl TableBorrowedRecord {
    pub(crate) fn backing_key(&self) -> &crate::runtime::vm::block_region::StorageCoordinationKey {
        self.range.backing_key()
    }

    /// Caller retains actual User admission, current-record identity and a
    /// committed immutable installed-record certificate for the whole decode.
    pub(crate) unsafe fn read(&self, request: ObjectRead) -> Result<ObjectReadResult> {
        crate::runtime::transaction::read_cost_event!(TableDecode);
        let projection = project_object_record(self.header, self.array_length, request)?;
        match projection {
            ObjectRecordProjection::Value { offset } => {
                let relative = offset
                    .checked_sub(payload_offset(self.array_length))
                    .context("table field precedes pinned payload")?;
                // SAFETY: forwarded from caller; only the exact value bytes are borrowed.
                unsafe {
                    self.range
                        .with_range(relative, OBJECT_VALUE_RECORD_LEN, |bytes| {
                            Ok(ObjectReadResult::Value(decode_object_value(bytes)?))
                        })
                }
            }
            ObjectRecordProjection::ArrayLen { length, .. } => Ok(ObjectReadResult::Len(length)),
            ObjectRecordProjection::Payload { .. } => {
                bail!("full payload requires the owned object read path")
            }
        }
    }
}
