//! One-cycle provenance join. Ordinary capture is log-only; it must not load
//! all historical bodies. Certificates contribute their canonical initial refs,
//! and an uncopied source is bound only when selected and validated by caller.
//! Neither this derived RAM context nor its serial floors authorize retirement.

use super::{
    GcCopyCertificate, GcCopyOriginIndex, GcCopyProvenance, GcCopyScope, GcObjectRecordRef,
};
use crate::prelude::*;
use crate::runtime::vm::block_region::{
    OrdinaryCopyOrigin, SelectedCopyMetadata, ValidatedControlBundle,
};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

#[path = "initialization.rs"]
mod initialization;
pub(crate) use initialization::{CapturedCopyContext, GcCopyContextCaptureCursor};

/// Vector positions are global region indices, including empty regions.
pub(crate) type OrdinaryCopyOriginMaps = Vec<BTreeMap<(u64, u32), OrdinaryCopyOrigin>>;

#[derive(Debug)]
pub(crate) struct GcCopyContext {
    ordinary: OrdinaryCopyOriginMaps,
    copies: GcCopyOriginIndex,
}

impl GcCopyContext {
    /// Drain one ordinary entry, empty regional map, or provenance index entry.
    /// Once disposal starts this owner must never supply provenance again.
    /// Removing only the last empty region avoids a whole-cohort Vec shift.
    pub(crate) fn discard_one(&mut self) -> bool {
        if let Some(region) = self.ordinary.last_mut() {
            if region.pop_first().is_none() {
                self.ordinary.pop();
            }
            return true;
        }
        self.copies.discard_one()
    }

    /// Join exactly the selected authority's opaque carried proofs with its
    /// authenticated uncovered suffix. Neither an absent predecessor nor an
    /// absent ordinary LP is replaced by an invented ordinary publication.
    pub(crate) fn from_selected_scans(
        selected: &ValidatedControlBundle,
        metadata: SelectedCopyMetadata,
    ) -> Result<Self> {
        let (ordinary, carried, mut committed) = metadata.into_parts();
        for witness in carried {
            ensure!(
                witness.batch() == selected.id(),
                "GC copy context witness belongs to another selected batch"
            );
            committed.push(*witness.certificate());
        }
        committed.sort_by_key(|c| (GcCopyScope::of(c.expected), c.serial));
        let mut context = Self::from_scans(ordinary, committed)?;
        for floor in selected.floors() {
            context.observe_serial_floor(
                GcCopyScope {
                    incarnation_high: floor.scope.incarnation_high,
                    incarnation_low: floor.scope.incarnation_low,
                    region: floor.scope.region,
                },
                floor
                    .next_copy_serial
                    .checked_sub(1)
                    .context("selected GC copy serial floor is zero")?,
            )?;
        }
        Ok(context)
    }

    /// Caller supplies complete, stable ordinary scans and certificates whose
    /// committed LP/envelope/scope the scanner has already validated. Order
    /// must increase per object's retained chain, apart from exact replays.
    /// Missing predecessors are identities, never physical read requests.
    pub(crate) fn from_scans(
        ordinary: OrdinaryCopyOriginMaps,
        committed: Vec<GcCopyCertificate>,
    ) -> Result<Self> {
        // Ordinary identity is global across the cohort. This check must run
        // even with no certificates, and before selecting any live source.
        // Borrow the existing entries; do not clone the canonical maps.
        let mut global = BTreeMap::new();
        for region in &ordinary {
            for (&key, origin) in region {
                if let Some(previous) = global.insert(key, origin) {
                    ensure!(
                        previous == origin,
                        "distinct committed ordinary origins for object {} version {}",
                        key.0,
                        key.1
                    );
                }
            }
        }
        drop(global);
        let mut context = Self {
            ordinary,
            copies: GcCopyOriginIndex::new(),
        };
        for certificate in committed {
            context.note_committed(certificate)?;
        }
        Ok(context)
    }

