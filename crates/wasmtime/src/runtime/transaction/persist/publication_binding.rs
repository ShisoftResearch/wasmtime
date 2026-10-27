//! A publication fixes its destination and holds admission before any durable
//! effect. This capability is not commit or recovery authority.
use super::gc_control::ControlScope;
use super::*;
use crate::runtime::transaction::region_runtime::{
    DurableLogSegment, PersistentGcRegionPermit, TransactionRegionRuntime,
    UserTransactionRegionPermit,
};
use crate::runtime::vm::block_region::OwnedAppendLease;

pub(super) fn next_instance() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .expect("publication backend instance exhausted")
}

#[derive(Debug)]
pub(crate) struct PreparedRegions {
    pub(in crate::runtime::transaction) selected: u32,
    pub(in crate::runtime::transaction) leases: Vec<OwnedAppendLease>,
}
impl PreparedRegions {
    pub(super) fn volatile() -> Self {
        Self {
            selected: 0,
            leases: Vec::new(),
        }
    }
    fn validate(&self) -> Result<()> {
        if self.leases.is_empty() {
            ensure!(
                self.selected == 0,
                "invalid volatile publication destination"
            );
            return Ok(());
        }
        ensure!(
            (self.selected as usize) < self.leases.len(),
            "publication destination is missing"
        );
        let selected = self.leases[0].selected().map(|bundle| bundle.id());
        if let Some(bundle) = self.leases[0].selected() {
            ensure!(
                bundle.contract().regions.len() == self.leases.len()
                    && bundle
                        .contract()
                        .regions
                        .iter()
                        .zip(&self.leases)
                        .all(|(scope, lease)| *scope == lease.scope()),
                "publication binding does not guard the complete selected storage cohort"
            );
        }
        for (region, lease) in self.leases.iter().enumerate() {
            lease.validate()?;
            ensure!(
                lease.scope().region as usize == region,
                "publication cohort region mismatch"
            );
            ensure!(
                lease.selected().map(|bundle| bundle.id()) == selected,
                "publication cohort has inconsistent selected control authority"
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct PreparedTarget {
    instance: u64,
    runtime: TransactionRegionRuntime,
    permit: UserTransactionRegionPermit,
    regions: PreparedRegions,
}

#[derive(Debug)]
pub(crate) struct BoundPublication {
    instance: u64,
    stream: u32,
    txid: u32,
    regions: PreparedRegions,
    // Keep admission alive through suspended workspaces and terminal handling.
    _permit: Option<UserTransactionRegionPermit>,
}
impl PreparedTarget {
    pub(crate) fn bind(
        self,
        runtime: &TransactionRegionRuntime,
        segment: DurableLogSegment,
        txid: u32,
    ) -> Result<(DurableLogSegment, Arc<BoundPublication>)> {
        ensure!(
            self.runtime.is_shared_with(runtime),
            "publication target runtime mismatch"
        );
        ensure!(
            txid <= u32::MAX >> 1,
            "publication transaction ID exceeds LP encoding"
        );
        self.regions.validate()?;
        // Every fallible admission/identity check precedes the failure-atomic
        // allocator rebind. Afterwards token assembly cannot return an error.
        let segment = if let Some(lease) = self.regions.leases.get(self.regions.selected as usize) {
            match lease.selected() {
                Some(selected) => runtime
                    .bind_log_segment_for_scope(segment, lease.scope(), selected)?
                    .segment(),
                None => runtime.bind_unsealed_log_segment_for_scope(segment, lease.scope())?,
            }
        } else {
            segment
        };
        Ok((
            segment,
            Arc::new(BoundPublication {
                instance: self.instance,
                stream: segment.stream_id(),
                txid,
                regions: self.regions,
                _permit: Some(self.permit),
            }),
        ))
    }
}
impl BoundPublication {
    pub(crate) fn stream_id(&self) -> u32 {
        self.stream
    }
    pub(crate) fn txid(&self) -> u32 {
        self.txid
    }
    pub(crate) fn scope(&self) -> Option<ControlScope> {
        self.regions
            .leases
            .get(self.regions.selected as usize)
            .map(|lease| lease.scope())
    }
    pub(crate) fn mark_recovery_required(&self) -> Result<()> {
        let mut first_error = None;
        for lease in &self.regions.leases {
            if let Err(error) = lease.mark_recovery_required() {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
    pub(super) fn validate(&self, log: &TxDurableLog) -> Result<()> {
        ensure!(
            self.instance == log.publication_instance,
            "publication binding belongs to another backend instance"
        );
        self.regions.validate()?;
        if self.regions.leases.is_empty() {
            ensure!(
                log.storage.publication_is_volatile(),
                "durable publication requires storage admission"
            );
        } else {
            for lease in &self.regions.leases {
                let scope = lease.scope();
                let actual = log.storage.gc_storage_incarnation(scope.region)?;
                ensure!(
                    actual.high == scope.incarnation_high && actual.low == scope.incarnation_low,
                    "publication storage incarnation changed"
                );
            }
        }
        Ok(())
    }
}
impl TxDurableLog {
    pub(crate) fn prepare_publication_target(
        &self,
        runtime: &TransactionRegionRuntime,
    ) -> Result<PreparedTarget> {
        let permit = runtime.begin_user_transaction_region()?;
        let regions = self.storage.prepare_publication_regions()?;
        regions.validate()?;
        ensure!(
            !regions.leases.is_empty() || self.storage.publication_is_volatile(),
            "durable publication requires storage admission"
        );
        Ok(PreparedTarget {
            instance: self.publication_instance,
            runtime: runtime.clone(),
            permit,
            regions,
        })
    }
    pub(crate) fn prepare_volatile_publication(
        &self,
        stream: u32,
        txid: u32,
    ) -> Result<Arc<BoundPublication>> {
        ensure!(
            self.storage.publication_is_volatile(),
            "durable publication requires a shared region runtime"
        );
        ensure!(
            txid <= u32::MAX >> 1,
            "publication transaction ID exceeds LP encoding"
        );
        Ok(Arc::new(BoundPublication {
            instance: self.publication_instance,
            stream,
            txid,
            regions: PreparedRegions::volatile(),
            _permit: None,
        }))
    }
    pub(crate) fn bound_stream_sink(
        &mut self,
        binding: &Arc<BoundPublication>,
    ) -> Result<TxDurableLogSink<'_>> {
        binding.validate(self)?;
        Ok(TxDurableLogSink {
            stream_id: binding.stream,
            log: self,
            binding: Some(binding.clone()),
        })
    }
    pub(crate) fn ensure_type_layout_for(
        &mut self,
        binding: &BoundPublication,
        layout: &PersistentTypeLayout,
    ) -> Result<()> {
        // Every participant is held by the binding before the first fanout write.
        binding.validate(self)?;
        self.storage.ensure_type_layout(layout)
    }
}
impl TxDurableLogSink<'_> {
    pub(super) fn publication_region(&self) -> u32 {
        self.binding
            .as_ref()
            .map_or(0, |binding| binding.regions.selected)
    }
    pub(super) fn publication_backend(&mut self) -> Result<&mut dyn TxDurableLogBackend> {
        if let Some(binding) = self.binding.as_ref() {
            binding.validate(self.log)?;
            self.log
                .storage
                .publication_backend(binding.regions.selected)
        } else {
            Ok(self.log.storage.as_mut())
        }
    }
}

impl<R: DurableRegionStorage> DurableRegionLog<R> {
    pub(in crate::runtime::transaction) fn acquire_publication_lease(
        &self,
        region: u32,
    ) -> Result<OwnedAppendLease> {
        self.with_shared_storage_lock_ref(|this| {
            this.region
                .append_policy_slot()?
                .acquire_writer(ControlScope {
                    incarnation_high: this.storage_incarnation.high,
                    incarnation_low: this.storage_incarnation.low,
                    region,
                })
        })
    }
}

/// The ordinary publication machinery is also used by synchronous compaction.
/// Its capability borrows the actual GC permit and cannot yield an owned binding
/// to transaction state. A sink's lifetime is tied to this capability.
pub(crate) struct MaintenancePublication<'a> {
    binding: Arc<BoundPublication>,
    runtime: TransactionRegionRuntime,
    segment: DurableLogSegment,
    _permit: &'a PersistentGcRegionPermit,
}
impl MaintenancePublication<'_> {
    pub(crate) fn stream_id(&self) -> u32 {
        self.binding.stream_id()
    }
    pub(crate) fn txid(&self) -> u32 {
        self.binding.txid()
    }
    pub(crate) fn stream_sink<'b>(
        &'b self,
        log: &'b mut TxDurableLog,
    ) -> Result<TxDurableLogSink<'b>> {
        log.bound_stream_sink(&self.binding)
    }
    pub(crate) fn ensure_type_layout(
        &self,
        log: &mut TxDurableLog,
        layout: &PersistentTypeLayout,
    ) -> Result<()> {
        log.ensure_type_layout_for(&self.binding, layout)
    }
    pub(crate) fn mark_recovery_required(&self) -> Result<()> {
        self.binding.mark_recovery_required()
    }
}
impl Drop for MaintenancePublication<'_> {
    fn drop(&mut self) {
        // The name may have durable records. Dropping a writer is not proof that
        // its history has been reclaimed, even when its final LP was durable.
        let _ = self
            .runtime
            .retire_log_segment_pending_cleanup(self.segment);
    }
}
impl TxDurableLog {
    pub(crate) fn prepare_maintenance_publication<'a>(
        &self,
        runtime: &TransactionRegionRuntime,
        permit: &'a PersistentGcRegionPermit,
        txid: u32,
    ) -> Result<MaintenancePublication<'a>> {
        // Authenticate the real admission before touching storage coordination.
        runtime.capture_durable_stream_allocator(permit)?;
        ensure!(
            txid <= u32::MAX >> 1,
            "maintenance transaction ID exceeds LP encoding"
        );
        let regions = self.storage.prepare_publication_regions()?;
        regions.validate()?;
        let lease = regions
            .leases
            .get(regions.selected as usize)
            .context("maintenance publication requires durable storage admission")?;
        let segment = runtime.acquire_gc_log_segment(permit, lease.scope(), lease.selected())?;
        Ok(MaintenancePublication {
            binding: Arc::new(BoundPublication {
                instance: self.publication_instance,
                stream: segment.stream_id(),
                txid,
                regions,
                _permit: None,
            }),
            runtime: runtime.clone(),
            segment,
            _permit: permit,
        })
    }
}
