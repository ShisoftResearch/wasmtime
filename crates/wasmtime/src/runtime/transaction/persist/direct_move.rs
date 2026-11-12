//! Moving-offset authority. Decoded descriptors are data, never publication
//! authority. Only complete producer comparison and selected main-seal recovery
//! construct the opaque capabilities below. No ordinary object/root LP is made.
use super::gc_control::{ControlBatchId, ControlScope};
use super::*;
use crate::runtime::transaction::direct_address::PersistentDirectRef;
use crate::runtime::transaction::region_runtime::{
    PersistentGcRegionPermit, TransactionRegionRuntime,
};
use crate::runtime::transaction::{
    PersistentRootKey, persistent_root_key_from_logical_id, persistent_root_logical_id,
};
use crate::runtime::vm::block_region::{BLOCK_SIZE, PreparationExclusion, ValidatedControlBundle};

mod source_authority;
pub(crate) use source_authority::DirectMoveSourceAuthority;
#[cfg(test)]
mod source_authority_tests;

pub(crate) const MOVE_CURRENT: u32 = 1;
pub(crate) const MOVE_RETAINED_E: u32 = 2;

/// GCMV0003 certifies quiescent identity normalization, not an exact physical
/// version-edge relocation. Roles distinguish live anchors from frozen E nodes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectMoveRecord {
    pub(crate) epoch: u64,
    pub(crate) kind: u32,
    pub(crate) roles: u32,
    pub(crate) authority: DirectMoveSourceAuthority,
    pub(crate) expected: GcObjectRecordRef,
    pub(crate) replacement: GcObjectRecordRef,
    pub(crate) semantic_digest: [u8; 32],
}
impl DirectMoveRecord {
    pub(crate) const ORDINARY_ENCODED_LEN: usize = 288;
    pub(crate) const SELECTED_MEMBER_ENCODED_LEN: usize = 332;
    /// Maximum for bounded decoding; the authority tag selects an exact size.
    pub(crate) const ENCODED_LEN: usize = Self::SELECTED_MEMBER_ENCODED_LEN;

    pub(crate) fn encoded_len(&self) -> usize {
        match self.authority {
            DirectMoveSourceAuthority::Ordinary(_) => Self::ORDINARY_ENCODED_LEN,
            DirectMoveSourceAuthority::SelectedCommittedMember { .. } => {
                Self::SELECTED_MEMBER_ENCODED_LEN
            }
        }
    }
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.epoch > 0
                && matches!(self.kind, 6 | 7)
                && self.roles != 0
                && self.roles & !(MOVE_CURRENT | MOVE_RETAINED_E) == 0,
            "invalid moving record epoch/kind/roles"
        );
        self.expected.validate()?;
        self.replacement.validate()?;
        let a = self.expected;
        let b = self.replacement;
        ensure!(
            a != b
                && a.region == 0
                && b.region == 0
                && a.incarnation_high == b.incarnation_high
                && a.incarnation_low == b.incarnation_low
                && a.object == b.object
                && a.version == b.version
                && a.layout == b.layout
                && a.len == b.len,
            "moving record changes logical identity or shape"
        );
        self.authority.validate(a, self.roles)?;
        ensure!(
            direct_raw(a)? != direct_raw(b)?,
            "moving record does not change physical reference"
        );
        Ok(())
    }
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut b = Vec::with_capacity(self.encoded_len());
        b.extend_from_slice(b"GCMV0003");
        put32(&mut b, self.kind);
        put32(&mut b, self.roles);
        put64(&mut b, self.epoch);
        self.authority.encode(&mut b)?;
        b.extend_from_slice(&self.expected.encode());
        b.extend_from_slice(&self.replacement.encode());
        b.extend_from_slice(&self.semantic_digest);
        debug_assert_eq!(b.len(), self.encoded_len());
        Ok(b)
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            matches!(
                bytes.len(),
                Self::ORDINARY_ENCODED_LEN | Self::SELECTED_MEMBER_ENCODED_LEN
            ),
            "invalid moving record length"
        );
        let mut r = Wire::new(bytes);
        ensure!(r.take(8)? == b"GCMV0003", "unknown moving record format");
        let kind = r.u32()?;
        let roles = r.u32()?;
        let epoch = r.u64()?;
        let authority = DirectMoveSourceAuthority::decode(&mut r, bytes.len())?;
        let value = Self {
            epoch,
            kind,
            roles,
            authority,
            expected: GcObjectRecordRef::decode(r.take(64)?)?,
            replacement: GcObjectRecordRef::decode(r.take(64)?)?,
            semantic_digest: r.take(32)?.try_into().unwrap(),
        };
        r.end()?;
        value.validate()?;
        Ok(value)
    }
}

