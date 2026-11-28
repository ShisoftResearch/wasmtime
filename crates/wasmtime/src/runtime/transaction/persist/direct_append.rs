//! Backend-only uncommitted object data. LPs and roots use the ordinary
//! publisher after this single-use reservation has completed.
use super::*;
use crate::runtime::vm::block_region::OwnedAppendLease;
use crate::runtime::vm::block_region::direct_append::DirectRecordBatch as NativeBatch;

#[derive(Debug)]
#[must_use]
pub(crate) struct DirectRecordBatch {
    native: NativeBatch,
    pointers: Vec<DurableDataRecordPointer>,
    stream: u32,
    binding: Option<Arc<BoundPublication>>,
    _lease: Option<OwnedAppendLease>,
    admission: BatchAdmission,
}

/// Which storage admission a batch was reserved under; its write takes the
/// same one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BatchAdmission {
    /// A transaction's own publication: the commit handle, as
    /// `append_data_record` (commit admission; chunk allocation takes only
    /// the arenas it allocates in).
    Commit,
    /// A moving GC cycle's copy: exclusive maintenance (operation lock,
    /// drained commits, every arena, refreshed image).
    Maintenance,
}

impl DirectRecordBatch {
    /// All physical destinations are available before serializing any edges.
    pub(crate) fn pointers(&self) -> &[DurableDataRecordPointer] {
        &self.pointers
    }
}

pub(super) fn native_pointers(batch: &NativeBatch) -> Vec<DurableDataRecordPointer> {
    batch
        .locations()
        .iter()
        .zip(batch.generations())
        .map(|(at, &generation)| DurableDataRecordPointer {
            chunk_start_block: at.chunk_start_block,
            data_block: at.data_block,
            data_offset: at.data_offset,
            data_block_generation: generation,
            durable_region_index: 0,
        })
        .collect()
}

impl<R: DurableRegionStorage> DurableRegionLog<R> {
    pub(super) fn prepare_native_direct_records(
        &mut self,
        stream: u32,
        lengths: &[usize],
    ) -> Result<DirectRecordBatch> {
        let lease = self.acquire_publication_lease(0)?;
        self.prepare_direct_records_with_lease(stream, lengths, Some(lease), BatchAdmission::Commit)
    }
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(super) fn prepare_native_gc_direct_records(
        &mut self,
        preparation: &PreparationExclusion,
        lengths: &[usize],
    ) -> Result<DirectRecordBatch> {
        preparation.validate()?;
        // The primary mapping is bound to this authenticated preparation. Its
        // native mutation guard independently checks the capture writer grant.
        let mut batch = self.prepare_direct_records_with_lease(
            GC_COPY_STREAM,
            lengths,
            None,
            BatchAdmission::Maintenance,
        )?;
        batch.native.retain_gc_preparation(preparation)?;
        preparation.validate()?;
        Ok(batch)
    }
    fn prepare_direct_records_with_lease(
        &mut self,
        stream: u32,
        lengths: &[usize],
        lease: Option<OwnedAppendLease>,
        admission: BatchAdmission,
    ) -> Result<DirectRecordBatch> {
        let physical_stream = DurableDataStream::ObjectPublication.file_backed_stream_id(stream)?;
        let reserve = |this: &mut Self| {
            if let Some(lease) = &lease {
                lease.validate()?;
            }
            let cursor = this.stream_cursor(physical_stream)?;
            let native = this.region.prepare_direct_records(cursor, lengths)?;
            let pointers = native_pointers(&native);
            Ok(DirectRecordBatch {
                native,
                pointers,
                stream,
                binding: None,
                _lease: lease,
                admission,
            })
        };
        // A publication's reservation is its own commit work on its own
        // stream, like an ordinary data append: the new chunk is allocated in
        // this handle's arenas under their locks, and a stale arena is
        // re-read from the image (`resync_arenas`). Exclusive maintenance
        // here drained every worker's commits, locked every arena and
        // refreshed the whole image (rebuilt whenever another worker had
        // stored), once to reserve and once to write: about 3 ms per Zero
        // offset commit at 1 worker and a point every worker serialized at.
        match admission {
            BatchAdmission::Commit => self.with_commit_handle(reserve),
            BatchAdmission::Maintenance => self.with_shared_allocator_lock(reserve),
        }
    }
    pub(super) fn write_native_direct_records(
        &mut self,
        batch: DirectRecordBatch,
        records: &[Vec<u8>],
    ) -> Result<Vec<DurableDataRecordPointer>> {
        let admission = batch.admission;
        let write = |this: &mut Self| {
            if let Some(lease) = &batch._lease {
                lease.validate()?;
            }
            let pointers = this.region.write_direct_records(batch.native, records)?;
            for at in &pointers {
                this.pending_data_chunks.insert(at.chunk_start_block);
            }
            Ok(pointers)
        };
        match admission {
            BatchAdmission::Commit => self.with_commit_handle(write),
            BatchAdmission::Maintenance => self.with_shared_storage_lock(write),
        }
    }
}

