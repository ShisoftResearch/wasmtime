//! An exclusive physical relocation of a still unfinished logical E graph.
//! The acknowledged tracer frontier is retained; only its backing is replaced.
use super::*;
use persist::direct_trace_rebind::TraceMoveRequest;

impl TransactionState {
    /// Over in-place homes, whether the moving control bootstrap (the first
    /// GC call of a store without a selected seal) must wait, for the causes
    /// of the moving epoch (`direct_move_deferral`): its admission is the
    /// epoch's. Always `None` elsewhere, and once bootstrap has run.
    #[inline(always)]
    pub(crate) fn direct_bootstrap_deferral(
        &mut self,
    ) -> Result<Option<super::direct_moving_gc::DirectMoveDeferral>> {
        if !super::super::components::derived::MOVE_NEEDS_DRAINED_HOMES
            || self.direct_bootstrap_checked
        {
            return Ok(None);
        }
        let reader = self.durable_log.gc_page_reader()?;
        if crate::runtime::vm::block_region::ValidatedControlBundle::read_selected(&reader, 0)?
            .is_some()
        {
            return Ok(None);
        }
        self.direct_move_deferral()
    }

    /// Initial control authority precedes E capture. This avoids manufacturing
    /// a historical baseline when the first unfinished cycle is relocated.
    pub(crate) fn bootstrap_direct_moving_control(
        &mut self,
        objects: &mut ObjectTable,
        config: &TransactionConfig,
    ) -> Result<()> {
        // A bounded mark increment must not revalidate the entire flat control
        // inventory merely to learn that bootstrap already ran. This hint grants
        // no publication/source authority; prepare_move always reads the head.
        if self.direct_bootstrap_checked {
            return Ok(());
        }
        let reader = self.durable_log.gc_page_reader()?;
        if crate::runtime::vm::block_region::ValidatedControlBundle::read_selected(&reader, 0)?
            .is_some()
        {
            self.direct_bootstrap_checked = true;
            return Ok(());
        }
        // Over in-place homes the admission requires a drained home version
        // store (`ensure_drained_homes_for_move`): the bootstrap seal becomes
        // the recovery authority, and recovery replays no image logged before
        // its cut. The caller checked `direct_bootstrap_deferral`.
        let admission = self.begin_direct_moving_gc(objects)?;
        let runtime = admission.runtime();
        let epoch = self.direct_moving_epoch()?;
        self.gc_epoch_floor = epoch.checked_add(1).context("bootstrap epoch exhausted")?;
        self.direct_bootstrap = Some(control_capture::ControlCaptureCycle::Initializing(
            persist::ControlInitializationCursor::begin(
                &mut self.durable_log,
                runtime,
                admission.permit(),
            )?,
        ));
        loop {
            match self.direct_bootstrap.as_mut().unwrap() {
                control_capture::ControlCaptureCycle::Initializing(initializing) => {
                    // This exclusive moving bootstrap is synchronous, but it
                    // drains the same initialization core as bounded callers.
                    if initializing
                        .step(
                            admission.permit(),
                            durable_gc::ReadBudget {
                                bytes: u64::MAX,
                                work: u64::MAX,
                            },
                        )?
                        .done
                    {
                        let Some(control_capture::ControlCaptureCycle::Initializing(initializing)) =
                            self.direct_bootstrap.take()
                        else {
                            unreachable!()
                        };
                        let initialized =
                            initializing.finish(&mut self.durable_log, admission.permit())?;
                        self.direct_bootstrap =
                            Some(control_capture::ControlCaptureCycle::Preparing(
                                control_capture::PreparedControlCapture::from_initialized(
                                    initialized,
                                    epoch,
                                ),
                            ));
                    }
                }
                control_capture::ControlCaptureCycle::Preparing(prepared) => {
                    let progress =
                        prepared.step(&mut self.durable_log, runtime, objects, 64 * 1024)?;
                    if progress.ready {
                        let finalizing = control_capture::FinalControlCapture::from_prepared(
                            prepared,
                            admission.permit(),
                            &reader,
                        )?;
                        self.direct_bootstrap =
                            Some(control_capture::ControlCaptureCycle::Finalizing(finalizing));
                    }
                }
                control_capture::ControlCaptureCycle::Finalizing(finalizing) => {
                    let progress = finalizing.step_budgeted(
                        &mut self.durable_log,
                        runtime,
                        admission.permit(),
                        config,
                        runtime.persistent_object_allocation_frontier()?,
                        self.gc_epoch_floor,
                        durable_gc::ReadBudget {
                            bytes: u64::MAX,
                            work: u64::MAX,
                        },
                    )?;
                    if progress.install_ready {
                        self.durable_log.install_control_publication(
                            runtime,
                            &mut finalizing.verified,
                            || {},
                        )?;
                        break;
                    }
                }
            }
        }
        self.direct_bootstrap = None;
        self.direct_bootstrap_checked = true;
        self.finish_direct_moving_epoch(self.gc_epoch_floor);
        runtime.set_durable_gc_pending(false)?;
        Ok(())
    }

