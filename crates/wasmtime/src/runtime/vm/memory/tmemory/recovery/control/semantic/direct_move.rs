//! Selected-seal-only moving authority. No decoded descriptor can construct a
//! carried witness. Old physical bodies are never read during cold admission.
use super::*;
use crate::runtime::transaction::persist::{
    GcCopyScope, direct_move::*, direct_move_graph::*, read_gc_object_ref_in_view,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CarriedMovingWitness {
    record: DirectMoveRecord,
    batch: ControlBatchId,
}
impl CarriedMovingWitness {
    pub(crate) fn record(&self) -> &DirectMoveRecord {
        &self.record
    }
    pub(crate) fn batch(&self) -> ControlBatchId {
        self.batch
    }
}
impl ValidatedControlBundle {
    pub(crate) fn moves(&self) -> impl Iterator<Item = &CarriedMovingWitness> {
        self.moves.iter()
    }
    pub(crate) fn moving_epoch(&self) -> Option<&DirectMoveEpoch> {
        self.moving_epoch.as_ref()
    }
    pub(crate) fn physical_roots(&self) -> &[DirectMoveRoot] {
        &self.physical_roots
    }
    pub(crate) fn read_physical_roots(&self, reader: &GcPageReader) -> Result<Vec<DirectMoveRoot>> {
        let mut metadata = super::super::super::nonobject_metadata::NonobjectMetadata::new();
        metadata.include_carried(self)?;
        for region in 0..reader.region_count()? {
            reader.with_region_view(region, |view| {
                metadata.scan_region(
                    view,
                    region,
                    self.inventory(self.contract().regions[region as usize])?,
                    Some(self),
                )
            })?;
        }
        metadata.finish()?.physical_roots(reader)
    }
    pub(super) fn validate_moving(
        &mut self,
        reader: &GcPageReader,
        records: Vec<DirectMoveRecord>,
        ordinary: &BTreeMap<(u64, u32), copy_origins::OrdinaryCopyOrigin>,
    ) -> Result<()> {
        let Some(epoch) = self.moving_epoch else {
            ensure!(records.is_empty(), "moving records lack epoch authority");
            return Ok(());
        };
        ensure!(
            self.contract.regions.len() == 1
                && epoch.predecessor.scope == self.id().scope
                && epoch.predecessor.serial < self.id().serial
                && epoch.predecessor.nonce < self.id().nonce
                && epoch.records == records.len() as u64
                && epoch.roots == self.physical_roots.len() as u64,
            "moving epoch closure/scope mismatch"
        );
        let mut keys = BTreeSet::new();
        for record in &records {
            record.validate()?;
            ensure!(
                record.epoch <= epoch.epoch
                    && keys.insert((record.replacement.object, record.replacement.version)),
                "duplicate/wrong-epoch moving identity"
            );
            let floor = self
                .floors
                .get(&self.id().scope)
                .context("moving scope lacks floors")?;
            ensure!(
                record.replacement.object < floor.next_object_id
                    && record.epoch < floor.next_gc_epoch
                    && epoch.epoch < floor.next_gc_epoch,
                "moving authority exceeds object/epoch floors"
            );
            ensure!(
                ref_scope(record.replacement) == self.id().scope,
                "moving replacement scope mismatch"
            );
            ensure!(
                self.copies().all(|w| (
                    w.certificate().replacement.object,
                    w.certificate().replacement.version
                ) != (record.replacement.object, record.replacement.version)),
                "moving and in-place authorities conflict"
            );
            ensure!(
                closed_cuts::is_application_log_stream(record.origin.stream),
                "moving origin is not ordinary application publication"
            );
            if let Some(raw) =
                ordinary.get(&(record.origin.initial.object, record.origin.initial.version))
            {
                ensure!(
                    raw.bind(record.origin.initial, record.kind)? == record.origin,
                    "moving record conflicts with retained ordinary origin"
                );
            } else {
                ensure!(
                    self.covers_publication(record.origin)?,
                    "moving origin is neither retained nor covered"
                );
            }
        }
        // Validate current closure bytes and complete physical metadata before
        // admitting witnesses. Source/expected addresses may already be reused.
        let mut sources = Vec::new();
        reader.with_region_view(0,|view| {
            let incarnation=view.storage_incarnation()?;
            for reference in self.copies().map(|w|w.certificate().replacement).chain(records.iter().map(|r|r.replacement)) {
                sources.push(DirectMoveGraphSource{reference,record:read_gc_object_ref_in_view(view,incarnation,reference,false)?});
            }
            let scope=GcCopyScope{incarnation_high:incarnation.high,incarnation_low:incarnation.low,region:0};
            validate_current_graph(scope,view.bytes_len() as u64,&sources)?;
            let children=sources.iter().map(|s|s.reference).collect::<Vec<_>>();
            let mut digests=SemanticDigestBatch::new(scope,view.bytes_len() as u64,&children);
            for record in &records {
                let source=sources.iter().find(|s|s.reference==record.replacement).context("moving replacement absent")?;
                ensure!(crate::runtime::vm::TxDataRecordHeader::from_bytes(&source.record[..24])?.kind as u32==record.kind,"moving descriptor/native kind mismatch");
                ensure!(digests.digest(&source.record)?==record.semantic_digest,"moving scalar/edge semantic digest mismatch");
            }
            let catalog=children.iter().map(|r|Ok((direct_raw(*r)?,r.object))).collect::<Result<BTreeMap<_,_>>>()?;
            for root in &self.physical_roots {
                for slot in &root.slots {
                    if let crate::runtime::transaction::persist::direct_address::DirectObjectValue::Reference{reference,identity:Some(id)}=crate::runtime::transaction::persist::direct_address::decode_direct_root_slot(slot)? {
                        let raw=reference.as_raw()?;
                        ensure!(catalog.get(&raw)==Some(&id.object_index),
                            "physical root target is outside selected moving closure: key={:?} root_version={} raw={:#x} id={}",
                            root.key,root.version,raw,id.object_index);
                    }
                }
            }
            Ok(())
        })?;
        self.moves = records
            .into_iter()
            .map(|record| CarriedMovingWitness {
                record,
                batch: self.id(),
            })
            .collect();
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CarriedTraceRebind {
    payload: crate::runtime::transaction::persist::direct_trace_rebind::DirectTraceRebind,
    batch: ControlBatchId,
}
impl CarriedTraceRebind {
    pub(crate) fn payload(
        &self,
    ) -> &crate::runtime::transaction::persist::direct_trace_rebind::DirectTraceRebind {
        &self.payload
    }
    pub(crate) fn batch(&self) -> ControlBatchId {
        self.batch
    }
}
impl ValidatedControlBundle {
    pub(crate) fn trace_rebind(&self) -> Option<&CarriedTraceRebind> {
        self.trace_rebind.as_ref()
    }
    pub(crate) fn trace_checkpoint_manifest(
        &self,
        reader: &GcPageReader,
        required: crate::runtime::transaction::persist::GcPageRef,
    ) -> Result<Option<crate::runtime::transaction::persist::GcPageRef>> {
        super::super::super::control_activation::recover_selected_manifest_requiring(
            reader,
            self,
            self.id().scope,
            Some(required),
        )
    }
    pub(super) fn validate_trace_rebind(
        &mut self,
        reader: &GcPageReader,
        payload: Option<
            crate::runtime::transaction::persist::direct_trace_rebind::DirectTraceRebind,
        >,
    ) -> Result<()> {
        let Some(payload) = payload else {
            return Ok(());
        };
        ensure!(
            self.moving_epoch.is_some(),
            "trace binding lacks complete moving inventory"
        );
        payload.validate_checkpoint(reader, self)?;
        let mut sources = Vec::new();
        reader.with_region_view(0, |view| {
            let incarnation = view.storage_incarnation()?;
            for reference in self
                .copies()
                .map(|w| w.certificate().replacement)
                .chain(self.moves().map(|w| w.record().replacement))
            {
                ensure!(
                    reference.object < payload.tracing_view.birth_frontier,
                    "trace source exceeds original E frontier"
                );
                sources.push(DirectMoveGraphSource {
                    reference,
                    record: read_gc_object_ref_in_view(view, incarnation, reference, false)?,
                });
            }
            Ok(())
        })?;
        let children = sources.iter().map(|s| s.reference).collect::<Vec<_>>();
        let region_bytes = reader.with_region_view(0, |view| Ok(view.bytes_len() as u64))?;
        let scope = GcCopyScope {
            incarnation_high: self.id().scope.incarnation_high,
            incarnation_low: self.id().scope.incarnation_low,
            region: 0,
        };
        validate_current_graph(scope, region_bytes, &sources)?;
        let mut digests = SemanticDigestBatch::new(scope, region_bytes, &children);
        let mut entries = Vec::new();
        for source in &sources {
            let r = source.reference;
            let kind = crate::runtime::vm::TxDataRecordHeader::from_bytes(&source.record[..24])?
                .kind as u32;
            entries.push((
                r.object,
                r.version,
                kind,
                r.layout,
                digests.digest(&source.record)?,
            ));
        }
        ensure!(
            crate::runtime::transaction::persist::direct_trace_rebind::inventory_digest(entries)?
                == payload.inventory_digest,
            "trace E inventory/semantic digest mismatch"
        );
        self.trace_rebind = Some(CarriedTraceRebind {
            payload,
            batch: self.id(),
        });
        Ok(())
    }
}