impl TxDurableLogSink<'_> {
    pub(super) fn prepare_bound_direct_records(
        &mut self,
        lengths: &[usize],
    ) -> Result<DirectRecordBatch> {
        let binding = self
            .binding
            .clone()
            .context("direct reservation requires a bound publication")?;
        ensure!(
            binding.stream_id() == self.stream_id,
            "direct publication stream differs from binding"
        );
        self.validate_publication(self.stream_id, binding.txid())?;
        ensure!(
            self.log.storage.publication_bootstrap_regions()?.len() == 1,
            "direct reservations require a single native region"
        );
        // Call the top-level backend, so a multi-region router cannot silently
        // delegate reservation ownership to a different publication target.
        let mut batch = self
            .log
            .storage
            .prepare_direct_records(self.stream_id, lengths)?;
        batch.binding = Some(binding);
        Ok(batch)
    }
    pub(super) fn write_bound_direct_records(
        &mut self,
        batch: DirectRecordBatch,
        records: &[Vec<u8>],
    ) -> Result<Vec<DurableDataRecordPointer>> {
        let binding = self
            .binding
            .as_ref()
            .context("direct write requires a bound publication")?;
        let owner = batch
            .binding
            .as_ref()
            .context("direct batch lacks publication binding")?;
        ensure!(
            Arc::ptr_eq(binding, owner) && batch.stream == self.stream_id,
            "direct reservation publication binding changed"
        );
        ensure!(
            binding.stream_id() == self.stream_id,
            "direct publication stream differs from binding"
        );
        self.validate_publication(self.stream_id, binding.txid())?;
        self.log.storage.write_direct_records(batch, records)
    }
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod tests {
    use super::*;
    use crate::runtime::transaction::region_runtime::TransactionRegionRuntime;

    fn record() -> Vec<u8> {
        let id = pack_object_granule_id(PackedGranuleDomain::TStruct, 1).unwrap();
        let payload = crate::runtime::transaction::encode_object_record_for_recovery(
            1,
            1,
            crate::runtime::transaction::ObjectKind::Struct as u16,
            1,
            &crate::runtime::transaction::ObjectPayload::Struct(vec![]),
        )
        .unwrap();
        TMemory::encode_publication_data_record(
            id,
            1,
            PackedGranuleDomain::TStruct as u16,
            1,
            &payload,
        )
        .unwrap()
    }
    fn bind(
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        txid: u32,
    ) -> Arc<BoundPublication> {
        let target = log.prepare_publication_target(runtime).unwrap();
        let segment = runtime.acquire_log_segment().unwrap();
        target.bind(runtime, segment, txid).unwrap().1
    }

    #[test]
    fn direct_append_bound_sink_retains_binding_and_returns_assigned_pointers() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &dir.path().join("direct"),
            24,
            None,
            runtime.storage_execution_owner().unwrap(),
        )
        .unwrap();
        let binding = bind(&mut log, &runtime, 1);
        let mut sink = log.bound_stream_sink(&binding).unwrap();
        let bytes = record();
        let batch = sink
            .prepare_direct_records(&[bytes.len(), bytes.len()])
            .unwrap();
        assert!(Arc::ptr_eq(batch.binding.as_ref().unwrap(), &binding));
        let planned = batch.pointers().to_vec();
        let actual = sink
            .write_direct_records(batch, &[bytes.clone(), bytes])
            .unwrap();
        assert_eq!(actual, planned);
        // The API has no commit effect and emits no LP of its own.
        assert!(
            sink.log
                .log_entries_for_test(binding.stream_id())
                .is_empty()
        );
    }

    #[test]
    fn direct_append_binding_change_rejected_before_backend_write() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &dir.path().join("direct"),
            24,
            None,
            runtime.storage_execution_owner().unwrap(),
        )
        .unwrap();
        let first = bind(&mut log, &runtime, 1);
        let second = bind(&mut log, &runtime, 2);
        let bytes = record();
        let batch = log
            .bound_stream_sink(&first)
            .unwrap()
            .prepare_direct_records(&[bytes.len()])
            .unwrap();
        let mut sink = log.bound_stream_sink(&second).unwrap();
        assert!(
            sink.write_direct_records(batch, &[bytes])
                .unwrap_err()
                .to_string()
                .contains("binding changed")
        );
    }

    #[test]
    fn direct_append_unsupported_backend_default_rejects() {
        let mut log = TxDurableLog::default();
        let binding = log.prepare_volatile_publication(1, 1).unwrap();
        let mut sink = log.bound_stream_sink(&binding).unwrap();
        assert!(sink.prepare_direct_records(&[56]).is_err());
    }
}
