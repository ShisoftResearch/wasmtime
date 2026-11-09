//! Immutable committed graph reads for one retained application cut.

use super::ObjectKind;
use super::durable_gc::{ReadBudget, ScanRead};
use super::object_heap::RetainedRecordFrame;
use super::persist::{GcObjectValidation, GcPageReader};
use super::type_layout::{
    PersistentTypeKind, PersistentTypeLayout, StructTraceField, TypeLayoutId, TypeLayoutRegistry,
};
use crate::prelude::*;
use crate::runtime::vm::block_region::MappedRegionSource;
use crate::runtime::vm::retained::{
    self, RetainedObjectCut, RetainedObjectInventory, RetainedObjectSource,
    RetainedSourceDescriptor,
};
use crate::runtime::vm::{PackedGranuleDomain, RecoveredRegion};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SourcePreparation {
    pub(crate) bytes: u64,
    pub(crate) work: u64,
    pub(crate) done: bool,
}

/// Occupied E metadata payloads, separate from requested allocator bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct RetainedViewUsage {
    pub(crate) inventory_entries: usize,
    pub(crate) version_entries: usize,
    pub(crate) region_slots: usize,
    pub(crate) prepared_entries: usize,
    pub(crate) preparing_entries: usize,
    pub(crate) layout_entries: usize,
    pub(crate) struct_trace_fields: usize,
    /// Includes the inline view (and its single preparation scratch), both
    /// inventory indexes, live region slots, prepared map key/value payloads,
    /// primary layout map payloads and live struct-field Vec elements.
    /// Excludes BTree nodes/slack, Vec spare capacity, the layout fingerprint
    /// index's heap payloads, Arc targets/shared mappings, allocator overhead,
    /// page cache/RSS, and the separate collector/capture/finalization state.
    /// This is a lower bound on described Rust metadata, not a heap census.
    pub(crate) inline_bytes_lower_bound: usize,
}

#[derive(Debug)]
struct PreparedRecord {
    frame: RetainedRecordFrame,
    layout: Option<TypeLayoutId>,
}

#[derive(Debug)]
struct PreparingRecord {
    object: u64,
    source: RetainedObjectSource,
    description: Option<RetainedSourceDescriptor>,
    validation: Option<GcObjectValidation>,
    next_block: u64,
    physical_done: bool,
}

/// Owns metadata, layouts and mapped backing for exactly one immutable E index.
/// The caller additionally holds the source-retirement/GC lock until final
/// authority is durable. Arc ownership alone does not pin physical generations.
/// No live ObjectTable or MVCC lookup participates in any read.
#[derive(Debug)]
pub(crate) struct RetainedGraphView {
    inventory: RetainedObjectInventory,
    layouts: TypeLayoutRegistry,
    source: Option<Arc<dyn MappedRegionSource>>,
    // Frames are metadata only. Keeping them avoids restarting a large CRC
    // when a partial array schedules a lower-ID child before its next slot.
    prepared: BTreeMap<u64, PreparedRecord>,
    preparing: Option<PreparingRecord>,
}

impl RetainedGraphView {
    /// Nonallocating metadata observation; no object bodies are inspected.
    pub(crate) fn metadata_usage(&self) -> RetainedViewUsage {
        let inventory = self.inventory.metadata_usage();
        let mut layout_entries = 0;
        let mut struct_trace_fields = 0;
        for layout in self.layouts.iter() {
            layout_entries += 1;
            if let PersistentTypeLayout::Struct { fields, .. } = layout {
                struct_trace_fields += fields.len();
            }
        }
        RetainedViewUsage {
            inventory_entries: inventory.object_entries,
            version_entries: inventory.version_entries,
            region_slots: inventory.region_slots,
            prepared_entries: self.prepared.len(),
            preparing_entries: usize::from(self.preparing.is_some()),
            layout_entries,
            struct_trace_fields,
            inline_bytes_lower_bound: core::mem::size_of::<Self>()
                - core::mem::size_of::<RetainedObjectInventory>()
                + inventory.inline_bytes_lower_bound
                + self.prepared.len()
                    * (core::mem::size_of::<u64>() + core::mem::size_of::<PreparedRecord>())
                + layout_entries
                    * (core::mem::size_of::<TypeLayoutId>()
                        + core::mem::size_of::<PersistentTypeLayout>())
                + struct_trace_fields * core::mem::size_of::<StructTraceField>(),
        }
    }

