//! Derived, one-cycle RAM provenance for physical copies; never durable authority.
//!
//! Callers supply verified ordinary bindings and ONLY committed certificates.
//! This index does not establish LP commitment, read source bytes, validate
//! backend generations, or authorize retirement of origins/logs/endpoints.
//! Admit certificates in increasing serial order per object/version. The first
//! retained certificate may begin a suffix; subsequent retained certificates
//! must be contiguous in that object's chain (serial numbers may be sparse).
//! RAM scales with bindings, retained certificates, and observed storage scopes.

use super::{GcCopyCertificate, GcObjectRecordRef, GcPublicationOrigin};
use crate::prelude::*;
use alloc::collections::BTreeMap;

/// Serial namespace shared by all objects in one physical storage region.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct GcCopyScope {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
}

impl GcCopyScope {
    pub(crate) fn of(source: GcObjectRecordRef) -> Self {
        Self {
            incarnation_high: source.incarnation_high,
            incarnation_low: source.incarnation_low,
            region: source.region,
        }
    }

    fn validate(self) -> Result<()> {
        ensure!(
            self.incarnation_high != 0 || self.incarnation_low != 0,
            "invalid GC copy serial scope"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GcCopyProvenance {
    pub(crate) origin: GcPublicationOrigin,
    /// Zero for an ordinary source; otherwise the current source's certificate.
    pub(crate) predecessor_serial: u64,
}

type ObjectKey = (GcCopyScope, u64, u32);

#[derive(Clone, Copy, Debug)]
struct Binding {
    origin: GcPublicationOrigin,
    kind: u32,
    current: GcObjectRecordRef,
    latest: Option<GcCopyCertificate>,
}

#[derive(Debug, Default)]
pub(crate) struct GcCopyOriginIndex {
    bindings: BTreeMap<ObjectKey, Binding>,
    // Retain exact admitted records so replay of an older certificate is
    // idempotent without rolling back the selected current source. Also catches
    // serial reuse by another object in this region/incarnation.
    certificates: BTreeMap<(GcCopyScope, u64), GcCopyCertificate>,
    // A retained suffix can precede observation of its predecessor. Keep the
    // reverse claim so a later conflicting predecessor cannot slip through.
    successors: BTreeMap<(GcCopyScope, u64), GcCopyCertificate>,
    serial_floors: BTreeMap<GcCopyScope, u64>,
}

impl GcCopyOriginIndex {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Release one fixed-size entry from scratch whose joins have completed.
    /// Once draining begins this index must not be used for further validation.
    pub(crate) fn discard_one(&mut self) -> bool {
        self.certificates.pop_first().is_some()
            || self.successors.pop_first().is_some()
            || self.bindings.pop_first().is_some()
            || self.serial_floors.pop_first().is_some()
    }

    /// An ordinary binding may be observed before or after its copy suffix.
    /// Matching a certificate's canonical initial source never resets current.
    pub(crate) fn bind_ordinary(&mut self, kind: u32, origin: GcPublicationOrigin) -> Result<()> {
        validate_binding(kind, origin)?;
        let key = object_key(origin.initial);
        if let Some(binding) = self.bindings.get(&key) {
            ensure!(
                binding.kind == kind && binding.origin == origin,
                "conflicting ordinary GC copy origin"
            );
        } else {
            self.bindings.insert(
                key,
                Binding {
                    origin,
                    kind,
                    current: origin.initial,
                    latest: None,
                },
            );
        }
        Ok(())
    }

    /// Caller has already established the exact certificate's committed LP.
    /// A nonzero predecessor on the first retained certificate is an identity,
    /// not a request to read a possibly retired predecessor or its body.
    pub(crate) fn admit_committed(&mut self, certificate: GcCopyCertificate) -> Result<()> {
        certificate.validate()?;
        validate_binding(certificate.kind, certificate.origin)?;
        let scope = GcCopyScope::of(certificate.expected);
        let serial_key = (scope, certificate.serial);
        if let Some(previous) = self.certificates.get(&serial_key) {
            ensure!(
                *previous == certificate,
                "conflicting GC copy certificate serial"
            );
            return Ok(());
        }
        if certificate.predecessor_serial != 0 {
            let predecessor_key = (scope, certificate.predecessor_serial);
            if let Some(previous) = self.certificates.get(&predecessor_key) {
                ensure_successor(*previous, certificate)?;
            }
            ensure!(
                !self.successors.contains_key(&predecessor_key),
                "forked GC copy predecessor claim"
            );
        }
        if let Some(successor) = self.successors.get(&serial_key) {
            ensure_successor(certificate, *successor)?;
        }
        let key = object_key(certificate.expected);
        if let Some(binding) = self.bindings.get(&key) {
            ensure!(
                binding.origin == certificate.origin && binding.kind == certificate.kind,
                "GC copy certificate changes immutable origin or kind"
            );
            if let Some(previous) = binding.latest {
                ensure!(
                    certificate.serial > previous.serial
                        && certificate.predecessor_serial == previous.serial
                        && certificate.expected == binding.current,
                    "stale, forked, or noncontiguous retained GC copy chain"
                );
            }
        }
        // All rejection paths precede mutation, including serial observation.
        self.certificates.insert(serial_key, certificate);
        if certificate.predecessor_serial != 0 {
            self.successors
                .insert((scope, certificate.predecessor_serial), certificate);
        }
        self.bindings.insert(
            key,
            Binding {
                origin: certificate.origin,
                kind: certificate.kind,
                current: certificate.replacement,
                latest: Some(certificate),
            },
        );
        let floor = self.serial_floors.entry(scope).or_default();
        *floor = (*floor).max(certificate.serial);
        Ok(())
    }

    /// Exact equality includes incarnation, generation, extent, and contents.
    /// An original/predecessor source is not interchangeable with current.
    pub(crate) fn lookup(&self, expected: GcObjectRecordRef) -> Result<GcCopyProvenance> {
        self.maybe_lookup(expected)?
            .map(|(_, provenance)| provenance)
            .context("GC copy source has no admitted origin")
    }

    /// Absence is scoped object/version absence ONLY. A stale physical source
    /// for an existing binding is an error and must never trigger ordinary bind.
    pub(crate) fn maybe_lookup(
        &self,
        expected: GcObjectRecordRef,
    ) -> Result<Option<(u32, GcCopyProvenance)>> {
        expected.validate()?;
        let Some(binding) = self.bindings.get(&object_key(expected)) else {
            return Ok(None);
        };
        ensure!(binding.current == expected, "GC copy source is not current");
        Ok(Some((
            binding.kind,
            GcCopyProvenance {
                origin: binding.origin,
                predecessor_serial: binding.latest.map_or(0, |certificate| certificate.serial),
            },
        )))
    }

    /// Return an already admitted committed copy only for this exact current
    /// source and kind. Ordinary bindings never become certificates here.
    /// The caller still validates the selected physical body before reuse.
    pub(crate) fn committed_current_copy(
        &self,
        expected: GcObjectRecordRef,
        kind: u32,
    ) -> Result<Option<GcCopyCertificate>> {
        expected.validate()?;
        let Some(binding) = self.bindings.get(&object_key(expected)) else {
            return Ok(None);
        };
        ensure!(
            binding.current == expected,
            "GC copy reuse source is not current"
        );
        ensure!(binding.kind == kind, "GC copy reuse source kind changed");
        Ok(binding.latest)
    }

    /// Maximum observed serial or caller-supplied durable floor in this scope.
    /// The publisher must checked-add one; this method never reserves a serial.
    pub(crate) fn max_serial(&self, scope: GcCopyScope) -> u64 {
        self.serial_floors.get(&scope).copied().unwrap_or(0)
    }

    /// Preserve an independently established floor even when older certificates
    /// have been trimmed. This does not admit any certificate or prove a source.
    pub(crate) fn observe_serial_floor(&mut self, scope: GcCopyScope, floor: u64) -> Result<()> {
        scope.validate()?;
        let previous = self.serial_floors.entry(scope).or_default();
        *previous = (*previous).max(floor);
        Ok(())
    }
}

fn ensure_successor(previous: GcCopyCertificate, next: GcCopyCertificate) -> Result<()> {
    ensure!(
        next.predecessor_serial == previous.serial
            && next.serial > previous.serial
            && next.origin == previous.origin
            && next.kind == previous.kind
            && next.expected == previous.replacement,
        "GC copy predecessor belongs to a different origin, kind, or source"
    );
    Ok(())
}

fn object_key(source: GcObjectRecordRef) -> ObjectKey {
    (GcCopyScope::of(source), source.object, source.version)
}

fn validate_binding(kind: u32, origin: GcPublicationOrigin) -> Result<()> {
    origin.initial.validate()?;
    ensure!(kind == 6 || kind == 7, "invalid GC copy origin kind");
    ensure!(
        origin.initial.object < 1u64 << 60 && origin.txid <= u32::MAX >> 1,
        "invalid GC copy ordinary publication identity"
    );
    // Ordinary log namespace; includes explicit rejection of retired formats.
    ensure!(
        origin.stream <= 0x3fff_ffff
            && crate::runtime::vm::block_region::is_application_log_stream(origin.stream),
        "GC copy origin is not an ordinary publication stream"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_reuse_preserves_exact_certificate_and_rejects_stale_sources() {
        let certificate = first();
        let mut index = GcCopyOriginIndex::new();
        index
            .bind_ordinary(certificate.kind, certificate.origin)
            .unwrap();
        assert_eq!(
            index
                .committed_current_copy(certificate.expected, certificate.kind)
                .unwrap(),
            None
        );
        index.admit_committed(certificate).unwrap();
        assert_eq!(
            index
                .committed_current_copy(certificate.replacement, certificate.kind)
                .unwrap(),
            Some(certificate)
        );
        if cfg!(feature = "transaction-address-offset") {
            assert_eq!(
                index
                    .committed_current_copy(certificate.expected, certificate.kind)
                    .unwrap(),
                Some(certificate)
            );
        } else {
            assert!(
                index
                    .committed_current_copy(certificate.expected, certificate.kind)
                    .is_err()
            );
        }
        assert!(
            index
                .committed_current_copy(certificate.replacement, 7)
                .is_err()
        );
        let mut changed = certificate.replacement;
        changed.checksum ^= 1;
        assert!(
            index
                .committed_current_copy(changed, certificate.kind)
                .is_err()
        );
        index
            .observe_serial_floor(GcCopyScope::of(certificate.expected), 999)
            .unwrap();
        assert_eq!(
            index
                .committed_current_copy(certificate.replacement, certificate.kind)
                .unwrap(),
            Some(certificate)
        );
        assert_eq!(index.max_serial(GcCopyScope::of(certificate.expected)), 999);
    }

    fn reject_unchanged(index: &mut GcCopyOriginIndex, bad: GcCopyCertificate) {
        let before = format!("{index:?}");
        assert!(index.admit_committed(bad).is_err());
        assert_eq!(
            format!("{index:?}"),
            before,
            "rejection changed provenance or serial authority"
        );
    }

    fn first() -> GcCopyCertificate {
        let initial = GcObjectRecordRef {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: 10,
            block: 10,
            generation: 3,
            offset: 32,
            len: 64,
            object: 42,
            version: 7,
            layout: 19,
            checksum: 1234,
        };
        super::super::certificate::selected_certificate_for_test(GcCopyCertificate {
            serial: 3,
            epoch: 5,
            predecessor_serial: 0,
            kind: 6,
            origin: GcPublicationOrigin {
                stream: 3,
                txid: 8,
                final_log_block: 6,
                final_log_generation: 2,
                final_log_sequence: 9,
                final_log_entry: 10,
                publication_ordinal: 11,
                initial,
            },
            expected: initial,
            replacement: GcObjectRecordRef {
                chunk: 20,
                block: 20,
                ..initial
            },
        })
    }

    fn successor(previous: GcCopyCertificate, serial: u64) -> GcCopyCertificate {
        GcCopyCertificate {
            serial,
            predecessor_serial: previous.serial,
            epoch: previous.epoch + 1,
            expected: previous.replacement,
            replacement: GcObjectRecordRef {
                chunk: previous.replacement.chunk + 10,
                block: previous.replacement.block + 10,
                generation: previous.replacement.generation + 1,
                ..previous.replacement
            },
            ..previous
        }
    }

    #[test]
    fn ordinary_binding_and_exact_current_lookup() {
        let c = first();
        let mut index = GcCopyOriginIndex::new();
        assert!(index.lookup(c.expected).is_err());
        index.bind_ordinary(c.kind, c.origin).unwrap();
        index.bind_ordinary(c.kind, c.origin).unwrap();
        assert_eq!(
            index.lookup(c.expected).unwrap(),
            GcCopyProvenance {
                origin: c.origin,
                predecessor_serial: 0,
            }
        );
        for bad in [
            GcObjectRecordRef {
                generation: 4,
                ..c.expected
            },
            GcObjectRecordRef {
                offset: 33,
                ..c.expected
            },
            GcObjectRecordRef {
                len: 65,
                ..c.expected
            },
            GcObjectRecordRef {
                checksum: 9,
                ..c.expected
            },
            GcObjectRecordRef {
                layout: 20,
                ..c.expected
            },
            GcObjectRecordRef {
                block: 11,
                ..c.expected
            },
            GcObjectRecordRef {
                chunk: 9,
                ..c.expected
            },
            GcObjectRecordRef {
                object: 43,
                ..c.expected
            },
            GcObjectRecordRef {
                version: 8,
                ..c.expected
            },
        ] {
            assert!(index.lookup(bad).is_err());
        }
    }

    #[test]
    fn sparse_serial_chain_preserves_origin_and_replay_does_not_roll_back() {
        let a = first();
        let b = successor(a, 19);
        let mut index = GcCopyOriginIndex::new();
        index.bind_ordinary(a.kind, a.origin).unwrap();
        if cfg!(feature = "transaction-address-offset") {
            reject_unchanged(&mut index, b);
            index.admit_committed(a).unwrap();
            reject_unchanged(&mut index, b);
            index.admit_committed(a).unwrap();
            assert_eq!(
                index.lookup(a.expected).unwrap().predecessor_serial,
                a.serial
            );
            assert_eq!(index.lookup(a.expected).unwrap().origin, a.origin);
            assert_eq!(index.max_serial(GcCopyScope::of(a.expected)), a.serial);
            return;
        }
        index.admit_committed(a).unwrap();
        index.admit_committed(b).unwrap();
        index.admit_committed(a).unwrap();
        index.admit_committed(b).unwrap();
        assert_eq!(
            index.lookup(b.replacement).unwrap(),
            GcCopyProvenance {
                origin: a.origin,
                predecessor_serial: b.serial,
            }
        );
        assert!(index.lookup(a.expected).is_err());
        assert!(index.lookup(a.replacement).is_err());
        assert_eq!(index.max_serial(GcCopyScope::of(a.expected)), 19);
    }

    #[test]
    fn retained_suffix_needs_no_predecessor_with_ordinary_before_or_after() {
        let a = first();
        let b = successor(a, 19);
        for ordinary_first in [false, true] {
            let mut index = GcCopyOriginIndex::new();
            if ordinary_first {
                index.bind_ordinary(a.kind, a.origin).unwrap();
            }
            if cfg!(feature = "transaction-address-offset") {
                reject_unchanged(&mut index, b);
                index.admit_committed(a).unwrap();
                index.bind_ordinary(a.kind, a.origin).unwrap();
                assert_eq!(index.lookup(a.expected).unwrap().origin, a.origin);
                assert_eq!(
                    index.lookup(a.expected).unwrap().predecessor_serial,
                    a.serial
                );
                continue;
            }
            index.admit_committed(b).unwrap();
            index.bind_ordinary(a.kind, a.origin).unwrap();
            assert_eq!(index.lookup(b.replacement).unwrap().predecessor_serial, 19);
            assert_eq!(index.lookup(b.replacement).unwrap().origin, a.origin);
            assert!(index.lookup(a.expected).is_err());
            // An older, newly observed certificate cannot fill a non-prefix hole.
            assert!(index.admit_committed(a).is_err());
            assert_eq!(index.lookup(b.replacement).unwrap().predecessor_serial, 19);
        }
    }

    #[test]
    fn retained_internal_gap_and_fork_are_rejected_without_mutation() {
        let a = first();
        let b = successor(a, 19);
        let c = successor(b, 37);
        let mut index = GcCopyOriginIndex::new();
        index.admit_committed(a).unwrap();
        if cfg!(feature = "transaction-address-offset") {
            for bad in [b, c, successor(a, 38)] {
                reject_unchanged(&mut index, bad);
            }
            index.admit_committed(a).unwrap();
            assert_eq!(index.lookup(a.expected).unwrap().origin, a.origin);
            assert_eq!(index.certificates.len(), 1);
            assert!(index.successors.is_empty());
            return;
        }
        assert!(index.admit_committed(c).is_err());
        assert_eq!(index.max_serial(GcCopyScope::of(a.expected)), a.serial);
        index.admit_committed(b).unwrap();
        assert!(index.admit_committed(successor(a, 38)).is_err());
        let mut bad = c;
        bad.expected = a.replacement;
        assert!(index.admit_committed(bad).is_err());
        index.admit_committed(c).unwrap();
        assert_eq!(index.lookup(c.replacement).unwrap().predecessor_serial, 37);
    }

    #[test]
    fn exact_record_required_for_same_serial_including_epoch() {
        let a = first();
        let mut index = GcCopyOriginIndex::new();
        index.admit_committed(a).unwrap();
        let mut changed = a;
        changed.epoch += 1;
        assert!(index.admit_committed(changed).is_err());
        let mut changed = a;
        changed.replacement.block += 1;
        assert!(index.admit_committed(changed).is_err());
        assert_eq!(
            index.lookup(a.replacement).unwrap().predecessor_serial,
            a.serial
        );
    }

    #[test]
    fn serial_namespace_is_global_per_region_and_incarnation() {
        let a = first();
        let mut other = a;
        other.origin.initial.object += 1;
        other.expected.object += 1;
        other.replacement.object += 1;
        let mut index = GcCopyOriginIndex::new();
        index.admit_committed(a).unwrap();
        assert!(index.admit_committed(other).is_err());
        assert!(index.lookup(other.replacement).is_err());
        // Different objects can be admitted out of global serial order.
        other.serial = 2;
        index.admit_committed(other).unwrap();
        assert_eq!(index.max_serial(GcCopyScope::of(a.expected)), 3);
        for variant in 0..3 {
            let mut separate = a;
            for source in [
                &mut separate.origin.initial,
                &mut separate.expected,
                &mut separate.replacement,
            ] {
                match variant {
                    0 => source.region += 1,
                    1 => source.incarnation_high += 1,
                    _ => source.incarnation_low += 1,
                }
            }
            if cfg!(feature = "transaction-address-offset") && variant == 0 {
                reject_unchanged(&mut index, separate);
                continue;
            }
            index.admit_committed(separate).unwrap();
            assert_eq!(
                index.lookup(separate.replacement).unwrap().origin,
                separate.origin
            );
        }
    }

    #[test]
    fn logical_versions_are_separate_but_share_serial_namespace() {
        let a = first();
        let mut b = a;
        b.serial += 1;
        b.origin.initial.version += 1;
        b.expected.version += 1;
        b.replacement.version += 1;
        let mut index = GcCopyOriginIndex::new();
        index.admit_committed(a).unwrap();
        index.admit_committed(b).unwrap();
        assert_eq!(index.lookup(a.replacement).unwrap().origin, a.origin);
        assert_eq!(index.lookup(b.replacement).unwrap().origin, b.origin);
    }

    #[test]
    fn changed_origin_or_kind_rejected_in_both_binding_orders() {
        let a = first();
        for variant in 0..8 {
            let mut origin = a.origin;
            let mut kind = a.kind;
            match variant {
                0 => origin.stream += 1,
                1 => origin.txid += 1,
                2 => origin.final_log_block += 1,
                3 => origin.final_log_generation += 1,
                4 => origin.final_log_sequence += 1,
                5 => origin.final_log_entry += 1,
                6 => origin.publication_ordinal += 1,
                _ => kind = 7,
            }
            let mut index = GcCopyOriginIndex::new();
            index.bind_ordinary(a.kind, a.origin).unwrap();
            assert!(
                index
                    .admit_committed(GcCopyCertificate { origin, kind, ..a })
                    .is_err()
            );
            index.admit_committed(a).unwrap();
            assert!(index.bind_ordinary(kind, origin).is_err());
            let next = successor(a, 19);
            assert!(
                index
                    .admit_committed(GcCopyCertificate {
                        origin,
                        kind,
                        ..next
                    })
                    .is_err()
            );
            if cfg!(feature = "transaction-address-offset") {
                reject_unchanged(&mut index, next);
                index.admit_committed(a).unwrap();
                assert_eq!(index.lookup(a.expected).unwrap().origin, a.origin);
            } else {
                index.admit_committed(next).unwrap();
            }
        }
    }

    #[test]
    fn different_initial_source_cannot_replace_an_ordinary_binding() {
        let a = first();
        let mut index = GcCopyOriginIndex::new();
        index.bind_ordinary(a.kind, a.origin).unwrap();
        let mut origin = a.origin;
        origin.initial.offset += 1;
        assert!(index.bind_ordinary(a.kind, origin).is_err());
        assert_eq!(index.lookup(a.expected).unwrap().origin, a.origin);
    }

    #[test]
    fn floor_observation_is_monotonic_scoped_and_not_source_authority() {
        let a = first();
        let scope = GcCopyScope::of(a.expected);
        let mut index = GcCopyOriginIndex::new();
        assert_eq!(index.max_serial(scope), 0);
        index.observe_serial_floor(scope, 99).unwrap();
        index.observe_serial_floor(scope, 2).unwrap();
        assert!(index.lookup(a.expected).is_err());
        index.admit_committed(a).unwrap();
        assert_eq!(index.max_serial(scope), 99);
        let other = GcCopyScope { region: 1, ..scope };
        assert_eq!(index.max_serial(other), 0);
        index.observe_serial_floor(other, u64::MAX).unwrap();
        assert!(index.max_serial(other).checked_add(1).is_none());
        assert_eq!(index.max_serial(scope), 99);
        assert!(
            index
                .observe_serial_floor(
                    GcCopyScope {
                        incarnation_high: 0,
                        incarnation_low: 0,
                        region: 0,
                    },
                    1
                )
                .is_err()
        );
    }

    #[test]
    fn invalid_bindings_and_certificates_are_rejected() {
        let a = first();
        let mut index = GcCopyOriginIndex::new();
        for kind in [0, 1, 3, 8, u32::MAX] {
            assert!(index.bind_ordinary(kind, a.origin).is_err());
        }
        for stream in [
            0x1fff_fff8,
            0x1fff_fff9,
            0x1fff_fffa,
            0x1fff_fffb,
            0x1fff_fffc,
            0x1fff_fffd,
            0x1fff_fffe,
            0x4000_0000,
        ] {
            let origin = GcPublicationOrigin { stream, ..a.origin };
            assert!(index.bind_ordinary(a.kind, origin).is_err());
            assert!(
                index
                    .admit_committed(GcCopyCertificate { origin, ..a })
                    .is_err()
            );
        }
        let mut bad = a;
        bad.origin.initial.object = 1u64 << 60;
        bad.expected.object = bad.origin.initial.object;
        bad.replacement.object = bad.origin.initial.object;
        assert!(index.admit_committed(bad).is_err());
        let mut origin = a.origin;
        origin.txid = u32::MAX;
        assert!(index.bind_ordinary(a.kind, origin).is_err());
        let mut bad = a;
        bad.serial = 0;
        assert!(index.admit_committed(bad).is_err());
        assert_eq!(index.max_serial(GcCopyScope::of(a.expected)), 0);
        assert!(index.lookup(a.expected).is_err());
    }
    #[test]
    fn known_cross_object_predecessor_rejected_in_both_orders_atomically() {
        let a = first();
        let mut b = successor(a, 19);
        b.origin.initial.object += 1;
        b.expected.object += 1;
        b.replacement.object += 1;
        if cfg!(feature = "transaction-address-offset") {
            for reverse in [false, true] {
                let mut index = GcCopyOriginIndex::new();
                if reverse {
                    reject_unchanged(&mut index, b);
                }
                index.admit_committed(a).unwrap();
                reject_unchanged(&mut index, b);
                assert_eq!(index.lookup(a.expected).unwrap().origin, a.origin);
                assert_eq!(index.certificates.len(), 1);
                assert!(index.successors.is_empty());
            }
            return;
        }
        for reverse in [false, true] {
            let (accepted, rejected) = if reverse { (b, a) } else { (a, b) };
            let mut index = GcCopyOriginIndex::new();
            index.admit_committed(accepted).unwrap();
            let floor = index.max_serial(GcCopyScope::of(a.expected));
            assert!(index.admit_committed(rejected).is_err());
            assert_eq!(index.certificates.len(), 1);
            assert_eq!(index.bindings.len(), 1);
            assert_eq!(index.successors.len(), usize::from(reverse));
            assert_eq!(index.max_serial(GcCopyScope::of(a.expected)), floor);
            assert_eq!(
                index.lookup(accepted.replacement).unwrap().origin,
                accepted.origin
            );
            assert!(index.maybe_lookup(rejected.replacement).unwrap().is_none());
        }
    }

    #[test]
    fn absent_predecessor_cannot_be_claimed_by_conflicting_suffixes() {
        let a = first();
        let b = successor(a, 19);
        let mut c = b;
        c.serial = 20;
        c.origin.initial.object += 1;
        c.expected.object += 1;
        c.replacement.object += 1;
        let mut index = GcCopyOriginIndex::new();
        if cfg!(feature = "transaction-address-offset") {
            for bad in [b, c] {
                reject_unchanged(&mut index, bad);
            }
            index.admit_committed(a).unwrap();
            for bad in [c, b] {
                reject_unchanged(&mut index, bad);
            }
            assert_eq!(index.lookup(a.expected).unwrap().origin, a.origin);
            assert_eq!(index.certificates.len(), 1);
            assert!(index.successors.is_empty());
            return;
        }
        index.admit_committed(b).unwrap();
        assert!(index.admit_committed(c).is_err());
        assert_eq!(index.certificates.len(), 1);
        assert_eq!(index.successors.len(), 1);
        assert_eq!(index.max_serial(GcCopyScope::of(a.expected)), 19);
    }

    #[test]
    fn optional_lookup_distinguishes_absent_stale_and_current_kind() {
        let a = first();
        let mut index = GcCopyOriginIndex::new();
        assert!(index.maybe_lookup(a.expected).unwrap().is_none());
        index.admit_committed(a).unwrap();
        let stale = if cfg!(feature = "transaction-address-offset") {
            GcObjectRecordRef {
                generation: a.expected.generation + 1,
                ..a.expected
            }
        } else {
            a.expected
        };
        assert!(index.maybe_lookup(stale).is_err());
        let (kind, provenance) = index.maybe_lookup(a.replacement).unwrap().unwrap();
        assert_eq!(kind, a.kind);
        assert_eq!(provenance.origin, a.origin);
        assert_eq!(provenance.predecessor_serial, a.serial);
    }
}