/// Exact durable root slots, including null/i31 and their order. Cached IDs do
/// not supply physical addresses. Root descriptors live only inside the seal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DirectMoveRoot {
    pub(crate) key: PersistentRootKey,
    pub(crate) version: u32,
    pub(crate) slots: Vec<[u8; 16]>,
}
impl DirectMoveRoot {
    pub(crate) fn validate(&self) -> Result<()> {
        persistent_root_logical_id(self.key)?;
        ensure!(
            !matches!(self.key, PersistentRootKey::Recovered),
            "moving root must have a key"
        );
        if matches!(self.key, PersistentRootKey::Global { .. }) {
            ensure!(
                self.slots.len() == 1,
                "moving global requires one physical slot"
            );
        }
        for slot in &self.slots {
            direct_address::decode_direct_root_slot(slot)?;
        }
        Ok(())
    }
    pub(crate) fn object_ids(&self) -> Result<Vec<u64>> {
        let mut ids = Vec::new();
        for slot in &self.slots {
            if let direct_address::DirectObjectValue::Reference {
                identity: Some(id), ..
            } = direct_address::decode_direct_root_slot(slot)?
            {
                ids.push(id.object_index);
            }
        }
        Ok(ids)
    }
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut b = Vec::new();
        b.extend_from_slice(b"GCPR0001");
        put64(&mut b, persistent_root_logical_id(self.key)?);
        put32(&mut b, self.version);
        put32(&mut b, u32::try_from(self.slots.len())?);
        for slot in &self.slots {
            b.extend_from_slice(slot);
        }
        Ok(b)
    }
    pub(crate) fn decode(b: &[u8]) -> Result<Self> {
        let mut r = Wire::new(b);
        ensure!(r.take(8)? == b"GCPR0001", "unknown physical root format");
        let key =
            persistent_root_key_from_logical_id(r.u64()?)?.context("invalid physical root key")?;
        let version = r.u32()?;
        let n = r.u32()? as usize;
        ensure!(
            n.checked_mul(16) == Some(r.remaining()),
            "physical root slot framing mismatch"
        );
        let slots = (0..n)
            .map(|_| Ok(r.take(16)?.try_into().unwrap()))
            .collect::<Result<Vec<_>>>()?;
        r.end()?;
        let value = Self {
            key,
            version,
            slots,
        };
        value.validate()?;
        Ok(value)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectMoveEpoch {
    pub(crate) epoch: u64,
    pub(crate) predecessor: ControlBatchId,
    pub(crate) records: u64,
    pub(crate) roots: u64,
    /// True only when this seal itself installs a new normalized topology;
    /// false carries unchanged earlier normalized facts through nonmoving C.
    pub(crate) normalized: bool,
}
impl DirectMoveEpoch {
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        ensure!(
            self.epoch > 0
                && self.predecessor.serial > 0
                && self.predecessor.nonce > 0
                && self.predecessor.scope.region == 0,
            "invalid moving epoch identity"
        );
        let mut b = Vec::new();
        b.extend_from_slice(b"GCME0002");
        put64(&mut b, self.epoch);
        put64(&mut b, self.predecessor.scope.incarnation_high);
        put64(&mut b, self.predecessor.scope.incarnation_low);
        put32(&mut b, self.predecessor.scope.region);
        put64(&mut b, self.predecessor.serial);
        put64(&mut b, self.predecessor.nonce);
        put64(&mut b, self.records);
        put64(&mut b, self.roots);
        put32(&mut b, u32::from(self.normalized));
        Ok(b)
    }
    pub(crate) fn decode(b: &[u8]) -> Result<Self> {
        let mut r = Wire::new(b);
        ensure!(r.take(8)? == b"GCME0002", "unknown moving epoch format");
        let epoch = r.u64()?;
        let scope = ControlScope {
            incarnation_high: r.u64()?,
            incarnation_low: r.u64()?,
            region: r.u32()?,
        };
        let value = Self {
            epoch,
            predecessor: ControlBatchId {
                scope,
                serial: r.u64()?,
                nonce: r.u64()?,
            },
            records: r.u64()?,
            roots: r.u64()?,
            normalized: match r.u32()? {
                0 => false,
                1 => true,
                _ => bail!("invalid normalization epoch mode"),
            },
        };
        r.end()?;
        value.encode()?;
        Ok(value)
    }
}

