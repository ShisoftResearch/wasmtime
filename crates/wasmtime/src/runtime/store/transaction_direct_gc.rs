//! Exclusive moving strategy selected at compilation. Automatic compaction
//! follows completed tracing; the explicit step relocates unfinished logical E.
use super::*;
use crate::runtime::transaction::TransactionPersistentGcReport;
use crate::runtime::transaction::direct_address::DirectRef;
use crate::runtime::transaction::moving_test_crash;

impl StoreOpaque {
    pub(super) fn compact_direct_persistent_graph(
        &mut self,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<()> {
        self.compact_direct_graph(report, false)
    }

    pub(super) fn relocate_tracing_transaction_objects(
        &mut self,
    ) -> Result<TransactionPersistentGcReport> {
        self.ensure_persistent_transaction_gc_ready()?;
        self.transaction_state()
            .validate_unfinished_direct_trace()?;
        let _attachment = self
            .transaction_region_runtime()
            .begin_direct_reference_relocation()?;
        let mut report = TransactionPersistentGcReport::default();
        self.compact_direct_graph(&mut report, true)?;
        Ok(report)
    }

    fn compact_direct_graph(
        &mut self,
        report: &mut TransactionPersistentGcReport,
        tracing: bool,
    ) -> Result<()> {
        let started = std::time::Instant::now();
        let config = self.transaction_config.clone();
        let admission = {
            let (state, objects) = self.transaction_state_and_object_table_mut();
            if tracing {
                state.begin_direct_trace_moving_gc(objects)?
            } else {
                state.begin_direct_moving_gc(objects)?
            }
        };
        let trace = if tracing {
            Some(
                self.transaction_state_and_object_table_mut()
                    .0
                    .checkpoint_direct_trace(report)?,
            )
        } else {
            None
        };
        let trace_epoch = report.epoch;
        let prepared = {
            let (state, objects) = self.transaction_state_and_object_table_mut();
            state.prepare_direct_moving_collection(objects, &admission, &config, trace)?
        };
        let Some(prepared) = prepared else {
            let (state, _) = self.transaction_state_and_object_table_mut();
            if tracing {
                state.finish_direct_trace_move(state.direct_moving_epoch()?);
            } else {
                state.finish_direct_moving_epoch(report.epoch);
                admission.runtime().set_durable_gc_pending(false)?;
            }
            return Ok(());
        };
        let relocation = prepared.relocation().clone();
        let copied_objects = prepared.copied_objects;
        let copied_bytes = prepared.copied_bytes;
        let epoch = prepared.epoch();
        let next_epoch_floor = epoch.checked_add(1).context("moving GC epoch exhausted")?;
        let runtime = admission.runtime().clone();
        moving_test_crash("before-seal");
        let displaced = self.publish_direct_reference_transform_admitted(
            |raw| match DirectRef::decode(raw)? {
                DirectRef::Persistent(_) => relocation
                    .get(&raw)
                    .copied()
                    .context("moving RAM root is outside the prepared physical closure"),
                _ => Ok(raw),
            },
            move |state, objects| prepared.publish(state, objects, &runtime),
        )?;
        moving_test_crash("after-ram");
        // Backing Arcs and displaced heap cells drop outside runtime/install
        // locks, after every root has its replacement word.
        drop(displaced);
        {
            let (state, _) = self.transaction_state_and_object_table_mut();
            state.retire_direct_moving_sources(&admission, report)?;
            if tracing {
                state.finish_direct_trace_move(next_epoch_floor);
            } else {
                state.finish_direct_moving_epoch(next_epoch_floor);
            }
        }
        if !tracing {
            admission.runtime().set_durable_gc_pending(false)?;
        }
        report.copied_objects += copied_objects;
        report.copied_bytes += copied_bytes;
        report.control_finalize_nanos +=
            u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        // Public progress keeps the trace cycle; movement has separate authority.
        report.epoch = trace_epoch;
        report.complete = !tracing;
        report.transactions_allowed = !tracing;
        Ok(())
    }
}

#[cfg(all(test, feature = "cranelift", feature = "wat", unix))]
mod tests;
