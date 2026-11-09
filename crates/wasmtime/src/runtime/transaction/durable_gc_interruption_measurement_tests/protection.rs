//! Observation-only accounting; not retirement authority or a durable log.
//!
//! Parent integration: add `mod protection;` beside `mod history`. Capture under
//! one quiescent admission cut, scanning all native object and metadata chunks.
//! For each record, supply current/E/closure evidence and the *existing*
//! retirement predicate's result. For each extent, supply backend eligibility,
//! surviving log/control/recovery dependencies, and source/reader protections.
//! `source_span_is_pinned` is a read-only source probe under exclusive pending
//! GC; never use `try_begin` to measure (it creates a retirement intent).
//! Object identity retention conservatively protects every physical version;
//! copy-stream recovery fences and surviving log pointers remain independent.
//! Until all those captures exist, leave the corresponding scope flags false.
//! Empty reason sets alone never prove garbage. No native WasmGC changes.

use std::collections::{BTreeMap, BTreeSet};
use std::vec::Vec;

type Check<T> = Result<T, &'static str>;

/// Native physical identity. Generation distinguishes final reuse; incarnation
/// distinguishes files. Offsets/lengths include the native record framing.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct ExtentId {
    pub incarnation: (u64, u64),
    pub region: u32,
    pub chunk: u32,
    pub generation: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct ImageId {
    pub extent: ExtentId,
    pub offset: u64,
    pub bytes: u64,
    /// Validated immutable image digest, not logical object identity. Capture
    /// must reject physical aliasing even if two digests differ.
    pub digest: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Reason {
    Current,
    EpochE,
    ObjectBody,
    Dependency,
    Control,
    Recovery,
    Source,
    Reader,
    IdentityFence,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Scope {
    pub physical_inventory: bool,
    pub object_bodies: bool,
    pub current: bool,
    pub epoch_e: bool,
    pub dependencies: bool,
    pub control: bool,
    pub recovery: bool,
    pub sources: bool,
    pub readers: bool,
    pub retirement_predicates: bool,
}

impl Scope {
    pub fn complete(self) -> bool {
        self.physical_inventory
            && self.object_bodies
            && self.current
            && self.epoch_e
            && self.dependencies
            && self.control
            && self.recovery
            && self.sources
            && self.readers
            && self.retirement_predicates
    }
}

#[derive(Clone, Debug)]
pub(super) struct Record {
    pub id: ImageId,
    /// Logical causes, including E separately from current. These may overlap.
    pub reasons: BTreeSet<Reason>,
    /// True only from completed existing liveness/dependency evidence.
    pub proven_obsolete: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Extent {
    pub id: ExtentId,
    pub bytes: u64,
    pub header_bytes: u64,
    pub padding_bytes: u64,
    /// Unparsed residual bytes are protected/unknown, never padding.
    pub unknown_bytes: u64,
    pub records: Vec<Record>,
    /// Whole-chunk fences; source probes must consider overlapping physical
    /// spans even when the guard's generation differs from this extent's.
    pub fences: BTreeSet<Reason>,
    /// Read-only result of existing backend retirement eligibility checks.
    /// This is not permission to retire and is invalid after admission ends.
    pub retirement_eligible: Option<bool>,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Totals {
    pub physical_bytes: u64,
    pub record_bytes: u64,
    pub header_bytes: u64,
    pub padding_bytes: u64,
    pub unknown_bytes: u64,
    // Disjoint partition of record_bytes:
    pub directly_protected_record_bytes: u64,
    pub obsolete_but_protected_record_bytes: u64,
    pub unknown_record_bytes: u64,
    pub reclaimable_record_bytes: u64,
    /// Whole native extents only, including headers and padding. A dead record
    /// sharing a live chunk contributes no reclaimable physical extent bytes.
    pub reclaimable_extent_bytes: u64,
    pub reclaimable_extents: u64,
    /// Overlapping sets, deliberately NOT summable to the union totals.
    pub record_bytes_by_reason: BTreeMap<Reason, u64>,
}

fn add(to: &mut u64, n: u64) -> Check<()> {
    *to = to.checked_add(n).ok_or("measurement counter overflow")?;
    Ok(())
}

pub(super) fn measure(scope: Scope, extents: &[Extent]) -> Check<Totals> {
    let mut totals = Totals::default();
    let mut seen = BTreeSet::new();
    for extent in extents {
        if !seen.insert(extent.id) {
            return Err("duplicate native extent");
        }
        let mut ranges = Vec::new();
        let mut accounted = extent.header_bytes;
        add(&mut accounted, extent.padding_bytes)?;
        add(&mut accounted, extent.unknown_bytes)?;
        let mut all_obsolete = true;
        let mut unknown = !scope.complete() || extent.unknown_bytes != 0;
        for record in &extent.records {
            if record.id.extent != extent.id || record.id.bytes == 0 {
                return Err("invalid record extent identity");
            }
            let end = record
                .id
                .offset
                .checked_add(record.id.bytes)
                .ok_or("record overflow")?;
            if record.id.offset < extent.header_bytes || end > extent.bytes {
                return Err("record outside native extent");
            }
            ranges.push((record.id.offset, end));
            add(&mut accounted, record.id.bytes)?;
            add(&mut totals.record_bytes, record.id.bytes)?;
            let live = record.reasons.iter().any(|r| {
                matches!(
                    r,
                    Reason::Current | Reason::EpochE | Reason::ObjectBody | Reason::Dependency
                )
            });
            if live && record.proven_obsolete {
                return Err("live record marked obsolete");
            }
            let mut reasons = record.reasons.clone();
            reasons.extend(extent.fences.iter().copied());
            let record_unknown = !scope.complete()
                || reasons.contains(&Reason::Unknown)
                || (!live && !record.proven_obsolete);
            if record_unknown {
                reasons.insert(Reason::Unknown);
            }
            for reason in &reasons {
                add(
                    totals.record_bytes_by_reason.entry(*reason).or_default(),
                    record.id.bytes,
                )?;
            }
            let target = if live {
                &mut totals.directly_protected_record_bytes
            } else if record_unknown {
                &mut totals.unknown_record_bytes
            } else if !reasons.is_empty() {
                &mut totals.obsolete_but_protected_record_bytes
            } else {
                &mut totals.reclaimable_record_bytes
            };
            add(target, record.id.bytes)?;
            all_obsolete &= record.proven_obsolete;
            unknown |= record_unknown;
        }
        ranges.sort_unstable();
        if ranges.windows(2).any(|p| p[0].1 > p[1].0) {
            return Err("overlapping physical images");
        }
        if accounted != extent.bytes {
            return Err("native extent accounting does not balance");
        }
        add(&mut totals.physical_bytes, extent.bytes)?;
        add(&mut totals.header_bytes, extent.header_bytes)?;
        add(&mut totals.padding_bytes, extent.padding_bytes)?;
        add(&mut totals.unknown_bytes, extent.unknown_bytes)?;
        if !unknown
            && all_obsolete
            && extent.fences.is_empty()
            && extent.retirement_eligible == Some(true)
        {
            add(&mut totals.reclaimable_extent_bytes, extent.bytes)?;
            add(&mut totals.reclaimable_extents, 1)?;
        }
    }
    Ok(totals)
}

/// Snapshot of immutable validated resident images AND independently validated
/// publication identities. A failed API result does not imply unpublished.
#[derive(Default)]
pub(super) struct AttemptSnapshot {
    pub images: BTreeSet<ImageId>,
    pub published: BTreeSet<ImageId>,
    pub inventory_complete: bool,
    pub publications_complete: bool,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct AttemptDelta {
    pub produced_bytes: u64,
    pub produced_published_bytes: u64,
    pub produced_unpublished_bytes: u64,
    pub produced_publication_unknown_bytes: u64,
    pub preexisting_newly_published_bytes: u64,
    pub disappeared_bytes: u64,
    pub exact: bool,
}

/// Only for an isolated failed call with no other writer, retirement, or reuse
/// between cuts. A resident before/after difference cannot count transient
/// images created and removed inside the call. The caller must establish that
/// the path is append-only; otherwise this reports a lower bound (`exact=false`).
/// Published bytes after error are acknowledgment-loss candidates, not waste.
/// Unpublished bytes are not thereby reclaimable. No second durable log.
pub(super) fn failed_attempt(
    before: &AttemptSnapshot,
    after: &AttemptSnapshot,
    isolated_append_only: bool,
) -> Check<AttemptDelta> {
    if !before.published.is_subset(&before.images) || !after.published.is_subset(&after.images) {
        return Err("publication outside resident snapshot");
    }
    // Compare physical identities, never infer new production from an altered
    // digest/length at an already resident address in the same generation.
    let mut addresses = BTreeMap::new();
    for id in before.images.iter().chain(after.images.iter()) {
        if id.bytes == 0 || id.offset.checked_add(id.bytes).is_none() {
            return Err("invalid attempt image bounds");
        }
        if let Some(previous) = addresses.insert((id.extent, id.offset), *id) {
            if previous != *id {
                return Err("attempt image changed within one physical generation");
            }
        }
    }
    let mut previous: Option<ImageId> = None;
    for id in addresses.values().copied() {
        if let Some(old) = previous {
            if old.extent == id.extent && old.offset + old.bytes > id.offset {
                return Err("overlapping attempt images");
            }
        }
        previous = Some(id);
    }
    let mut result = AttemptDelta::default();
    for id in after.images.difference(&before.images) {
        add(&mut result.produced_bytes, id.bytes)?;
        let target = if after.published.contains(id) {
            &mut result.produced_published_bytes
        } else if after.publications_complete {
            &mut result.produced_unpublished_bytes
        } else {
            &mut result.produced_publication_unknown_bytes
        };
        add(target, id.bytes)?;
    }
    for id in after.published.difference(&before.published) {
        if before.images.contains(id) {
            add(&mut result.preexisting_newly_published_bytes, id.bytes)?;
        }
    }
    for id in before.images.difference(&after.images) {
        add(&mut result.disappeared_bytes, id.bytes)?;
    }
    result.exact = isolated_append_only
        && before.inventory_complete
        && after.inventory_complete
        && before.publications_complete
        && after.publications_complete
        && result.disappeared_bytes == 0;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scope() -> Scope {
        Scope {
            physical_inventory: true,
            object_bodies: true,
            current: true,
            epoch_e: true,
            dependencies: true,
            control: true,
            recovery: true,
            sources: true,
            readers: true,
            retirement_predicates: true,
        }
    }
    fn extent() -> Extent {
        let id = ExtentId {
            incarnation: (1, 2),
            region: 0,
            chunk: 8,
            generation: 3,
        };
        Extent {
            id,
            bytes: 256,
            header_bytes: 32,
            padding_bytes: 96,
            unknown_bytes: 0,
            records: [32, 96]
                .into_iter()
                .map(|offset| Record {
                    id: ImageId {
                        extent: id,
                        offset,
                        bytes: 64,
                        digest: offset,
                    },
                    reasons: BTreeSet::new(),
                    proven_obsolete: true,
                })
                .collect(),
            fences: BTreeSet::new(),
            retirement_eligible: Some(true),
        }
    }
    #[test]
    fn shared_chunk_current_and_epoch_are_not_extent_garbage() {
        for reason in [
            Reason::Current,
            Reason::EpochE,
            Reason::Dependency,
            Reason::ObjectBody,
        ] {
            let mut e = extent();
            e.records[0].proven_obsolete = false;
            e.records[0].reasons.insert(reason);
            let t = measure(scope(), &[e]).unwrap();
            assert_eq!(t.directly_protected_record_bytes, 64);
            assert_eq!(t.reclaimable_record_bytes, 64);
            assert_eq!(t.reclaimable_extent_bytes, 0);
        }
    }
    #[test]
    fn dead_records_remain_pinned_until_all_fences_release() {
        let mut e = extent();
        e.fences.extend([
            Reason::Source,
            Reason::Reader,
            Reason::Recovery,
            Reason::Control,
            Reason::IdentityFence,
        ]);
        let t = measure(scope(), &[e.clone()]).unwrap();
        assert_eq!(t.obsolete_but_protected_record_bytes, 128);
        assert_eq!(t.record_bytes_by_reason[&Reason::Source], 128);
        assert_eq!(t.record_bytes_by_reason[&Reason::Reader], 128);
        assert_eq!(t.reclaimable_extent_bytes, 0);
        e.fences.clear();
        assert_eq!(
            measure(scope(), &[e.clone()])
                .unwrap()
                .reclaimable_extent_bytes,
            256
        );
        // Reuse has a different physical generation, even at the same address.
        let old = e.records[0].id;
        e.id.generation += 1;
        for r in &mut e.records {
            r.id.extent = e.id;
        }
        assert_ne!(old, e.records[0].id);
    }
    #[test]
    fn unreferenced_is_unknown_and_missing_scope_prevents_exactness() {
        let mut e = extent();
        e.records[0].proven_obsolete = false;
        assert_eq!(
            measure(scope(), &[e.clone()]).unwrap().unknown_record_bytes,
            64
        );
        let t = measure(Scope::default(), &[e]).unwrap();
        assert_eq!(t.unknown_record_bytes, 128);
        assert_eq!(t.reclaimable_extent_bytes, 0);
    }
    #[test]
    fn backend_refusal_and_unknown_residual_prevent_extent_reclaim() {
        let mut e = extent();
        e.retirement_eligible = Some(false);
        assert_eq!(
            measure(scope(), &[e.clone()])
                .unwrap()
                .reclaimable_extent_bytes,
            0
        );
        e.retirement_eligible = Some(true);
        e.padding_bytes -= 8;
        e.unknown_bytes = 8;
        assert_eq!(measure(scope(), &[e]).unwrap().reclaimable_extent_bytes, 0);
    }
    #[test]
    fn rejects_aliases_and_unbalanced_inventory() {
        let mut e = extent();
        e.records[1].id.offset = 32;
        assert!(measure(scope(), &[e]).is_err());
        let mut e = extent();
        e.padding_bytes += 1;
        assert!(measure(scope(), &[e]).is_err());
    }
    #[test]
    fn failed_call_separates_ack_loss_preexisting_and_unpublished() {
        let e = extent();
        let a = e.records[0].id;
        let b = e.records[1].id;
        let mut c = b;
        c.extent.generation += 1;
        let before = AttemptSnapshot {
            images: [a].into(),
            published: BTreeSet::new(),
            inventory_complete: true,
            publications_complete: true,
        };
        let mut after = AttemptSnapshot {
            images: [a, b, c].into(),
            published: [a, b].into(),
            inventory_complete: true,
            publications_complete: true,
        };
        let d = failed_attempt(&before, &after, true).unwrap();
        assert!(d.exact);
        assert_eq!(d.produced_bytes, 128);
        assert_eq!(d.produced_published_bytes, 64);
        assert_eq!(d.produced_unpublished_bytes, 64);
        assert_eq!(d.preexisting_newly_published_bytes, 64);
        after.publications_complete = false;
        let d = failed_attempt(&before, &after, true).unwrap();
        assert!(!d.exact);
        assert_eq!(d.produced_publication_unknown_bytes, 64);
        assert!(!failed_attempt(&before, &after, false).unwrap().exact);
    }
    #[test]
    fn failed_attempt_rejects_same_generation_mutation_and_detects_disappearance() {
        let a = extent().records[0].id;
        let before = AttemptSnapshot {
            images: [a].into(),
            published: BTreeSet::new(),
            inventory_complete: true,
            publications_complete: true,
        };
        let mut changed = a;
        changed.digest += 1;
        let mut after = AttemptSnapshot {
            images: [changed].into(),
            published: BTreeSet::new(),
            inventory_complete: true,
            publications_complete: true,
        };
        assert!(failed_attempt(&before, &after, true).is_err());
        after.images.clear();
        let d = failed_attempt(&before, &after, true).unwrap();
        assert!(!d.exact);
        assert_eq!(d.disappeared_bytes, 64);
    }
}
