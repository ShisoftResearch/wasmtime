//! Metadata-only protection of authenticated uncovered LPs. This is NOT whole
//! capture/retirement authority: the caller separately protects selected copied
//! bodies, resident/host sources, immutable layouts and active source leases.
//! Keep the actual cohort stable under native preparation exclusion throughout
//! construction and use. No covered LP entry or object/undo payload is read.
use super::*;
use crate::runtime::transaction::persist::gc_control::{ControlBatchId, ControlScope};
use control::inventory::PhysicalStream;
use core::ops::Bound;

#[derive(Debug)]
pub(crate) struct ProtectedUncoveredLps {
    selected: ControlBatchId,
    scopes: Vec<ControlScope>,
    logs: BTreeSet<(ControlScope, u32, u32)>,
    data: BTreeMap<(ControlScope, u32), BTreeSet<u32>>,
    // A newer PGC suffix may refer to immutable pages without an LP of their
    // own. Conservatively protect every current PGC data extent in that scope;
    // never mistake the manifest's direct pointer for complete page closure.
    paged_data: Vec<(ControlScope, u32, u32, u32)>,
}
impl ProtectedUncoveredLps {
    pub(crate) fn read(reader: &GcPageReader, bundle: &ValidatedControlBundle) -> Result<Self> {
        ensure!(
            bundle.contract().regions.len() == reader.region_count()? as usize,
            "uncovered dependency reader does not cover selected cohort"
        );
        let mut result = Self {
            selected: bundle.id(),
            scopes: bundle.contract().regions.clone(),
            logs: BTreeSet::new(),
            data: BTreeMap::new(),
            paged_data: Vec::new(),
        };
        for region in 0..reader.region_count()? {
            reader.with_region_view(region, |view| {
                let scope = result.scopes[region as usize];
                let inventory = bundle.inventory(scope)?;
                let empty = PhysicalStream::default();
                for plan in bundle.replay_streams().filter(|p| p.scope() == scope) {
                    plan.validate_selected(bundle, view)?;
                    if plan.is_discharged() {
                        continue;
                    }
                    let index = inventory.streams.get(&plan.stream()).unwrap_or(&empty);
                    let application_or_copy = closed_cuts::is_application_log_stream(plan.stream())
                        || plan.stream() == crate::runtime::transaction::GC_RELOCATION_STREAM;
                    let cursor = if application_or_copy {
                        plan.cursor(bundle, view)?
                    } else if let Some(start) = plan.maintenance_start(bundle, view)? {
                        committed_scan::CommittedStreamCursor::from_certified_prefix(
                            view, region, index, &start,
                        )?
                    } else {
                        // Explicit retained-maintenance observation, not a
                        // fallback from a failed certified prefix constructor.
                        committed_scan::CommittedStreamCursor::new(
                            view.storage_incarnation()?,
                            plan.stream(),
                        )
                    };
                    for block in cursor.uncovered_log_blocks(view, index)? {
                        result.logs.insert((scope, block.block, block.generation));
                    }
                    let mut has_pgc_suffix = false;
                    cursor.classify_transactions(view, index, &mut |transaction| {
                        for (entry, _) in transaction.entries {
                            // Every provisional role contributes protection.
                            // Direct coordinates need no body/meta lookup; an
                            // irrelevant impossible dead address is not an error
                            // converted to absence and cannot alias another scope.
                            result
                                .data
                                .entry((scope, entry.data_block_generation()))
                                .or_default()
                                .insert(entry.data_block);
                            if plan.stream() == crate::runtime::transaction::PAGED_GC_STREAM {
                                has_pgc_suffix = true;
                            }
                        }
                        Ok(())
                    })?;
                    if has_pgc_suffix {
                        for &(chunk, generation) in index.object_chunks.values() {
                            let meta = view.block_meta(chunk)?;
                            ensure!(
                                meta.chunk_start == chunk && meta.generation == generation,
                                "PGC dependency extent changed"
                            );
                            result
                                .paged_data
                                .push((scope, chunk, meta.chunk_blocks, generation));
                        }
                    }
                }
                Ok(())
            })?;
        }
        Ok(result)
    }

    pub(crate) fn selected_id(&self) -> ControlBatchId {
        self.selected
    }

    /// True means protected, not "safe to retire" when false. Scope and span
    /// checks are strict; unknown scope is an error rather than an empty set.
    pub(crate) fn protects_extent(
        &self,
        scope: ControlScope,
        chunk: u32,
        span_blocks: u32,
        generation: u32,
        log: bool,
    ) -> Result<bool> {
        ensure!(
            self.scopes.get(scope.region as usize) == Some(&scope),
            "uncovered dependency target scope mismatch"
        );
        ensure!(
            span_blocks > 0,
            "uncovered dependency target has empty span"
        );
        let end = u64::from(chunk)
            .checked_add(u64::from(span_blocks))
            .context("uncovered target extent overflow")?;
        ensure!(
            end <= u64::from(u32::MAX) + 1,
            "uncovered target extent exceeds block namespace"
        );
        if log {
            return Ok(self
                .logs
                .range((scope, chunk, 0)..)
                .take_while(|(s, b, _)| *s == scope && u64::from(*b) < end)
                .any(|(_, _, g)| *g == generation));
        }
        if self.paged_data.iter().any(|&(s, start, span, g)| {
            s == scope
                && g == generation
                && u64::from(chunk) < u64::from(start) + u64::from(span)
                && u64::from(start) < end
        }) {
            return Ok(true);
        }
        let Some(blocks) = self.data.get(&(scope, generation)) else {
            return Ok(false);
        };
        let upper = if end == u64::from(u32::MAX) + 1 {
            Bound::Unbounded
        } else {
            Bound::Excluded(end as u32)
        };
        Ok(blocks
            .range((Bound::Included(chunk), upper))
            .next()
            .is_some())
    }
}