    /// `expected` and its outer kind must already be validated against the
    /// selected current body. No backend read occurs here. An existing binding
    /// to a different physical source is an error, never an ordinary fallback.
    pub(crate) fn prepare_source(
        &mut self,
        expected: GcObjectRecordRef,
        kind: u32,
    ) -> Result<GcCopyProvenance> {
        if let Some((bound_kind, provenance)) = self.copies.maybe_lookup(expected)? {
            ensure!(bound_kind == kind, "GC copy selected source kind mismatch");
            return Ok(provenance);
        }
        let raw = self
            .ordinary_for(expected)?
            .context("selected uncopied source has no ordinary publication")?;
        let origin = raw.bind(expected, kind)?;
        self.copies.bind_ordinary(kind, origin)?;
        self.copies.lookup(expected)
    }

    /// Call ONLY after acknowledgment of the exact certificate's durable
    /// append. On an uncertain append, discard/rebuild this context under held
    /// admission; do not guess whether the old or replacement source won.
    pub(crate) fn note_committed(&mut self, certificate: GcCopyCertificate) -> Result<()> {
        certificate.validate()?;
        if let Some(raw) = self.ordinary_for(certificate.origin.initial)? {
            ensure!(
                raw.bind(certificate.origin.initial, certificate.kind)? == certificate.origin,
                "GC copy certificate differs from retained ordinary origin"
            );
        }
        // An absent ordinary entry is not synthesized by reading an old body.
        // Completeness of supplied scans and any future certified prefix cut
        // remain scanner/caller obligations, not authority supplied by this join.
        self.copies.admit_committed(certificate)
    }

    /// Already committed evidence, unchanged in every field. This neither
    /// validates body bytes nor converts an ordinary source into a copy proof.
    pub(crate) fn committed_current_copy(
        &self,
        expected: GcObjectRecordRef,
        kind: u32,
    ) -> Result<Option<GcCopyCertificate>> {
        self.copies.committed_current_copy(expected, kind)
    }

    pub(crate) fn max_serial(&self, scope: GcCopyScope) -> u64 {
        self.copies.max_serial(scope)
    }

    /// Caller establishes this floor from durable evidence, not an append guess.
    pub(crate) fn observe_serial_floor(&mut self, scope: GcCopyScope, floor: u64) -> Result<()> {
        self.copies.observe_serial_floor(scope, floor)
    }