    /// Before an exclusive offset relocation: the bound collector releases
    /// marker state that reads E's physical backing
    /// (`CollectorTrace::quiesce_for_relocation`). Nothing to do without an
    /// unfinished cycle.
    pub(crate) fn quiesce_trace_for_relocation(
        &mut self,
        collector: TransactionPersistentCollector,
    ) -> Result<()> {
        let Some(cycle) = self.paged_gc.as_mut() else {
            return Ok(());
        };
        collector::dispatch_collector!(
            collector,
            C => <C as CollectorTrace>::quiesce_for_relocation(cycle)
        )
    }

    pub(crate) fn validate_unfinished_direct_trace(&self) -> Result<()> {
        let cycle = self
            .paged_gc
            .as_ref()
            .context("relocation requires an active E tracing cycle")?;
        ensure!(
            !cycle.interleave
                && !cycle.collector.complete()
                && matches!(
                    cycle.collector.report().phase,
                    durable_gc::GcPhase::Roots | durable_gc::GcPhase::Marking
                )
                && cycle.retained_view.is_some()
                && cycle.control.is_none()
                && cycle.retirement_control.is_none()
                && self.gc_capture.is_none()
                && !self.gc_maintenance_replay,
            "relocation requires an unfinished exclusive E trace"
        );
        Ok(())
    }

    /// Moving a physical cohort never acknowledges uncommitted tracing work.
    /// Flush the exact working frontier first, without scanning another edge.
    pub(crate) fn checkpoint_direct_trace(
        &mut self,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceMoveRequest> {
        self.validate_unfinished_direct_trace()?;
        let cycle = self.paged_gc.as_mut().unwrap();
        loop {
            Self::flush_paged_gc(&mut self.durable_log, cycle, report)?;
            let progress = cycle.collector.report();
            if !progress.checkpoint_active
                && progress.buffered_work == 0
                && progress.dirty_pages == 0
            {
                break;
            }
        }
        let manifest = cycle
            .collector
            .manifest_ref()
            .context("trace has no committed progress manifest")?;
        let reader = self.durable_log.gc_page_reader()?;
        let mut original_cut = Vec::new();
        let mut store = reader;
        visit_recovery_context(
            &mut store,
            decode_retained_view_ref(cycle.collector.context())?,
            ContextTag::View,
            |_, part| {
                original_cut.extend_from_slice(part);
                Ok(())
            },
        )?;
        report.epoch = cycle.collector.epoch();
        report.marked_objects = cycle.collector.report().discovered;
        Ok(TraceMoveRequest {
            tracing_epoch: cycle.collector.epoch(),
            view: cycle.collector.view(),
            context: cycle.collector.context().to_vec(),
            original_cut,
            manifest,
        })
    }

    pub(crate) fn finish_direct_trace_move(&mut self, next_epoch_floor: u64) {
        self.gc_epoch_floor = self.gc_epoch_floor.max(next_epoch_floor);
        self.publication_recovery_required = false;
        self.direct_moving_publication = None;
        self.direct_moving_retirement = None;
        // paged_gc, its logical cursor/marks, and durable_gc_pending remain.
    }
}
