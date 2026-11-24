//! Typed root/table/size input for the production control writer.
//!
//! The public entrypoint requires the real closed-cohort barrier, including
//! backing-key/incarnation/scope/revision validation. It reads selected authority
//! itself; a caller cannot supply a stale bundle or force the unsealed path.
//! This projection proves neither complete capture of other record classes nor
//! permission to publish, install, or trim. Keep the capture barrier through the
//! writer's reservation/publication operation; these values are not a new lease.
//!
//! Existing nonobject recovery intentionally skips incomplete transactions. We
//! therefore first scan every application replay plan in strict-complete mode,
//! then reuse its canonical all-version reducer and selected-body decoder. This
//! adds one LP traversal, not another physical inventory discovery or body index.
//! The alternate read_reconciled path replaces that completeness prepass only
//! with exact endpoint matches against the privately minted, barrier-bound linear
//! reconciliation capability. Both paths share the full committed metadata join.
//! Costs are synchronous O(metadata + selected payload), with resident groups.

use super::super::closed_cuts::is_application_log_stream;
use super::super::committed_scan::{CommittedStreamCursor, RecoveryLogIndex, ScanStatus};
use super::super::nonobject_metadata::{NonobjectFacts, NonobjectMetadata};
use super::inventory::{PhysicalInventory, PhysicalStream};
use super::semantic::ValidatedControlBundle;
use crate::prelude::*;
use crate::runtime::transaction::PersistentRootKey;
use crate::runtime::transaction::persist::{
    GcPageReader, ReconciledLinearCapture,
    gc_control::{ControlBatchId, ControlPayload, ControlScope},
};
use crate::runtime::vm::block_region::{BlockRegionBackendView, CaptureBarrier};
use alloc::vec::Vec;

#[derive(Debug)]
pub(crate) struct CapturedNonobjects {
    selected_batch: Option<ControlBatchId>,
    payloads: Vec<ControlPayload>,
}
impl CapturedNonobjects {
    #[cfg(test)]
    pub(crate) fn read(
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
        publisher_region: u32,
    ) -> Result<Self> {
        barrier.validate_reader(reader)?;
        let projection = read_projection(reader, publisher_region)?;
        // A barrier owns exclusion; this additional check rejects invalidated
        // coordinator revisions before returning the prepared values.
        barrier.validate_reader(reader)?;
        Ok(projection)
    }
    /// Project committed nonobject facts only after authentic linear rollback
    /// and fencing have discharged every exact observed application endpoint.
    /// This does not establish object/copy or whole-class capture completeness.
    pub(crate) fn read_reconciled(
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
        publisher_region: u32,
        proof: &ReconciledLinearCapture,
    ) -> Result<Self> {
        if proof.has_final_facts() {
            return proof.with_fresh(barrier, reader, |facts| {
                ensure!(
                    publisher_region == 0,
                    "final capture publisher must be region zero"
                );
                let source = facts.nonobjects().facts();
                let mut payloads = Vec::new();
                // Plan assembly still owns variable payload copying. There are
                // no storage scans here; this is not a bounded encoder claim.
                #[cfg(not(feature = "transaction-gc-offset-moving"))]
                for root in &source.roots {
                    payloads.push(match root.key {
                        PersistentRootKey::Global {
                            instance,
                            global_index,
                        } => ControlPayload::Global {
                            instance,
                            index: global_index,
                            version: root.version,
                            roots: root.roots.clone(),
                        },
                        PersistentRootKey::TableElement(key) => {
                            let (instance, table, element) = key.coordinates();
                            ControlPayload::Table {
                                instance,
                                table,
                                element,
                                version: root.version,
                                roots: root.roots.clone(),
                            }
                        }
                        PersistentRootKey::Recovered => {
                            bail!("aggregate recovered roots have no capture publication key")
                        }
                    });
                }
                for size in &source.sizes {
                    payloads.push(ControlPayload::Size {
                        instance: size.owner_instance,
                        memory: size.memory_index,
                        version: size.version,
                        pages: size.new_pages,
                    });
                }
                #[cfg(feature = "transaction-gc-offset-moving")]
                payloads.extend(
                    facts
                        .nonobjects()
                        .physical_roots()?
                        .iter()
                        .cloned()
                        .map(ControlPayload::physical_root),
                );
                Ok(Self {
                    selected_batch: facts.selection().selected().map(|bundle| bundle.id()),
                    payloads,
                })
            });
        }
        proof.validate(barrier, reader)?;
        let projection =
            read_projection_with_reconciliation(reader, publisher_region, Some(proof))?;
        proof.validate(barrier, reader)?;
        Ok(projection)
    }
    pub(crate) fn selected_batch(&self) -> Option<ControlBatchId> {
        self.selected_batch
    }
    #[cfg(test)]
    pub(crate) fn payloads(&self) -> &[ControlPayload] {
        &self.payloads
    }
    pub(crate) fn into_payloads(self) -> Vec<ControlPayload> {
        self.payloads
    }
}

