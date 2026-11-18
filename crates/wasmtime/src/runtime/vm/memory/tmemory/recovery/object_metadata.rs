//! Committed object metadata and root-driven materialization.
//!
//! Active replay still retains ordinary LPs. Inactive candidate APIs accept
//! certificate-only evidence solely through opaque selected-control witnesses.
//! Root/layout authority and production recovery activation belong to callers.
//! Callers hold admission and keep all source regions stable until the complete
//! traced table has been installed.

use super::relocations::ObjectCandidate;
use super::*;
use crate::runtime::transaction::ObjectTable;
use crate::runtime::vm::block_region::MappedGcReadBackend;

#[cfg(feature = "transaction-address-offset")]
mod direct_chain;

#[derive(Debug)]
pub(super) struct ObjectRegion {
    pub(super) index: u32,
    pub(super) byte_base: usize,
    pub(super) reader: Option<MappedGcReadBackend>,
    candidates: Vec<ObjectCandidate>,
}

/// Scan-derived RAM state. Dead candidates remain metadata, never loaded bodies.
#[derive(Debug, Default)]
pub(crate) struct RecoveredObjectMetadata {
    pub(super) regions: Vec<ObjectRegion>,
}

impl RecoveredObjectMetadata {
    pub(super) fn from_region(
        view: &BlockRegionBackendView<'_>,
        index: u32,
        candidates: Vec<ObjectCandidate>,
    ) -> Result<Self> {
        let reader = if view.mapped_region_source().is_some() {
            Some(MappedGcReadBackend::from_view(view)?)
        } else {
            None
        };
        Ok(Self {
            regions: vec![ObjectRegion {
                index,
                byte_base: 0,
                reader,
                candidates,
            }],
        })
    }

    pub(super) fn append_region_set(
        &mut self,
        other: Self,
        global_index: u32,
        byte_base: usize,
    ) -> Result<()> {
        for mut region in other.regions {
            ensure!(
                region.index == global_index,
                "object metadata region index mismatch"
            );
            region.byte_base = region
                .byte_base
                .checked_add(byte_base)
                .context("object metadata composite offset overflow")?;
            self.regions.push(region);
        }
        Ok(())
    }