    pub(crate) fn new(
        recovered: &RecoveredRegion,
        cut: &RetainedObjectCut,
        reader: &GcPageReader,
    ) -> Result<Self> {
        cut.validate(recovered, reader)?;
        let inventory = retained::inventory_at(recovered, cut)?;
        Self::from_inventory(
            inventory,
            recovered.type_layouts.clone(),
            recovered.cloned_mapped_region_source(),
        )
    }

    pub(crate) fn from_inventory(
        inventory: RetainedObjectInventory,
        layouts: TypeLayoutRegistry,
        source: Option<Arc<dyn MappedRegionSource>>,
    ) -> Result<Self> {
        ensure!(
            inventory.versions().is_empty() || source.is_some(),
            "retained inventory has no mapped backing"
        );
        Ok(Self {
            inventory,
            layouts,
            source,
            prepared: BTreeMap::new(),
            preparing: None,
        })
    }

    pub(crate) fn contains(&self, object: u64) -> bool {
        self.inventory.contains(object)
    }

    pub(crate) fn validate_root(&self, object: u64) -> Result<()> {
        ensure!(
            self.contains(object),
            "root {object} is absent from retained E inventory"
        );
        Ok(())
    }

    pub(crate) fn changed_versions(&self, current: &BTreeMap<u64, u32>) -> Result<BTreeSet<u64>> {
        changed_record_versions(self.inventory.versions(), current)
    }

    /// Explicit RAM-only source admission, called before core.slice while the
    /// store is quiescent. No GC cursor moves until this returns done. Recovery
    /// can discard this state and repeat validation against the same E index.
    /// Bytes count record/header/CRC bytes; fixed native metadata checks are
    /// charged as preparation work, as in GcObjectValidation::step.
    pub(crate) fn prepare_object(
        &mut self,
        object: u64,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        self.validate_root(object)?;
        if self.prepared.contains_key(&object) {
            return Ok(SourcePreparation {
                done: true,
                ..SourcePreparation::default()
            });
        }
        if budget.work == 0 {
            return Ok(SourcePreparation::default());
        }
        if self.preparing.is_none() {
            self.preparing = Some(PreparingRecord {
                object,
                source: self.inventory.source(object)?,
                description: None,
                validation: None,
                next_block: 0,
                physical_done: false,
            });
        }
        let pending = self.preparing.as_mut().unwrap();
        ensure!(
            pending.object == object,
            "retained source preparation switched objects before completion"
        );
        if pending.description.is_none() {
            if budget.bytes < 56 {
                return Ok(SourcePreparation::default());
            }
            let description = pending.source.describe()?;
            ensure!(
                description.winner.object_id == object
                    && self.inventory.versions().get(&object) == Some(&description.winner.version),
                "retained source differs from immutable E version"
            );
            pending.next_block = u64::from(description.first_block);
            pending.validation = description
                .certificate
                .map(|certificate| {
                    GcObjectValidation::from_reference(certificate.replacement, false)
                })
                .transpose()?;
            pending.description = Some(description);
            return Ok(SourcePreparation {
                bytes: 56,
                work: 1,
                done: false,
            });
        }
        let description = pending.description.as_ref().unwrap();
        if !pending.physical_done {
            if let Some(validation) = pending.validation.as_mut() {
                if budget.bytes < 56 {
                    return Ok(SourcePreparation::default());
                }
                let progress = pending.source.with_region_view(|view| {
                    validation.step(
                        view,
                        usize::try_from(budget.bytes)?,
                        usize::try_from(budget.work)?,
                    )
                })?;
                if progress.done {
                    let proof = pending.validation.take().unwrap().finish()?;
                    let reference = proof.reference();
                    let expected_kind = if description.winner.kind == ObjectKind::Struct as u16 {
                        PackedGranuleDomain::TStruct
                    } else {
                        PackedGranuleDomain::TArray
                    };
                    ensure!(
                        reference.object == object
                            && reference.version == description.winner.version
                            && reference.layout == description.winner.type_layout_id
                            && u64::from(reference.len) == description.winner.record_len + 24
                            && proof.kind() == expected_kind as u32,
                        "verified retained copy differs from E descriptor"
                    );
                    pending.physical_done = true;
                }
                return Ok(SourcePreparation {
                    bytes: progress.bytes as u64,
                    work: (progress.blocks as u64).max(1),
                    done: false,
                });
            }
            pending
                .source
                .validate_block(u32::try_from(pending.next_block)?)?;
            pending.next_block += 1;
            pending.physical_done = pending.next_block > u64::from(description.last_block);
            return Ok(SourcePreparation {
                bytes: 0,
                work: 1,
                done: false,
            });
        }
        let bytes = RetainedRecordFrame::read_bytes(&description.winner)?;
        if budget.bytes < bytes {
            return Ok(SourcePreparation::default());
        }
        let id = TypeLayoutId::new(description.winner.type_layout_id)
            .context("retained layout ID is zero")?;
        let kind = match description.winner.kind {
            kind if kind == ObjectKind::Struct as u16 => PersistentTypeKind::Struct,
            kind if kind == ObjectKind::Array as u16 => PersistentTypeKind::Array,
            _ => bail!("retained source has a non-object kind"),
        };
        let layout = if id == TypeLayoutId::DEFAULT_STRUCT || id == TypeLayoutId::DEFAULT_ARRAY {
            ensure!(
                (id == TypeLayoutId::DEFAULT_STRUCT && kind == PersistentTypeKind::Struct)
                    || (id == TypeLayoutId::DEFAULT_ARRAY && kind == PersistentTypeKind::Array),
                "retained placeholder layout has wrong object kind"
            );
            None
        } else {
            let layout = self
                .layouts
                .get(id)
                .context("retained source layout is missing from E registry")?;
            ensure!(
                layout.kind() == kind,
                "retained source layout has wrong object kind"
            );
            Some(id)
        };
        let frame = RetainedRecordFrame::read(
            &description.winner,
            self.source
                .as_deref()
                .context("retained source mapping is absent")?,
        )?;
        self.prepared
            .insert(object, PreparedRecord { frame, layout });
        self.preparing = None;
        Ok(SourcePreparation {
            bytes,
            work: 1,
            done: true,
        })
    }