/// Private implementation only, not an alternate production capture API.
/// Tests may exercise reduction on isolated files without claiming admission.
#[cfg(test)]
fn read_projection(reader: &GcPageReader, publisher_region: u32) -> Result<CapturedNonobjects> {
    read_projection_with_reconciliation(reader, publisher_region, None)
}

fn read_projection_with_reconciliation(
    reader: &GcPageReader,
    publisher_region: u32,
    reconciliation: Option<&ReconciledLinearCapture>,
) -> Result<CapturedNonobjects> {
    let selected = ValidatedControlBundle::read_selected(reader, publisher_region)?;
    let mut metadata = NonobjectMetadata::new();
    if let Some(bundle) = &selected {
        metadata.include_carried(bundle)?;
    }
    for region in 0..reader.region_count()? {
        reader.with_region_view(region, |view| {
            let inc = view.storage_incarnation()?;
            let scope = ControlScope {
                incarnation_high: inc.high,
                incarnation_low: inc.low,
                region,
            };
            let owned;
            let inventory = if let Some(bundle) = &selected {
                bundle.inventory(scope)?
            } else {
                owned = PhysicalInventory::scan(view, region)?;
                &owned
            };
            if let Some(bundle) = &selected {
                let empty = PhysicalStream::default();
                for plan in bundle.replay_streams().filter(|plan| {
                    plan.scope() == scope && is_application_log_stream(plan.stream())
                }) {
                    let index = inventory.streams.get(&plan.stream()).unwrap_or(&empty);
                    if let Some(proof) = reconciliation {
                        let observed = inventory.observe_capture_endpoint(
                            view,
                            plan.stream(),
                            Some(bundle),
                        )?;
                        proof.validate_application_endpoint(
                            scope,
                            plan.stream(),
                            &observed.endpoint,
                        )?;
                    } else {
                        require_complete(view, index, plan.cursor(bundle, view)?)?;
                    }
                }
            } else {
                for (&stream, index) in &inventory.streams {
                    if is_application_log_stream(stream) {
                        if let Some(proof) = reconciliation {
                            let observed =
                                inventory.observe_capture_endpoint(view, stream, None)?;
                            proof.validate_application_endpoint(
                                scope,
                                stream,
                                &observed.endpoint,
                            )?;
                        } else {
                            require_complete(view, index, CommittedStreamCursor::new(inc, stream))?;
                        }
                    }
                }
            }
            metadata.scan_region(view, region, inventory, selected.as_ref())
        })?;
    }
    // Every region/all version has participated in canonical conflict checks
    // before reading ANY selected root or size body. Obsolete bodies stay unread.
    let selected_facts = metadata.finish()?;
    #[cfg(feature = "transaction-gc-offset-moving")]
    let physical_roots = selected_facts.physical_roots(reader)?;
    let facts = selected_facts.materialize(reader)?;
    let payloads = project_facts(facts)?;
    #[cfg(feature = "transaction-gc-offset-moving")]
    let payloads = payloads
        .into_iter()
        .filter(|p| {
            !matches!(
                p,
                ControlPayload::Global { .. } | ControlPayload::Table { .. }
            )
        })
        .chain(
            physical_roots
                .into_iter()
                .map(ControlPayload::physical_root),
        )
        .collect();
    Ok(CapturedNonobjects {
        selected_batch: selected.as_ref().map(ValidatedControlBundle::id),
        payloads,
    })
}
fn require_complete(
    view: &BlockRegionBackendView<'_>,
    index: &dyn RecoveryLogIndex,
    cursor: CommittedStreamCursor,
) -> Result<()> {
    let mut cursor = cursor.require_complete_transactions();
    loop {
        let progress = cursor.step(view, index, 256, &mut |_| Ok(()))?;
        match progress.status {
            ScanStatus::More => {}
            ScanStatus::Exhausted => return Ok(()),
            ScanStatus::AwaitingCommit => {
                bail!("nonobject capture has unresolved application transaction")
            }
        }
    }
}
fn project_facts(facts: NonobjectFacts) -> Result<Vec<ControlPayload>> {
    let count = facts
        .roots
        .len()
        .checked_add(facts.sizes.len())
        .context("nonobject projection count overflow")?;
    let mut payloads = Vec::new();
    payloads
        .try_reserve_exact(count)
        .context("cannot reserve nonobject capture projection")?;
    for root in facts.roots {
        let payload = match root.key {
            PersistentRootKey::Global {
                instance,
                global_index,
            } => ControlPayload::Global {
                instance,
                index: global_index,
                version: root.version,
                roots: root.roots,
            },
            PersistentRootKey::TableElement(key) => {
                let (instance, table, element) = key.coordinates();
                ControlPayload::Table {
                    instance,
                    table,
                    element,
                    version: root.version,
                    roots: root.roots,
                }
            }
            PersistentRootKey::Recovered => {
                bail!("aggregate recovered roots have no capture publication key")
            }
        };
        payloads.push(payload);
    }
    for size in facts.sizes {
        payloads.push(ControlPayload::Size {
            instance: size.owner_instance,
            memory: size.memory_index,
            version: size.version,
            pages: size.new_pages,
        });
    }
    Ok(payloads)
}

#[cfg(test)]
mod tests;
