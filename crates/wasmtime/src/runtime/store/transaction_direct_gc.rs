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
        if self
            .transaction_state()
            .pending_direct_move_completion()
            .is_some()
        {
            return self.resume_direct_move_retirement(report, true);
        }
        // Over in-place homes the epoch waits for a drained home version
        // store and retired image bodies (`DirectMoveDeferral`). It is
        // skipped: the completed cycle stays complete (its reclamation is
        // durable) and the next completed cycle tries the epoch again; an
        // unfinished trace stays unfinished and unmoved.
        if crate::runtime::transaction::derived::MOVE_NEEDS_DRAINED_HOMES
            && let Some(cause) = self.transaction_state_mut().direct_move_deferral()?
        {
            self.transaction_state()
                .note_direct_move_deferred(cause, false);
            return Ok(());
        }
        let started = std::time::Instant::now();
        let config = self.transaction_config.clone();
        // Before admission: a collector's marker may still read the backing
        // this move retires (`PersistentCollector::quiesce_for_relocation`).
        let collector = self.selected_persistent_collector();
        self.transaction_state_mut()
            .quiesce_trace_for_relocation(collector)?;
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
        let current = prepared.current_targets().clone();
        let space = self
            .transaction_state()
            .direct_gc_address_space(admission.runtime().clone())?;
        let mut alias_pins =
            crate::runtime::transaction::persist::direct_address::DirectSourcePins::default();
        let copied_objects = prepared.copied_objects;
        let copied_bytes = prepared.copied_bytes;
        let epoch = prepared.epoch();
        let next_epoch_floor = epoch.checked_add(1).context("moving GC epoch exhausted")?;
        let runtime = admission.runtime().clone();
        moving_test_crash("before-seal");
        let displaced = self.publish_direct_reference_transform_admitted(
            |raw| match DirectRef::decode(raw)? {
                DirectRef::Persistent(reference) => {
                    let pin = space.resolve(reference,
                        crate::runtime::transaction::persist::direct_address::DirectSourceAdmission::Gc(admission.permit()))?;
                    let target = current.get(&pin.identity().object_index).copied()
                        .context("moving RAM alias has no authenticated current copy")?;
                    alias_pins.retain(pin)?;
                    Ok(target)
                },
                _ => Ok(raw),
            },
            move |state, objects| prepared.publish(state, objects, &runtime),
        )?;
        moving_test_crash("after-ram");
        // Backing Arcs and displaced heap cells drop outside runtime/install
        // locks, after every root has its replacement word.
        let topology = displaced.into_retirement_topology();
        drop(alias_pins);
        let completion = topology.completion(next_epoch_floor, trace_epoch, tracing);
        let done = {
            let (state, _) = self.transaction_state_and_object_table_mut();
            let done =
                state.retire_direct_moving_sources(topology, completion, &admission, report)?;
            if done && tracing {
                state.finish_direct_trace_move(next_epoch_floor);
            } else if done {
                state.finish_direct_moving_epoch(next_epoch_floor);
            }
            done
        };
        if done && !tracing {
            admission.runtime().set_durable_gc_pending(false)?;
        }
        report.copied_objects += copied_objects;
        report.copied_bytes += copied_bytes;
        report.control_finalize_nanos +=
            u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        // Public progress keeps the trace cycle; movement has separate authority.
        report.epoch = trace_epoch;
        report.complete = done && !tracing;
        report.transactions_allowed = done && !tracing;
        Ok(())
    }

    pub(super) fn resume_direct_move_retirement(
        &mut self,
        report: &mut TransactionPersistentGcReport,
        allow_work: bool,
    ) -> Result<()> {
        let completion = self
            .transaction_state()
            .pending_direct_move_completion()
            .context("moving retirement completion missing")?;
        report.epoch = completion.trace_epoch;
        report.complete = false;
        report.transactions_allowed = false;
        if !allow_work {
            return Ok(());
        }
        let started = std::time::Instant::now();
        let admission = self
            .transaction_state()
            .begin_direct_move_retirement_resume()?;
        let (state, _) = self.transaction_state_and_object_table_mut();
        if state.resume_direct_moving_sources(&admission, report)? {
            if completion.tracing {
                state.finish_direct_trace_move(completion.next_epoch_floor);
            } else {
                state.finish_direct_moving_epoch(completion.next_epoch_floor);
                admission.runtime().set_durable_gc_pending(false)?;
                report.complete = true;
                report.transactions_allowed = true;
            }
        }
        report.control_retire_nanos +=
            u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        Ok(())
    }
}

#[cfg(all(test, feature = "cranelift", feature = "wat", unix))]
mod tests;