    pub(crate) fn edge_at(&self, object: u64, cursor: u64, budget: ReadBudget) -> Result<ScanRead> {
        self.validate_root(object)?;
        if budget.work == 0 {
            return Ok(ScanRead::Yield);
        }
        let Some(prepared) = self.prepared.get(&object) else {
            return Ok(ScanRead::Yield);
        };
        let layout = prepared
            .layout
            .map(|id| {
                self.layouts
                    .get(id)
                    .context("prepared retained layout is missing")
            })
            .transpose()?;
        let slot = prepared.frame.trace_slot(
            self.source
                .as_deref()
                .context("retained source mapping is absent")?,
            layout,
            cursor,
            budget.bytes,
        )?;
        if let Some(child) = slot.child {
            ensure!(
                self.inventory.contains(child.object_index),
                "retained edge target {} is absent at E",
                child.object_index
            );
        }
        if slot.inspected_slots == 0 {
            return Ok(if slot.done {
                ScanRead::End {
                    bytes: slot.bytes_read,
                    work: 1,
                }
            } else {
                ScanRead::Yield
            });
        }
        Ok(ScanRead::Item {
            target: slot.child.map(|id| id.object_index),
            next_cursor: slot.next_cursor,
            bytes: slot.bytes_read,
            work: 1,
        })
    }
}

/// Compare complete, unfiltered committed inventories, never reservation floors.
/// Semantic record versions must be monotone and IDs must not disappear before
/// final publication. Physical copies preserving a version are not changes.
fn changed_record_versions(
    retained: &BTreeMap<u64, u32>,
    current: &BTreeMap<u64, u32>,
) -> Result<BTreeSet<u64>> {
    for (&object, &version) in retained {
        let now = current.get(&object).with_context(|| {
            format!("retained object {object} disappeared from current committed inventory")
        })?;
        ensure!(
            *now >= version,
            "committed record version regressed for retained object {object}: {version} -> {now}"
        );
    }
    Ok(current
        .iter()
        .filter_map(|(&object, &version)| {
            (retained.get(&object) != Some(&version)).then_some(object)
        })
        .collect())
}

#[cfg(test)]
#[path = "retained_view/tests.rs"]
mod tests;

#[cfg(all(test, feature = "cranelift", feature = "gc", feature = "wat", unix))]
#[path = "retained_view/image_tests.rs"]
mod image_tests;

#[cfg(test)]
impl RetainedGraphView {
    /// Immutable E physical descriptors. Does not prepare/copy or acquire pins.
    pub(crate) fn protection_winners_for_test(
        &self,
    ) -> Result<Vec<crate::runtime::vm::RecoveredObjectWinner>> {
        self.inventory
            .versions()
            .keys()
            .map(|&id| Ok(self.inventory.source(id)?.describe()?.winner))
            .collect()
    }
}