pub(crate) fn direct_raw(r: GcObjectRecordRef) -> Result<u64> {
    ensure!(
        r.region == 0 && r.offset < BLOCK_SIZE as u32,
        "moving reference must be region-local"
    );
    Ok(PersistentDirectRef::new(
        u64::from(r.block) * BLOCK_SIZE as u64 + u64::from(r.offset),
        r.generation,
    )?
    .as_raw())
}
fn put32(b: &mut Vec<u8>, n: u32) {
    b.extend_from_slice(&n.to_le_bytes());
}
fn put64(b: &mut Vec<u8>, n: u64) {
    b.extend_from_slice(&n.to_le_bytes());
}
struct Wire<'a> {
    b: &'a [u8],
    at: usize,
}
impl<'a> Wire<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, at: 0 }
    }
    fn remaining(&self) -> usize {
        self.b.len() - self.at
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(n <= self.remaining(), "truncated moving frame");
        let v = &self.b[self.at..self.at + n];
        self.at += n;
        Ok(v)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn end(&self) -> Result<()> {
        ensure!(self.remaining() == 0, "trailing moving bytes");
        Ok(())
    }
}

/// The native batch drops before its capture exclusion. Source/allocator aliases
/// stay excluded across serialization; no application binding is fabricated.
#[derive(Debug)]
pub(crate) struct MovingRecordBatch {
    native: direct_append::DirectRecordBatch,
    preparation: PreparationExclusion,
    runtime: TransactionRegionRuntime,
}
impl MovingRecordBatch {
    pub(crate) fn pointers(&self) -> &[DurableDataRecordPointer] {
        self.native.pointers()
    }
}
#[derive(Debug)]
pub(crate) struct MovingDataReady {
    pub(crate) preparation: PreparationExclusion,
    pub(crate) runtime: TransactionRegionRuntime,
    pub(crate) pointers: Vec<DurableDataRecordPointer>,
}
impl TxDurableLog {
    pub(crate) fn prepare_direct_move_records(
        &mut self,
        runtime: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
        lengths: &[usize],
    ) -> Result<MovingRecordBatch> {
        runtime.validate_capture_admission(permit)?;
        ensure!(
            self.storage.publication_bootstrap_regions()?.len() == 1,
            "moving GC requires one native region"
        );
        let session = runtime.begin_direct_normalization_capture(permit)?;
        let preparation = self.begin_control_preparation(permit, session)?;
        let native = self
            .storage
            .prepare_gc_direct_records(&preparation, lengths)?;
        Ok(MovingRecordBatch {
            native,
            preparation,
            runtime: runtime.clone(),
        })
    }
    pub(crate) fn write_direct_move_records(
        &mut self,
        permit: &PersistentGcRegionPermit,
        batch: MovingRecordBatch,
        records: &[Vec<u8>],
    ) -> Result<MovingDataReady> {
        batch.runtime.validate_capture_admission(permit)?;
        batch.preparation.validate()?;
        let pointers = self.storage.write_direct_records(batch.native, records)?;
        // Native sequential writer fenced all payload/tail metadata. No LP has
        // been emitted; exclusion now transfers to the complete control plan.
        batch.preparation.validate()?;
        Ok(MovingDataReady {
            preparation: batch.preparation,
            runtime: batch.runtime,
            pointers,
        })
    }
}

