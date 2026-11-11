//! One exclusive GC publication group. Raw destinations are already completely
//! copied, read back and durably finished. Until acknowledgement, resident aliases
//! keep naming their old sources. Any error poisons this scratch state; recovery
//! must discover committed groups before another controller is constructed.

use super::persist::{
    GcCopyCertificate, GcCopyContext, GcCopyGroupEntry, GcCopyScope, GcValidatedObject,
};
use super::{
    ObjectTable, PersistentObjectDirectoryEntry, PersistentObjectRecordSource,
    TransactionRegionRuntime, TxDurableLog,
};
use crate::prelude::*;

const PAYLOAD_TARGET: usize = 64 * 1024;

#[cfg(test)]
std::thread_local! {
    static INSTALL_FAULT: core::cell::Cell<Option<usize>> = const { core::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) struct InstallFaultGuard;

#[cfg(test)]
impl Drop for InstallFaultGuard {
    fn drop(&mut self) {
        INSTALL_FAULT.with(|fault| fault.set(None));
    }
}

#[cfg(test)]
pub(super) fn fail_after_install_for_test(after: usize) -> InstallFaultGuard {
    assert!(after > 0);
    INSTALL_FAULT.with(|fault| {
        assert!(
            fault.get().is_none(),
            "copy installation fault already armed"
        );
        fault.set(Some(after));
    });
    InstallFaultGuard
}

#[cfg(test)]
fn check_install_fault(installed: usize) -> Result<()> {
    let fail = INSTALL_FAULT.with(|fault| {
        if fault.get() == Some(installed) {
            fault.set(None);
            true
        } else {
            false
        }
    });
    ensure!(
        !fail,
        "injected partial GC copy group installation; maintenance replay required"
    );
    Ok(())
}

#[derive(Debug)]
pub(super) struct PendingGcCopy {
    pub(super) expected: PersistentObjectDirectoryEntry,
    pub(super) certificate: GcCopyCertificate,
    pub(super) source: GcValidatedObject,
    pub(super) destination: GcValidatedObject,
    pub(super) replacement: PersistentObjectRecordSource,
}

#[derive(Debug, Default)]
pub(super) struct GcCopyBatch {
    pending: Vec<PendingGcCopy>,
    poisoned: bool,
}

impl GcCopyBatch {
    pub(super) fn is_empty(&self) -> bool {
        !self.poisoned && self.pending.is_empty()
    }

    pub(super) fn is_full(&self) -> bool {
        self.pending.len() >= PAYLOAD_TARGET / GcCopyCertificate::ENCODED_LEN
    }

    pub(super) fn needs_flush_for(&self, scope: GcCopyScope) -> bool {
        self.is_full()
            || self
                .pending
                .first()
                .is_some_and(|p| GcCopyScope::of(p.certificate.expected) != scope)
    }

    #[cfg(not(feature = "transaction-address-offset"))]
    pub(super) fn can_stage_group(&self, scope: GcCopyScope, count: usize) -> bool {
        !self.needs_flush_for(scope)
            && self.pending.len() + count <= PAYLOAD_TARGET / GcCopyCertificate::ENCODED_LEN
    }

    pub(super) fn next_serial(&self, context: &GcCopyContext, scope: GcCopyScope) -> Result<u64> {
        ensure!(!self.poisoned, "GC copy group requires maintenance replay");
        let pending = self
            .pending
            .last()
            .filter(|p| GcCopyScope::of(p.certificate.expected) == scope)
            .map_or(0, |p| p.certificate.serial);
        context
            .max_serial(scope)
            .max(pending)
            .checked_add(1)
            .context("GC copy certificate serial exhausted")
    }

    pub(super) fn stage(&mut self, pending: PendingGcCopy) -> Result<()> {
        ensure!(!self.poisoned, "GC copy group requires maintenance replay");
        pending.certificate.validate()?;
        ensure!(
            pending.expected.object_id.object_index == pending.certificate.expected.object
                && pending.expected.record_version == pending.certificate.expected.version
                && pending.expected.type_layout_id == pending.certificate.expected.layout,
            "GC copy group resident identity differs from certificate"
        );
        ensure!(
            !self.needs_flush_for(GcCopyScope::of(pending.certificate.expected)),
            "GC copy group must drain before staging"
        );
        ensure!(
            self.pending
                .iter()
                .all(|p| p.expected.object_id != pending.expected.object_id),
            "GC copy group repeats a resident object"
        );
        if let Some(previous) = self.pending.last() {
            ensure!(
                previous.certificate.epoch == pending.certificate.epoch
                    && previous.certificate.serial < pending.certificate.serial,
                "GC copy group epoch or serial order mismatch"
            );
        }
        self.pending.push(pending);
        Ok(())
    }

    /// One metadata publication unit; the byte target bounds the certificate
    /// payload, not synchronous validation/map installation or total workspace.
    pub(super) fn publish(
        &mut self,
        log: &mut TxDurableLog,
        context: &mut GcCopyContext,
        runtime: &TransactionRegionRuntime,
        objects: &mut ObjectTable,
        after_commit: impl FnOnce() -> Result<()>,
    ) -> Result<Vec<GcCopyCertificate>> {
        ensure!(
            !self.poisoned && !self.pending.is_empty(),
            "GC copy group is empty or requires replay"
        );
        self.poisoned = true;
        let pending = core::mem::take(&mut self.pending);
        // Validate every expected source before any part of the group can commit.
        runtime.ensure_quiescent_cleaner_admission()?;
        for copy in &pending {
            let provenance = context.prepare_source(copy.source.reference(), copy.source.kind())?;
            ensure!(
                provenance.origin == copy.certificate.origin
                    && provenance.predecessor_serial == copy.certificate.predecessor_serial
                    && copy.certificate.serial
                        > context.max_serial(GcCopyScope::of(copy.certificate.expected)),
                "GC copy group provenance or serial changed before publication"
            );
            let current = runtime
                .persistent_object_directory_entry(copy.expected.object_id)?
                .context("GC copy expected source disappeared before publication")?;
            ensure!(
                same_expected_source(&current, &copy.expected),
                "GC copy expected source changed before group publication"
            );
        }
        let entries = pending
            .iter()
            .map(|copy| GcCopyGroupEntry {
                certificate: copy.certificate,
                source: &copy.source,
                replacement: &copy.destination,
            })
            .collect::<Vec<_>>();
        log.publish_gc_copy_group(&entries)?;
        after_commit()?;
        let mut committed = Vec::with_capacity(pending.len());
        for copy in pending {
            context.note_committed(copy.certificate)?;
            let installed = runtime
                .apply_committed_persistent_relocation(&copy.expected, copy.replacement)?
                .context("committed GC copy group requires resident source replay")?;
            objects.install_persistent_object_directory_entry(installed)?;
            committed.push(copy.certificate);
            #[cfg(test)]
            check_install_fault(committed.len())?;
        }
        self.poisoned = false;
        Ok(committed)
    }
}

pub(super) fn same_expected_source(
    current: &PersistentObjectDirectoryEntry,
    expected: &PersistentObjectDirectoryEntry,
) -> bool {
    match (&current.record_source, &expected.record_source) {
        (Some(a), Some(b)) => {
            current.object_id == expected.object_id
                && current.record_version == expected.record_version
                && current.directory_version == expected.directory_version
                && current.kind == expected.kind
                && current.type_layout_id == expected.type_layout_id
                && current.runtime_type_index == expected.runtime_type_index
                && a.location == b.location
                && alloc::sync::Arc::ptr_eq(&a.mapped_source, &b.mapped_source)
        }
        _ => false,
    }
}
