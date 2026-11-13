//! Runtime half of an online control-authority installation. All encoded facts
//! have already been read from the selected semantic bundle. Native policy and
//! local collector installation join the infallible commit closure below.
use super::*;

#[derive(Debug)]
pub(crate) struct PreparedControlRuntimeAuthority {
    runtime: TransactionRegionRuntime,
    issuer: Arc<DurableStreamIssuer>,
    previous: Vec<(ControlScope, AppendPolicyRevision)>,
    replacement: Vec<(ControlScope, AppendPolicyRevision)>,
    birth_floor: u32,
    object_frontier: u64,
    envelope: super::super::persist::gc_control::ControlEnvelope,
    #[cfg(feature = "transaction-address-offset")]
    direct_chain: crate::runtime::transaction::direct_chain::PreparedDirectChainState,
}

impl TransactionRegionRuntime {
    /// The projected revisions come from the native prepared cohort. They are
    /// checked against the exact freshly selected semantic bundle, not merely
    /// a caller's scalar serial. This does not publish any runtime state.
    pub(crate) fn prepare_control_runtime_authority(
        &self,
        session: &PersistentGcCaptureSession,
        selected: &ValidatedControlBundle,
        replacement: Vec<(ControlScope, AppendPolicyRevision)>,
    ) -> Result<PreparedControlRuntimeAuthority> {
        ensure!(
            Arc::ptr_eq(&self.0, &session.runtime.0),
            "foreign control installation session"
        );
        session.validate()?;
        ensure!(
            replacement.len() == selected.contract().regions.len()
                && replacement
                    .iter()
                    .zip(&selected.contract().regions)
                    .all(|((scope, revision), expected)| scope == expected
                        && revision.batch == Some(selected.id())),
            "runtime control installation does not cover the exact selected cohort"
        );
        let birth_floor = selected.birth_floor();
        ensure!(
            birth_floor <= EXHAUSTED_DURABLE_LOG_SEGMENT_STREAM_ID,
            "selected birth floor exceeds namespace"
        );
        let object_frontier = selected
            .floors()
            .map(|f| f.next_object_id)
            .max()
            .context("selected control has no allocation floors")?;
        ensure!(
            object_frontier <= 1u64 << 60,
            "selected object allocation frontier overflow"
        );
        let registry = self.lock_log_segments()?;
        let previous = registry
            .publication_authority
            .clone()
            .context("control installation lacks bootstrapped runtime authority")?;
        ensure!(
            previous.len() == replacement.len(),
            "runtime control cohort changed size"
        );
        for ((old_scope, old), (new_scope, new)) in previous.iter().zip(&replacement) {
            ensure!(
                old_scope == new_scope && old.revision.checked_add(1) == Some(new.revision),
                "runtime control revision is not the exact successor"
            );
        }
        ensure!(
            registry
                .selected_birth_floor
                .is_none_or(|old| birth_floor >= old),
            "selected control birth floor regressed"
        );
        let issuer = registry
            .shared_issuer
            .clone()
            .context("control installation lacks shared stream issuer")?;
        #[cfg(feature = "transaction-address-offset")]
        let direct_chain = self.prepare_checkpoint_direct_chain(selected)?;
        Ok(PreparedControlRuntimeAuthority {
            runtime: self.clone(),
            issuer,
            previous,
            replacement,
            birth_floor,
            object_frontier,
            envelope: selected.envelope().clone(),
            #[cfg(feature = "transaction-address-offset")]
            direct_chain,
        })
    }
}

impl PreparedControlRuntimeAuthority {
    pub(crate) fn validate_selected(
        &self,
        selected: &ValidatedControlBundle,
        revisions: &[(ControlScope, AppendPolicyRevision)],
    ) -> Result<()> {
        ensure!(
            self.envelope == *selected.envelope() && self.replacement == revisions,
            "prepared runtime authority belongs to another selected control closure"
        );
        Ok(())
    }
    /// Called only by native prepared installation with every coordinator and
    /// native participant already locked and revalidated. Acquire every runtime
    /// lock and check every fallible condition BEFORE the first shared swap.
    /// `install_native_and_local` is an internal infallible move/swap closure;
    /// it must perform neither allocation, I/O, validation nor callbacks to users.
    pub(crate) fn commit_with_native(
        self,
        session: &PersistentGcCaptureSession,
        install_native_and_local: impl FnOnce(),
    ) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.runtime.0, &session.runtime.0),
            "foreign control installation session"
        );
        let admission = self.runtime.lock_gc_state()?;
        ensure!(
            admission.gc_active
                && admission.durable_gc_pending
                && admission.attached_stores == 1
                && admission.active_user_commits == 0
                && admission
                    .capture_session
                    .upgrade()
                    .is_some_and(|id| Arc::ptr_eq(&id, &session.identity)),
            "control installation lost its exclusive capture session"
        );
        #[cfg(feature = "transaction-address-offset")]
        self.runtime.close_user_admission_fast();
        let mut registry = self.runtime.lock_log_segments()?;
        ensure!(
            registry.publication_authority.as_ref() == Some(&self.previous)
                && registry
                    .shared_issuer
                    .as_ref()
                    .is_some_and(|issuer| Arc::ptr_eq(issuer, &self.issuer)),
            "runtime control authority changed after preparation"
        );
        let mut issued = self
            .issuer
            .next
            .lock()
            .map_err(|_| crate::format_err!("shared stream issuer poisoned"))?;
        let next = registry
            .next_log_segment_stream_id
            .max(*issued)
            .max(self.birth_floor);
        ensure!(
            next <= EXHAUSTED_DURABLE_LOG_SEGMENT_STREAM_ID,
            "control stream floor exceeds namespace"
        );
        let mut metadata = self.runtime.lock_persistent_metadata()?;
        #[cfg(feature = "transaction-address-offset")]
        let mut chain = self.runtime.direct_chain().lock_recovered_install()?;
        #[cfg(feature = "transaction-address-offset")]
        chain.validate_checkpoint(&self.direct_chain)?;
        // Selected membership replaces covered RAM nodes; the prepared state
        // also carries exact existing registrations outside this selected cut.
        // Install both in the same swap as native authority and local roots.
        #[cfg(feature = "transaction-address-offset")]
        let old_chain = chain.install(self.direct_chain);

        // All participant/runtime guards stay held until every state is moved.
        // The native closure also installs the already prepared local GC state.
        registry.invalidate_capture_observation();
        install_native_and_local();
        *issued = next;
        registry.next_log_segment_stream_id = next;
        registry.selected_birth_floor = Some(self.birth_floor);
        registry.publication_authority = Some(self.replacement);
        metadata.next_object_index = metadata.next_object_index.max(self.object_frontier);
        #[cfg(feature = "transaction-address-offset")]
        drop(chain);
        drop(metadata);
        drop(issued);
        drop(registry);
        #[cfg(feature = "transaction-address-offset")]
        self.runtime.publish_user_admission_fast(&admission);
        drop(admission);
        #[cfg(feature = "transaction-address-offset")]
        drop(old_chain);
        Ok(())
    }
}