    fn ordinary_for(&self, source: GcObjectRecordRef) -> Result<Option<OrdinaryCopyOrigin>> {
        let region = self
            .ordinary
            .get(source.region as usize)
            .context("GC copy source region absent from ordinary capture")?;
        Ok(region.get(&(source.object, source.version)).copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::vm::TxLogEntry;
    use crate::runtime::vm::block_region::{
        FileBackedMemoryBlockRegion, capture_copy_origins, discover_streams,
    };

    // A real committed log with an intentionally unreadable original source.
    // Only capture touches this mapping; all subsequent context calls are pure.
    fn fixture() -> (OrdinaryCopyOriginMaps, GcCopyCertificate) {
        let dir = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("context-origins"), 32)
                .unwrap();
        let stream = region.alloc_stream(3).unwrap();
        let initial_block = u32::MAX - 1;
        let mut entry = TxLogEntry::new((6u64 << 60) | 42, 7, (8 << 1) | 1, initial_block, 32);
        entry.set_data_block_generation(3).unwrap();
        entry.seal_crc32();
        region.append_log_entry(stream, entry).unwrap();
        let view = region.view();
        let incarnation = view.storage_incarnation().unwrap();
        let ordinary = capture_copy_origins(&view, 0, &discover_streams(&view).unwrap()).unwrap();
        let initial = GcObjectRecordRef {
            incarnation_high: incarnation.high,
            incarnation_low: incarnation.low,
            region: 0,
            chunk: initial_block,
            block: initial_block,
            generation: 3,
            offset: 32,
            len: 64,
            object: 42,
            version: 7,
            layout: 19,
            checksum: 1234,
        };
        let origin = ordinary[&(42, 7)].bind(initial, 6).unwrap();
        let certificate =
            super::super::certificate::selected_certificate_for_test(GcCopyCertificate {
                serial: 3,
                epoch: 5,
                predecessor_serial: 0,
                kind: 6,
                origin,
                expected: initial,
                replacement: GcObjectRecordRef {
                    chunk: 20,
                    block: 20,
                    ..initial
                },
            });
        (vec![ordinary], certificate)
    }

    fn next(a: GcCopyCertificate) -> GcCopyCertificate {
        GcCopyCertificate {
            serial: 19,
            predecessor_serial: a.serial,
            expected: a.replacement,
            replacement: GcObjectRecordRef {
                chunk: 30,
                block: 30,
                ..a.replacement
            },
            ..a
        }
    }

    #[test]
    fn binds_only_selected_uncopied_source_and_checks_kind() {
        let (ordinary, a) = fixture();
        let mut context = GcCopyContext::from_scans(ordinary, vec![]).unwrap();
        assert!(context.prepare_source(a.expected, 7).is_err());
        let provenance = context.prepare_source(a.expected, 6).unwrap();
        assert_eq!(provenance.origin, a.origin);
        assert_eq!(provenance.predecessor_serial, 0);
        assert!(context.prepare_source(a.expected, 7).is_err());
        assert_eq!(context.prepare_source(a.expected, 6).unwrap(), provenance);
        assert_eq!(context.max_serial(GcCopyScope::of(a.expected)), 0);
    }

    #[test]
    fn copied_suffix_joins_retired_initial_without_body_reads_or_stale_fallback() {
        let (ordinary, a) = fixture();
        let b = next(a);
        if cfg!(feature = "transaction-address-offset") {
            assert!(GcCopyContext::from_scans(ordinary.clone(), vec![b]).is_err());
            let mut context = GcCopyContext::from_scans(ordinary, vec![a]).unwrap();
            assert_eq!(
                context.prepare_source(a.expected, 6).unwrap().origin,
                a.origin
            );
            assert_eq!(
                context
                    .prepare_source(a.expected, 6)
                    .unwrap()
                    .predecessor_serial,
                a.serial
            );
            assert!(context.prepare_source(a.expected, 7).is_err());
            return;
        }
        let mut context = GcCopyContext::from_scans(ordinary, vec![b]).unwrap();
        assert_eq!(
            context.prepare_source(b.replacement, 6).unwrap(),
            GcCopyProvenance {
                origin: a.origin,
                predecessor_serial: 19,
            }
        );
        // Raw ordinary metadata exists, but cannot resurrect this stale source.
        assert!(context.prepare_source(a.expected, 6).is_err());
        assert!(context.prepare_source(a.replacement, 6).is_err());
        assert!(context.prepare_source(b.replacement, 7).is_err());
    }

    #[test]
    fn retained_ordinary_origin_and_kind_conflicts_reject_constructor() {
        let (ordinary, a) = fixture();
        let mut bad = a;
        bad.origin.publication_ordinal += 1;
        assert!(GcCopyContext::from_scans(ordinary.clone(), vec![bad]).is_err());
        let mut bad = a;
        bad.kind = 7;
        assert!(GcCopyContext::from_scans(ordinary.clone(), vec![bad]).is_err());
        let mut bad = a;
        bad.origin.initial.generation += 1;
        bad.expected = bad.origin.initial;
        assert!(GcCopyContext::from_scans(ordinary, vec![bad]).is_err());
    }

    #[test]
    fn note_committed_moves_current_and_rejects_conflicts_atomically() {
        let (ordinary, a) = fixture();
        let mut context = GcCopyContext::from_scans(ordinary, vec![]).unwrap();
        context.prepare_source(a.expected, 6).unwrap();
        context.note_committed(a).unwrap();
        let b = next(a);
        let mut bad = b;
        bad.origin.final_log_entry += 1;
        assert!(context.note_committed(bad).is_err());
        assert_eq!(context.max_serial(GcCopyScope::of(a.expected)), 3);
        assert_eq!(
            context
                .prepare_source(a.replacement, 6)
                .unwrap()
                .predecessor_serial,
            3
        );
        if cfg!(feature = "transaction-address-offset") {
            let before = format!("{context:?}");
            assert!(context.note_committed(b).is_err());
            assert_eq!(format!("{context:?}"), before);
            context.note_committed(a).unwrap();
            assert_eq!(
                context
                    .prepare_source(a.expected, 6)
                    .unwrap()
                    .predecessor_serial,
                a.serial
            );
            return;
        }
        context.note_committed(b).unwrap();
        context.note_committed(a).unwrap();
        assert_eq!(
            context
                .prepare_source(b.replacement, 6)
                .unwrap()
                .predecessor_serial,
            19
        );
        assert!(context.prepare_source(a.expected, 6).is_err());
    }

    #[test]
    fn missing_uncopied_origin_and_unmapped_region_are_errors() {
        let (ordinary, a) = fixture();
        let mut context = GcCopyContext::from_scans(vec![BTreeMap::new()], vec![]).unwrap();
        assert!(context.prepare_source(a.expected, 6).is_err());
        let mut wrong_region = a.expected;
        wrong_region.region = 1;
        assert!(context.prepare_source(wrong_region, 6).is_err());
        assert!(GcCopyContext::from_scans(vec![], vec![a]).is_err());
        let mut context = GcCopyContext::from_scans(ordinary, vec![]).unwrap();
        let mut wrong_scope = a.expected;
        wrong_scope.incarnation_high ^= 1;
        assert!(context.prepare_source(wrong_scope, 6).is_err());
    }

    #[test]
    fn certificates_can_supply_initial_identity_without_retained_ordinary_body() {
        let (_, a) = fixture();
        let mut context = GcCopyContext::from_scans(vec![BTreeMap::new()], vec![a]).unwrap();
        assert_eq!(
            context.prepare_source(a.replacement, 6).unwrap().origin,
            a.origin
        );
        let scope = GcCopyScope::of(a.expected);
        context.observe_serial_floor(scope, 99).unwrap();
        assert_eq!(context.max_serial(scope), 99);
        if cfg!(feature = "transaction-address-offset") {
            assert_eq!(
                context.prepare_source(a.expected, 6).unwrap().origin,
                a.origin
            );
            let mut stale = a.expected;
            stale.generation += 1;
            assert!(context.prepare_source(stale, 6).is_err());
        } else {
            assert!(context.prepare_source(a.expected, 6).is_err());
        }
    }

    #[test]
    fn constructor_rejects_retained_internal_gap() {
        let (ordinary, a) = fixture();
        let b = next(a);
        let c = GcCopyCertificate {
            serial: 37,
            predecessor_serial: b.serial,
            expected: b.replacement,
            replacement: GcObjectRecordRef {
                chunk: 40,
                block: 40,
                ..b.replacement
            },
            ..b
        };
        assert!(GcCopyContext::from_scans(ordinary.clone(), vec![a, c]).is_err());
        if cfg!(feature = "transaction-address-offset") {
            assert!(GcCopyContext::from_scans(ordinary.clone(), vec![a, b, c]).is_err());
            let mut valid = GcCopyContext::from_scans(ordinary, vec![a, a]).unwrap();
            assert_eq!(
                valid.prepare_source(a.expected, a.kind).unwrap().origin,
                a.origin
            );
            assert_eq!(valid.max_serial(GcCopyScope::of(a.expected)), a.serial);
        } else {
            assert!(GcCopyContext::from_scans(ordinary, vec![a, b, c]).is_ok());
        }
    }

    /// Two independent real storage incarnations publish the same logical
    /// version. No certificate exists to trigger a later binding check; neither
    /// publication can disappear merely because liveness selected the other.
    #[test]
    fn real_cross_region_ordinary_conflict_rejects_without_any_certificates() {
        fn capture(region_index: u32, object: u64) -> BTreeMap<(u64, u32), OrdinaryCopyOrigin> {
            let directory = tempfile::tempdir().unwrap();
            let mut region = FileBackedMemoryBlockRegion::create_for_test(
                &directory.path().join("ordinary-no-copy"),
                32,
            )
            .unwrap();
            let mut entry =
                TxLogEntry::new((6u64 << 60) | object, 7, (8 << 1) | 1, u32::MAX - 1, 32);
            entry.set_data_block_generation(3).unwrap();
            entry.seal_crc32();
            let stream = region.stream_cursor(3);
            let block = region.append_log_entry(stream, entry).unwrap();
            region.flush_log_block(block).unwrap();
            region.fence().unwrap();
            capture_copy_origins(
                &region.view(),
                region_index,
                &discover_streams(&region.view()).unwrap(),
            )
            .unwrap()
        }
        let first = capture(0, 42);
        let second = capture(1, 42);
        assert_ne!(first[&(42, 7)], second[&(42, 7)]);
        let error = GcCopyContext::from_scans(vec![first.clone(), second], vec![]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("distinct committed ordinary origins for object 42 version 7")
        );
        // Region membership itself is not an error: distinct logical objects
        // in independent mapped slots remain valid metadata-only input.
        GcCopyContext::from_scans(vec![first, capture(1, 43)], vec![]).unwrap();
    }
}
