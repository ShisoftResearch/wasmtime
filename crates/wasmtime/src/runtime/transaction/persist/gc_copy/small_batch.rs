//! Small object-table copies packed into one private raw reservation.
//! Destination proofs stay unpublished until the entire raw tail is durable.

use super::*;

#[derive(Debug)]
pub(crate) struct GcSmallCopyBatch {
    scope: GcCopyScope,
    records: Vec<GcObjectRecordRef>,
    payload: Vec<u8>,
    reservation: Option<RawCopyReservation>,
    written: usize,
    validation: Option<GcObjectValidation>,
    verified: Vec<GcValidatedObject>,
    poisoned: bool,
}

#[derive(Default)]
pub(crate) struct GcSmallCopyProgress {
    pub(crate) bytes: usize,
    pub(crate) completed: Option<Vec<(GcValidatedObject, PersistentObjectRecordSource)>>,
}

impl GcSmallCopyBatch {
    pub(crate) const MAX_RECORDS: usize = 32;

    pub(crate) fn new(records: Vec<GcObjectRecordRef>, payload: Vec<u8>) -> Result<Self> {
        ensure!(
            records.len() <= Self::MAX_RECORDS,
            "raw copy batch has too many records"
        );
        let first = *records.first().context("empty raw copy batch")?;
        let scope = GcCopyScope::of(first);
        let mut bytes = 0usize;
        for record in &records {
            record.validate()?;
            ensure!(
                GcCopyScope::of(*record) == scope,
                "raw copy batch spans regions"
            );
            bytes = bytes
                .checked_add(usize::try_from(record.len)?)
                .context("raw copy batch length overflow")?;
            ensure!(
                bytes <= MAX_GC_COPY_INCREMENT,
                "raw copy batch exceeds 4 KiB"
            );
        }
        ensure!(
            bytes == payload.len(),
            "raw copy batch payload length mismatch"
        );
        Ok(Self {
            scope,
            records,
            payload,
            reservation: None,
            written: 0,
            validation: None,
            verified: Vec::new(),
            poisoned: false,
        })
    }

    pub(crate) fn region(&self) -> u32 {
        self.scope.region
    }