    /// Includes every committed version, before selection or liveness filtering.
    /// This also validates cross-region ordinary conflicts in older versions.
    fn groups(&self) -> Result<BTreeMap<(u64, u32), (usize, &ObjectCandidate)>> {
        super::relocations::validate_candidate_certificates(
            self.regions
                .iter()
                .flat_map(|region| region.candidates.iter()),
        )?;
        let mut groups: BTreeMap<(u64, u32), (usize, &ObjectCandidate)> = BTreeMap::new();
        for (region_index, region) in self.regions.iter().enumerate() {
            for candidate in &region.candidates {
                #[cfg(test)]
                crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                    crate::runtime::transaction::recovery_measurement::increment(
                        &mut n.candidate_visits,
                        valid,
                    )
                });
                ensure!(
                    candidate.region() == region.index,
                    "object candidate region mismatch"
                );
                let key = candidate.key()?;
                if let Some(&(previous_region, previous)) = groups.get(&key) {
                    let joined = previous.join(candidate)?;
                    let selected_region = if core::ptr::eq(joined, previous) {
                        previous_region
                    } else {
                        region_index
                    };
                    groups.insert(key, (selected_region, joined));
                } else {
                    groups.insert(key, (region_index, candidate));
                }
            }
        }
        Ok(groups)
    }

    pub(super) fn retained_reader(
        &self,
    ) -> Result<crate::runtime::transaction::persist::GcPageReader> {
        crate::runtime::transaction::persist::GcPageReader::from_mapped_regions(
            self.regions
                .iter()
                .map(|region| {
                    region
                        .reader
                        .clone()
                        .context("retained view requires mapped region")
                })
                .collect::<Result<_>>()?,
        )
    }

    /// Validate every canonical version before filtering by a retained cut.
    /// Keep eligible carried evidence even if its ordinary alias is outside the
    /// suffix: a selected C can have replaced that original LP completely.
    pub(super) fn retained_selected(
        &self,
        include: impl Fn(&ObjectCandidate) -> Result<bool>,
    ) -> Result<BTreeMap<u64, (usize, ObjectCandidate)>> {
        self.groups()?;
        let mut eligible = BTreeMap::<(u64, u32), (usize, ObjectCandidate)>::new();
        for (region_index, region) in self.regions.iter().enumerate() {
            for candidate in &region.candidates {
                #[cfg(test)]
                crate::runtime::transaction::recovery_measurement::native(|n, valid| {
                    crate::runtime::transaction::recovery_measurement::increment(
                        &mut n.candidate_visits,
                        valid,
                    )
                });
                if !include(candidate)? {
                    continue;
                }
                let key = candidate.key()?;
                let value = if let Some((old_region, old)) = eligible.get(&key) {
                    let chosen = *old.join(candidate)?;
                    (
                        if chosen == *candidate {
                            region_index
                        } else {
                            *old_region
                        },
                        chosen,
                    )
                } else {
                    (region_index, *candidate)
                };
                eligible.insert(key, value);
            }
        }
        let mut selected = BTreeMap::new();
        for ((object, _), candidate) in eligible {
            selected.insert(object, candidate);
        }
        Ok(selected)
    }

    pub(crate) fn committed_floors(&self) -> Result<(u64, BTreeMap<u64, u32>)> {
        let mut frontier = 0;
        let mut versions = BTreeMap::new();
        for ((object, version), _) in self.groups()? {
            frontier = frontier.max(
                object
                    .checked_add(1)
                    .context("committed object allocation frontier overflow")?,
            );
            versions
                .entry(object)
                .and_modify(|floor: &mut u32| *floor = (*floor).max(version))
                .or_insert(version);
        }
        Ok((frontier, versions))
    }

    pub(super) fn validate_global_origins(&self) -> Result<()> {
        self.groups().map(|_| ())
    }

    /// Explicit storage-parser diagnostics, never used by persistent admission.
    #[cfg(test)]
    pub(crate) fn materialize_for_diagnostics(
        &self,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<Vec<RecoveredObjectWinner>> {
        ensure!(
            self.regions.len() <= 1,
            "diagnostic view requires one region"
        );
        let mut selected = BTreeMap::new();
        for ((object, _), (_, candidate)) in self.groups()? {
            selected.insert(object, candidate);
        }
        selected
            .into_values()
            .map(|candidate| candidate.validate_materialize(view))
            .collect()
    }

    fn selected(&self) -> Result<BTreeMap<u64, (usize, &ObjectCandidate)>> {
        let mut selected = BTreeMap::new();
        for ((object, _), candidate) in self.groups()? {
            if !candidate.1.is_current_role() {
                continue;
            }
            // Highest committed version wins even if its backing is missing.
            selected.insert(object, candidate);
        }
        Ok(selected)
    }

    fn materialize_one(
        &self,
        region_index: usize,
        candidate: &ObjectCandidate,
    ) -> Result<RecoveredObjectWinner> {
        let region = &self.regions[region_index];
        let backend = region
            .reader
            .as_ref()
            .context("object record requires mapped recovery storage")?;
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
            crate::runtime::transaction::recovery_measurement::increment(
                &mut n.hydration_attempts,
                valid,
            )
        });
        let mut winner = candidate.validate_materialize(&BlockRegionBackendView::new(backend))?;
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
            crate::runtime::transaction::recovery_measurement::increment(
                &mut n.hydration_successes,
                valid,
            )
        });
        let block_base = u32::try_from(region.byte_base / BLOCK_SIZE)?;
        adjust_block_id(
            &mut winner.data_block,
            block_base,
            "object record composite block",
        )?;
        winner.data_record_offset = winner
            .data_record_offset
            .checked_add(region.byte_base)
            .context("object record composite offset overflow")?;
        Ok(winner)
    }

    /// Explicit caller-selected storage records, not a liveness traversal.
    /// Validate only the requested current candidates, without reading children
    /// or replacing the request with durable roots. Missing/corrupt requests fail.
    pub(crate) fn selected_identities(&self) -> Result<Vec<u64>> {
        Ok(self.selected()?.keys().copied().collect())
    }

    pub(crate) fn materialize_selected_records(
        &self,
        ids: &[u64],
    ) -> Result<Vec<RecoveredObjectWinner>> {
        let selected = self.selected()?;
        let mut records = BTreeMap::new();
        for &object in ids {
            if records.contains_key(&object) {
                continue;
            }
            let &(region_index, candidate) = selected
                .get(&object)
                .with_context(|| format!("missing requested committed object {object}"))?;
            let record = self
                .materialize_one(region_index, candidate)
                .with_context(|| format!("invalid requested object {object}"))?;
            records.insert(object, record);
        }
        Ok(records.into_values().collect())
    }

    /// Like `materialize_selected_records`, but skips identities whose selected
    /// body cannot be read (for example, its chunk was already retired). Only
    /// for nominating dead records: a skipped identity nominates nothing.
    pub(crate) fn materialize_present_selected_records(
        &self,
        ids: &[u64],
    ) -> Result<Vec<RecoveredObjectWinner>> {
        let selected = self.selected()?;
        let mut records = BTreeMap::new();
        for &object in ids {
            if records.contains_key(&object) {
                continue;
            }
            let Some(&(region_index, candidate)) = selected.get(&object) else {
                continue;
            };
            if let Ok(record) = self.materialize_one(region_index, candidate) {
                records.insert(object, record);
            }
        }
        Ok(records.into_values().collect())
    }

    pub(crate) fn materialize_reachable(
        &self,
        layouts: &TypeLayoutRegistry,
        roots: &[u64],
        composite_source: Option<&dyn MappedRegionSource>,
    ) -> Result<Vec<RecoveredObjectWinner>> {
        let selected = self.selected()?;
        let mut layout_table = ObjectTable::default();
        layout_table.install_recovered_type_layouts(layouts)?;
        // Deduplicate when scheduling, so shared edges cannot accumulate an
        // entry per edge while waiting for the same child to be visited.
        let mut discovered = BTreeSet::new();
        let mut pending = Vec::new();
        for &object in roots {
            if discovered.insert(object) {
                pending.push(object);
            }
        }
        let mut live = BTreeMap::new();
        while let Some(object) = pending.pop() {
            let &(region_index, candidate) = selected
                .get(&object)
                .with_context(|| format!("missing reachable committed object {object}"))?;
            let winner = self
                .materialize_one(region_index, candidate)
                .with_context(|| format!("invalid reachable object {object}"))?;
            let source =
                composite_source.context("reachable object has no mapped composite source")?;
            for child in ObjectTable::trace_recovered_winner_object_ids_mapped(
                &layout_table,
                &winner,
                source,
            )? {
                if discovered.insert(child.object_index) {
                    pending.push(child.object_index);
                }
            }
            live.insert(object, winner);
        }
        Ok(live.into_values().collect())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) mod carried_tests;