/// Full native readback plus selected source provenance, not a decoded frame.
#[derive(Debug)]
pub(crate) struct PreparedMovingEpoch {
    mapped: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    records: Vec<DirectMoveRecord>,
    roots: Vec<DirectMoveRoot>,
    predecessor: ControlBatchId,
    epoch: u64,
    trace: Option<super::direct_trace_rebind::PreparedDirectTraceRebind>,
}
impl PreparedMovingEpoch {
    fn validate(
        reader: &GcPageReader,
        selected: &ValidatedControlBundle,
        runtime: &TransactionRegionRuntime,
        records: Vec<DirectMoveRecord>,
        roots: Vec<DirectMoveRoot>,
        epoch: u64,
    ) -> Result<Self> {
        ensure!(
            reader.region_count()? == 1 && epoch > 0,
            "moving epoch requires one region and nonzero epoch"
        );
        let mut old = Vec::new();
        let mut new = Vec::new();
        let mut map = BTreeMap::new();
        let mut keys = BTreeSet::new();
        let mut context = reader.capture_copy_context()?;
        let mut current_sources = BTreeMap::new();
        let mut after = None;
        while let Some((id, entry)) = runtime.next_persistent_directory_candidate(after)? {
            let entry = entry.context("normalization current directory entry disappeared")?;
            current_sources.insert(id.object_index, entry);
            after = Some(id);
        }
        let current_count = records
            .iter()
            .filter(|r| r.roles & MOVE_CURRENT != 0)
            .count();
        ensure!(
            current_count == current_sources.len(),
            "normalization omits current directory membership"
        );
        for record in &records {
            record.validate()?;
            ensure!(
                record.epoch == epoch
                    && keys.insert((record.expected.object, record.expected.version)),
                "duplicate or wrong-epoch moving record"
            );
            match record.authority {
                DirectMoveSourceAuthority::Ordinary(origin) => {
                    let ordinary = selected
                        .copies()
                        .find(|w| w.certificate().replacement == record.expected);
                    let moved = selected
                        .moves()
                        .find(|w| w.record().replacement == record.expected);
                    let existing = ordinary
                        .map(|w| (w.certificate().origin, w.certificate().kind))
                        .or_else(|| {
                            moved.and_then(|w| {
                                w.record()
                                    .authority
                                    .ordinary()
                                    .map(|o| (o, w.record().kind))
                            })
                        });
                    if let Some(existing) = existing {
                        ensure!(
                            existing == (origin, record.kind),
                            "moving source conflicts with selected authority"
                        );
                    } else {
                        ensure!(
                            context.prepare_source(record.expected, record.kind)?.origin == origin,
                            "moving source lacks authenticated ordinary authority"
                        );
                    }
                }
                DirectMoveSourceAuthority::SelectedCommittedMember { .. } => {
                    // The source bytes are read and rebound below under the
                    // same selected predecessor and continuously held pins.
                }
            }
            if record.roles & MOVE_CURRENT != 0 {
                let entry = current_sources
                    .remove(&record.expected.object)
                    .context("moving current role lacks directory membership")?;
                let source = entry
                    .record_source
                    .context("moving current role lacks physical source")?;
                ensure!(
                    entry.record_version == record.expected.version
                        && entry.type_layout_id == record.expected.layout,
                    "moving current role selects another version or layout"
                );
                let current_offset = usize::try_from(source.location.data_record_offset)?;
                let expected_offset =
                    record.expected.block as usize * BLOCK_SIZE + record.expected.offset as usize;
                let native = reader.with_region_view(0, |view| {
                    view.mapped_region_source()
                        .context("native moving source missing")
                })?;
                ensure!(
                    source.mapped_source.storage_coordination_key_for_range(
                        current_offset,
                        record.expected.len as usize
                    )? == native.storage_coordination_key_for_range(
                        expected_offset,
                        record.expected.len as usize
                    )?,
                    "moving current role selects another physical source"
                );
            }
            reader.with_region_view(0, |view| {
                let incarnation = view.storage_incarnation()?;
                old.push(direct_move_graph::DirectMoveGraphSource {
                    reference: record.expected,
                    record: read_gc_object_ref_in_view(view, incarnation, record.expected, false)?,
                });
                if matches!(
                    record.authority,
                    DirectMoveSourceAuthority::SelectedCommittedMember { .. }
                ) {
                    record.authority.validate_fresh(
                        selected,
                        record.expected,
                        record.kind,
                        &old.last().unwrap().record,
                    )?;
                }
                ensure!(
                    crate::runtime::vm::TxDataRecordHeader::from_bytes(
                        &old.last().unwrap().record[..24]
                    )?
                    .kind as u32
                        == record.kind,
                    "moving source/native kind mismatch"
                );
                new.push(direct_move_graph::DirectMoveGraphSource {
                    reference: record.replacement,
                    record: read_gc_object_ref_in_view(
                        view,
                        incarnation,
                        record.replacement,
                        false,
                    )?,
                });
                Ok(())
            })?;
            ensure!(
                map.insert(
                    direct_raw(record.expected)?,
                    direct_raw(record.replacement)?
                )
                .is_none(),
                "duplicate moving source address"
            );
        }
        let scope = GcCopyScope {
            incarnation_high: selected.id().scope.incarnation_high,
            incarnation_low: selected.id().scope.incarnation_low,
            region: 0,
        };
        let bytes = reader.with_region_view(0, |v| Ok(v.bytes_len() as u64))?;
        let roles = records.iter().map(|r| r.roles).collect::<Vec<_>>();
        let digests =
            direct_move_graph::validate_normalization(scope, bytes, &old, &new, &roles, &map)?;
        for (r, digest) in records.iter().zip(digests) {
            ensure!(
                r.semantic_digest == digest,
                "moving semantic digest mismatch"
            );
        }
        let old_roots = selected.read_physical_roots(reader)?;
        ensure!(
            old_roots.len() == roots.len(),
            "moving closure omits a physical root"
        );
        for (old, root) in old_roots.iter().zip(&roots) {
            root.validate()?;
            ensure!(
                old.key == root.key
                    && old.version == root.version
                    && old.slots.len() == root.slots.len(),
                "moving root changes identity/version/shape"
            );
            for (before, after) in old.slots.iter().zip(&root.slots) {
                let raw = u64::from_le_bytes(before[..8].try_into().unwrap());
                let mut expected = *before;
                if matches!(
                    crate::runtime::transaction::direct_address::DirectRef::decode_durable(raw)?,
                    crate::runtime::transaction::direct_address::DirectRef::Persistent(_)
                ) {
                    let object = u64::from_le_bytes(before[8..].try_into().unwrap())
                        .checked_sub(1)
                        .context("moving root lacks cached identity")?;
                    let target = records
                        .iter()
                        .find(|r| r.roles & MOVE_CURRENT != 0 && r.replacement.object == object)
                        .context("moving root lacks selected current target")?;
                    expected[..8].copy_from_slice(&direct_raw(target.replacement)?.to_le_bytes());
                }
                ensure!(
                    &expected == after,
                    "moving root changes identity/leaf or has wrong relocated address"
                );
            }
        }
        let mapped = reader.with_region_view(0, |v| {
            v.mapped_region_source()
                .context("moving proof needs native mapping")
        })?;
        Ok(Self {
            mapped,
            records,
            roots,
            predecessor: selected.id(),
            epoch,
            trace: None,
        })
    }
    pub(crate) fn trace(&self) -> Option<&super::direct_trace_rebind::PreparedDirectTraceRebind> {
        self.trace.as_ref()
    }
    pub(crate) fn mapped_source(
        &self,
    ) -> Arc<dyn crate::runtime::vm::block_region::MappedRegionSource> {
        self.mapped.clone()
    }
    pub(crate) fn records(&self) -> &[DirectMoveRecord] {
        &self.records
    }
    pub(crate) fn roots(&self) -> &[DirectMoveRoot] {
        &self.roots
    }
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }
    pub(crate) fn predecessor(&self) -> ControlBatchId {
        self.predecessor
    }
}
impl MovingDataReady {
    pub(crate) fn validate_trace_epoch(
        &self,
        log: &TxDurableLog,
        records: Vec<DirectMoveRecord>,
        roots: Vec<DirectMoveRoot>,
        epoch: u64,
        retained: &crate::runtime::transaction::retained_view::RetainedGraphView,
        request: super::direct_trace_rebind::TraceMoveRequest,
    ) -> Result<PreparedMovingEpoch> {
        let mut proof = self.validate_epoch(log, records, roots, epoch)?;
        let reader = log.gc_page_reader()?;
        let mut sources = Vec::new();
        reader.with_region_view(0, |view| {
            for record in proof
                .records
                .iter()
                .filter(|r| r.roles & MOVE_RETAINED_E != 0)
            {
                sources.push(direct_move_graph::DirectMoveGraphSource {
                    reference: record.expected,
                    record: read_gc_object_ref_in_view(
                        view,
                        view.storage_incarnation()?,
                        record.expected,
                        false,
                    )?,
                });
            }
            Ok(())
        })?;
        retained.validate_direct_move_sources(&sources)?;
        let cut = crate::runtime::vm::retained::RetainedObjectCut::decode(&request.original_cut)?;
        ensure!(
            log.with_recovered_region_snapshot(
                &mut |recovered, _| cut.validate(recovered, &reader)
            )?,
            "trace original cut has no recovered authority"
        );
        let selected = ValidatedControlBundle::read_selected(&reader, 0)?
            .context("trace source has no selected authority")?;
        proof.trace = Some(
            super::direct_trace_rebind::PreparedDirectTraceRebind::prepare(
                &reader,
                &selected,
                request,
                &proof.records,
            )?,
        );
        self.preparation.validate()?;
        Ok(proof)
    }
    pub(crate) fn revalidate_epoch(
        &self,
        log: &TxDurableLog,
        proof: PreparedMovingEpoch,
    ) -> Result<PreparedMovingEpoch> {
        let mut checked =
            self.validate_epoch(log, proof.records.clone(), proof.roots.clone(), proof.epoch)?;
        if let Some(trace) = proof.trace {
            let reader = log.gc_page_reader()?;
            let selected = ValidatedControlBundle::read_selected(&reader, 0)?
                .context("trace revalidation lost selected authority")?;
            trace.payload().validate_checkpoint(&reader, &selected)?;
            checked.trace = Some(trace);
        }
        self.preparation.validate()?;
        Ok(checked)
    }