    fn step<R: DurableRegionStorage>(
        &mut self,
        log: &mut DurableRegionLog<R>,
        bytes: usize,
    ) -> Result<GcSmallCopyProgress> {
        ensure!(!self.poisoned, "raw copy batch requires restart");
        let result = self.step_inner(log, bytes);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn step_inner<R: DurableRegionStorage>(
        &mut self,
        log: &mut DurableRegionLog<R>,
        bytes: usize,
    ) -> Result<GcSmallCopyProgress> {
        ensure!(
            (56..=MAX_GC_COPY_INCREMENT).contains(&bytes),
            "invalid raw copy batch budget"
        );
        ensure!(
            self.scope.incarnation_high == log.storage_incarnation.high
                && self.scope.incarnation_low == log.storage_incarnation.low,
            "raw copy batch storage incarnation mismatch"
        );
        if self.reservation.is_none() {
            #[cfg(test)]
            let _timer = copy_measurement::enter(copy_measurement::Phase::Allocate);
            ensure!(!self.records.is_empty(), "raw copy batch already finished");
            let reservation = log
                .region
                .gc_reserve_raw_copy(u32::try_from(self.payload.len())?)?;
            let extent = reservation.extent();
            ensure!(
                extent.len as usize == self.payload.len(),
                "raw copy batch reservation mismatch"
            );
            let block_size = log.region.view().block_size();
            let mut offset = extent.offset as usize;
            for record in &mut self.records {
                record.chunk = extent.chunk;
                record.generation = extent.generation;
                record.block = extent
                    .block
                    .checked_add(u32::try_from(offset / block_size)?)
                    .context("raw copy batch block overflow")?;
                record.offset = u32::try_from(offset % block_size)?;
                offset += record.len as usize;
            }
            self.reservation = Some(reservation);
            return Ok(GcSmallCopyProgress::default());
        }
        if self.written < self.payload.len() {
            #[cfg(test)]
            let _timer = copy_measurement::enter(copy_measurement::Phase::Copy);
            let end = (self.written + bytes).min(self.payload.len());
            log.region.gc_write_raw_copy(
                self.reservation.as_mut().unwrap(),
                self.written,
                &self.payload[self.written..end],
            )?;
            let written = end - self.written;
            self.written = end;
            return Ok(GcSmallCopyProgress {
                bytes: written,
                completed: None,
            });
        }
        if let Some(&reference) = self.records.get(self.verified.len()) {
            #[cfg(test)]
            let _timer = copy_measurement::enter(copy_measurement::Phase::Readback);
            if self.validation.is_none() {
                self.validation = Some(GcObjectValidation::from_reference(reference, true)?);
            }
            let mapped = crate::runtime::vm::block_region::MappedGcReadBackend::from_view(
                &log.region.view(),
            )?;
            let progress = self.validation.as_mut().unwrap().step(
                &BlockRegionBackendView::new(&mapped),
                bytes,
                1,
            )?;
            if progress.done {
                self.verified
                    .push(self.validation.take().unwrap().finish()?);
            }
            return Ok(GcSmallCopyProgress {
                bytes: progress.bytes,
                completed: None,
            });
        }
        #[cfg(test)]
        let _timer = copy_measurement::enter(copy_measurement::Phase::Finish);
        let view = log.region.view();
        let mapped = view
            .mapped_region_source()
            .context("GC copy requires mapped storage")?;
        for proof in &self.verified {
            proof.check(&view)?;
        }
        let block_size = view.block_size() as u64;
        log.region
            .gc_finish_raw_copy(self.reservation.take().unwrap())?;
        let mut completed = Vec::with_capacity(self.verified.len());
        for mut proof in self.verified.drain(..) {
            proof.unpublished = false;
            let reference = proof.reference();
            let source = PersistentObjectRecordSource {
                mapped_source: mapped.clone(),
                location: PersistentObjectRecordLocation {
                    data_block: reference.block,
                    data_offset: reference.offset,
                    data_record_offset: u64::from(reference.block)
                        .checked_mul(block_size)
                        .and_then(|n| n.checked_add(u64::from(reference.offset)))
                        .context("batched GC mapped source offset overflow")?,
                    record_len: u64::from(reference.len) - 24,
                },
            };
            completed.push((proof, source));
        }
        self.records.clear();
        self.poisoned = true;
        Ok(GcSmallCopyProgress {
            bytes: 0,
            completed: Some(completed),
        })
    }
}

impl<R: DurableRegionStorage> DurableRegionLog<R> {
    pub(crate) fn gc_small_copy_step_in_region(
        &mut self,
        batch: &mut GcSmallCopyBatch,
        bytes: usize,
    ) -> Result<GcSmallCopyProgress> {
        self.with_shared_storage_lock(|log| batch.step(log, bytes))
    }
}

impl TxDurableLog {
    pub(crate) fn gc_small_copy_step(
        &mut self,
        batch: &mut GcSmallCopyBatch,
        bytes: usize,
    ) -> Result<GcSmallCopyProgress> {
        self.storage.gc_small_copy_step(batch, bytes)
    }

    pub(crate) fn buffer_small_gc_copy(
        &self,
        source: &GcValidatedObject,
        buffer: &mut Vec<u8>,
    ) -> Result<()> {
        let reference = source.reference();
        let len = usize::try_from(reference.len)?;
        ensure!(
            !source.unpublished
                && len <= MAX_GC_COPY_INCREMENT
                && buffer.len() <= MAX_GC_COPY_INCREMENT - len,
            "small raw copy source exceeds buffer"
        );
        self.gc_page_reader()?
            .with_region_view(reference.region, |view| {
                source.check(view)?;
                let geometry = checked_object_extent(view, reference, false)?;
                view.with_mapped_slice(geometry.absolute, reference.len as usize, &mut |bytes| {
                    buffer.extend_from_slice(bytes);
                    Ok(())
                })
            })
    }
}
