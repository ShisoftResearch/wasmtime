use crate::prelude::*;
use crate::runtime::transaction::{ObjectId, ObjectKind};
use crate::runtime::vm::block_region::MappedRegionSource;
use alloc::sync::Arc;
use core::fmt;
use wasmtime_environ::VMSharedTypeIndex;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PersistentObjectRecordLocation {
    pub(crate) data_block: u32,
    pub(crate) data_offset: u32,
    pub(crate) data_record_offset: u64,
    pub(crate) record_len: u64,
}

#[derive(Clone)]
pub(crate) struct PersistentObjectRecordSource {
    pub(crate) mapped_source: Arc<dyn MappedRegionSource>,
    pub(crate) location: PersistentObjectRecordLocation,
}

impl fmt::Debug for PersistentObjectRecordSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PersistentObjectRecordSource")
            .field("location", &self.location)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PersistentObjectDirectoryEntry {
    pub(crate) object_id: ObjectId,
    pub(crate) kind: ObjectKind,
    pub(crate) directory_version: u64,
    pub(crate) record_version: u32,
    pub(crate) type_layout_id: u32,
    pub(crate) runtime_type_index: Option<VMSharedTypeIndex>,
    pub(crate) record_source: Option<PersistentObjectRecordSource>,
}

impl PersistentObjectDirectoryEntry {
    pub(crate) fn ensure_matches_object(self, object_id: ObjectId) -> Result<Self> {
        ensure!(
            self.object_id == object_id,
            "persistent object directory entry object id mismatch"
        );
        Ok(self)
    }
}

/// Owned object metadata, independent of ObjectTable slot residency. Obtaining
/// this descriptor never grants a backing lease or permission to read bytes.
/// `source == None` denotes an existing resident/compatibility record, not an
/// absent object. Scalable backing acquisition must require an addressed source
/// or an already admitted active record; it must not infer absence here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PersistentObjectMetadata {
    pub(crate) object_id: ObjectId,
    pub(crate) kind: ObjectKind,
    pub(crate) directory_version: u64,
    pub(crate) record_version: u32,
    pub(crate) type_layout_id: u32,
    pub(crate) runtime_type_index: Option<VMSharedTypeIndex>,
    pub(crate) source: Option<super::persist::DirectorySourceRef>,
}

impl PersistentObjectMetadata {
    pub(crate) fn from_resident(entry: &PersistentObjectDirectoryEntry) -> Self {
        Self {
            object_id: entry.object_id,
            kind: entry.kind,
            directory_version: entry.directory_version,
            record_version: entry.record_version,
            type_layout_id: entry.type_layout_id,
            runtime_type_index: entry.runtime_type_index,
            source: None,
        }
    }

    pub(crate) fn from_source(
        directory_version: u64,
        source: super::persist::DirectorySourceRef,
    ) -> Result<Self> {
        source.validate()?;
        Ok(Self {
            object_id: ObjectId {
                object_index: source.object,
            },
            kind: match source.kind {
                6 => ObjectKind::Struct,
                7 => ObjectKind::Array,
                _ => bail!("invalid persistent metadata object domain"),
            },
            directory_version,
            record_version: source.version,
            type_layout_id: source.layout,
            runtime_type_index: None,
            source: Some(source),
        })
    }

    pub(crate) fn ensure_matches_object(self, object: ObjectId) -> Result<Self> {
        ensure!(
            self.object_id == object,
            "persistent metadata object id mismatch"
        );
        Ok(self)
    }
}