    pub(crate) fn validate_epoch(
        &self,
        log: &TxDurableLog,
        records: Vec<DirectMoveRecord>,
        roots: Vec<DirectMoveRoot>,
        epoch: u64,
    ) -> Result<PreparedMovingEpoch> {
        self.preparation.validate()?;
        let reader = log.gc_page_reader()?;
        let selected = ValidatedControlBundle::read_selected(&reader, 0)?
            .context("moving epoch requires completed control capture")?;
        let proof = PreparedMovingEpoch::validate(
            &reader,
            &selected,
            &self.runtime,
            records,
            roots,
            epoch,
        )?;
        ensure!(
            self.pointers.len() == proof.records.len(),
            "moving proof/reservation count mismatch"
        );
        for (at, record) in self.pointers.iter().zip(&proof.records) {
            let r = record.replacement;
            ensure!(
                at.durable_region_index == r.region
                    && at.chunk_start_block == r.chunk
                    && at.data_block == r.block
                    && at.data_offset == r.offset
                    && at.data_block_generation == r.generation,
                "moving proof is not the reserved batch"
            );
        }
        self.preparation.validate()?;
        Ok(proof)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record() -> DirectMoveRecord {
        let a = GcObjectRecordRef {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: 4,
            block: 4,
            generation: 1,
            offset: 28,
            len: 76,
            object: 17,
            version: 9,
            layout: 3,
            checksum: 77,
        };
        DirectMoveRecord {
            epoch: 2,
            kind: 6,
            roles: MOVE_CURRENT,
            authority: DirectMoveSourceAuthority::Ordinary(GcPublicationOrigin {
                stream: 0x2000_0000,
                txid: 1,
                final_log_block: 3,
                final_log_generation: 1,
                final_log_sequence: 0,
                final_log_entry: 0,
                publication_ordinal: 1,
                initial: a,
            }),
            expected: a,
            replacement: GcObjectRecordRef {
                chunk: 8,
                block: 8,
                checksum: 99,
                ..a
            },
            semantic_digest: [31; 32],
        }
    }
    #[test]
    fn direct_move_wire_distinct_crc_and_complete_framing() -> Result<()> {
        let record = record();
        let bytes = record.encode()?;
        assert_eq!(DirectMoveRecord::decode(&bytes)?, record);
        assert_ne!(record.expected.checksum, record.replacement.checksum);
        assert!(GcCopyCertificate::decode(&bytes).is_err());
        for len in 0..bytes.len() {
            assert!(DirectMoveRecord::decode(&bytes[..len]).is_err());
        }
        let mut corrupt = bytes.clone();
        corrupt[12] = 0;
        assert!(DirectMoveRecord::decode(&corrupt).is_err());
        let mut old = record;
        old.replacement = old.expected;
        assert!(old.validate().is_err());
        let mut identity = record;
        identity.replacement.version += 1;
        assert!(identity.validate().is_err());
        let mut generation = record;
        generation.replacement.generation = 8192;
        assert!(generation.validate().is_err());
        Ok(())
    }
    #[test]
    fn direct_move_physical_root_preserves_order_null_and_i31() -> Result<()> {
        let raw = direct_raw(record().replacement)?;
        let mut reference = [0; 16];
        reference[..8].copy_from_slice(&raw.to_le_bytes());
        reference[8..].copy_from_slice(&18u64.to_le_bytes());
        let mut leaf = [0; 16];
        let i31 = crate::runtime::transaction::direct_address::DirectRef::I31(7).as_raw()?;
        leaf[..8].copy_from_slice(&i31.to_le_bytes());
        let root = DirectMoveRoot {
            key: PersistentRootKey::Global {
                instance: None,
                global_index: 2,
            },
            version: 7,
            slots: vec![reference],
        };
        assert_eq!(DirectMoveRoot::decode(&root.encode()?)?, root);
        let mut null = root.clone();
        null.slots = vec![[0; 16]];
        assert!(null.object_ids()?.is_empty());
        let mut scalar = root.clone();
        scalar.slots = vec![leaf];
        assert!(scalar.object_ids()?.is_empty());
        let mut bad = root.clone();
        bad.slots[0][8..].fill(0);
        assert!(bad.validate().is_err());
        let mut truncated = root.encode()?;
        truncated.pop();
        assert!(DirectMoveRoot::decode(&truncated).is_err());
        Ok(())
    }
    #[test]
    fn direct_move_epoch_exact_format() -> Result<()> {
        let epoch = DirectMoveEpoch {
            epoch: 3,
            predecessor: ControlBatchId {
                scope: ControlScope {
                    incarnation_high: 1,
                    incarnation_low: 2,
                    region: 0,
                },
                serial: 4,
                nonce: 5,
            },
            records: 2,
            roots: 1,
            normalized: true,
        };
        let bytes = epoch.encode()?;
        assert_eq!(DirectMoveEpoch::decode(&bytes)?, epoch);
        let mut extra = bytes;
        extra.push(0);
        assert!(DirectMoveEpoch::decode(&extra).is_err());
        Ok(())
    }
}
