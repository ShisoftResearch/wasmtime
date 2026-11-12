//! Automatic forget-only successor, after complete capture/retirement.
//!
//! Integration: transfer the retirement cursor's PreparationExclusion through
//! into_capture; pass its owned barrier to try_reserve BEFORE another PGC step.
//! A fresh barrier also works, but every non-maintenance suffix is authenticated
//! here. A deferral leaves the barrier with the caller. No arbitrary payloads,
//! complete-capture boolean, ordinary synthetic certificate, or unreserved write.
//!
//! All inventory/encoding work is synchronous and metadata-sized. The publication
//! state machine performs one reserved operation per step and retains uncertain
//! operations for exact retry. Only verified installation releases admission.
use super::super::PersistentRootKey;
use super::*;
use crate::runtime::transaction::region_runtime::TransactionRegionRuntime;
use crate::runtime::vm::block_region::{
    CaptureBarrier, ControlPhysicalInventory, ControlReservation, GC_CARRIER_STREAM,
    GC_CONTROL_STREAM, StreamForgettingWitness, ValidatedControlBundle, VerifiedControlPublication,
};
use gc_control::*;
use gc_control_writer::ControlPublicationPlan;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ForgetDeferred {
    NoSelectedAuthority,
    NoEligibleNames,
    ActiveSourceGuards,
    HeaderlessAssignment {
        stream: u32,
    },
    /// Complete capture, rather than a fact-preserving successor, is necessary.
    UncapturedStream {
        scope: ControlScope,
        stream: u32,
    },
    UncoveredHistory {
        scope: ControlScope,
        stream: u32,
    },
}

#[derive(Debug)]
pub(crate) enum ForgetStart {
    Deferred(ForgetDeferred),
    Reserved(AutomaticForgetControl),
}

/// Owns the actual reserved B, including exclusion and uncertain-write state.
/// No public constructor can manufacture this from an encoded plan alone.
pub(crate) struct AutomaticForgetControl {
    reservation: Option<ControlReservation<'static>>,
    verified: Option<VerifiedControlPublication<'static>>,
    uncertain: bool,
    written: bool,
    installed: bool,
}

impl core::fmt::Debug for AutomaticForgetControl {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AutomaticForgetControl")
            .field("reserved", &self.reservation.is_some())
            .field("verified", &self.verified.is_some())
            .field("uncertain", &self.uncertain)
            .field("written", &self.written)
            .field("installed", &self.installed)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ForgetProgress {
    More,
    ReadyToInstall,
}

impl AutomaticForgetControl {
    /// Reads A itself under the real exclusion. On deferral/error before reserve,
    /// Some(barrier) remains owned by the caller. Reservation also preserves it
    /// on space refusal. No suffix is silently dropped to make this fast path fit.
    pub(crate) fn try_reserve(
        log: &TxDurableLog,
        barrier: &mut Option<CaptureBarrier<'static>>,
    ) -> Result<ForgetStart> {
        let guard = barrier.as_ref().context("forget capture barrier absent")?;
        let reader = log.gc_page_reader()?;
        guard.validate_reader(&reader)?;
        let Some(prior) = ValidatedControlBundle::read_selected(&reader, 0)? else {
            return Ok(ForgetStart::Deferred(ForgetDeferred::NoSelectedAuthority));
        };
        let mut inventories = Vec::new();
        for scope in guard.scopes() {
            let (inventory, defer) = reader.with_region_view(scope.region, |view| {
                let inventory = ControlPhysicalInventory::scan(view, scope.region)?;
                ensure!(inventory.scope == scope, "forget mapped scope changed");
                prior.validate_inventory(view, &inventory)?;
                let defer = no_suffix(&prior, view, &inventory)?;
                Ok((inventory, defer))
            })?;
            if let Some(reason) = defer {
                return Ok(ForgetStart::Deferred(reason));
            }
            inventories.push(inventory);
        }
        // Optional forgetting must not turn a valid current source lease into
        // failed GC completion. This owner/session-authenticated query is typed;
        // corrupt metadata and I/O errors above still propagate unchanged.
        // No new source lease can start under this actual GC exclusion, so a
        // false observation remains safe through strict witness construction.
        if guard.forgetting_has_source_guards()? {
            return Ok(ForgetStart::Deferred(ForgetDeferred::ActiveSourceGuards));
        }
        // A new headerless assignment cannot be omitted while raising B's F:
        // its eventual first append would otherwise look like an unknown old
        // stream. Defer rather than invent scoped Genesis membership.
        let allocator = guard.forgetting_runtime_snapshot()?;
        for (lease, bound) in &allocator.assigned {
            let represented = match bound {
                Some(scope) => prior
                    .streams()
                    .any(|s| s.scope == *scope && s.stream == lease.stream_id()),
                None => prior.contract().regions.iter().all(|scope| {
                    prior
                        .streams()
                        .any(|s| s.scope == *scope && s.stream == lease.stream_id())
                }),
            };
            if !represented {
                return Ok(ForgetStart::Deferred(
                    ForgetDeferred::HeaderlessAssignment {
                        stream: lease.stream_id(),
                    },
                ));
            }
        }
        // Checks prior absence permission, ALL non-Free allocation cells,
        // actual assigned leases/source pins/intents, canonical copy origins,
        // restored global F, and no newer PGC dependencies. Errors propagate.
        let witness = StreamForgettingWitness::read(guard, &reader, 0)?;
        let (mut contract, mut floors) = witness.project(&prior)?;
        if contract.streams.len() == prior.contract().streams.len() {
            return Ok(ForgetStart::Deferred(ForgetDeferred::NoEligibleNames));
        }
        let publisher = inventories
            .iter()
            .find(|i| i.scope.region == 0)
            .context("forget publisher region absent")?;
        let frontiers = reader.with_region_view(0, |view| {
            publisher.observe_control_frontiers(view, Some(&prior))
        })?;
        let id = ControlBatchId {
            scope: publisher.scope,
            serial: frontiers.next_control_serial,
            nonce: frontiers.next_attempt_nonce,
        };
        // B replaces only the actual observed control/carrier prefix. PGC reset,
        // application endpoints, layout retention and copy cuts stay exactly A's.
        for stream in [GC_CONTROL_STREAM, GC_CARRIER_STREAM] {
            let observed = reader.with_region_view(0, |view| {
                publisher.observe_capture_endpoint(view, stream, Some(&prior))
            })?;
            let captured = contract
                .streams
                .iter_mut()
                .find(|s| s.scope == publisher.scope && s.stream == stream)
                .context("complete authority omitted publisher maintenance namespace")?;
            captured.state = CapturedStreamState::SupersededPrefix(MaintenancePrefix {
                endpoint: observed.endpoint,
                resume: MaintenanceResume::EmptyFrontier,
                replacement: if stream == GC_CONTROL_STREAM {
                    MaintenanceReplacement::PreviousControl
                } else {
                    MaintenanceReplacement::PreviousCarriers
                },
            });
        }
        let allocator = guard.forgetting_runtime_snapshot()?;
        for floor in &mut floors {
            floor.next_stream_id = floor.next_stream_id.max(allocator.next_stream_id);
            if floor.scope == publisher.scope {
                floor.next_control_serial = id
                    .serial
                    .checked_add(1)
                    .context("forget control serial exhausted")?;
                floor.next_attempt_nonce = id
                    .nonce
                    .checked_add(1)
                    .context("forget attempt nonce exhausted")?;
            }
        }
        prior.validate_transition_forgetting(&reader, &contract, &floors, &witness)?;
        let mut payloads = carried_facts(&prior)?;
        for stream in &contract.streams {
            if let CapturedStreamState::Closed(cut) = &stream.state {
                payloads.push(ControlPayload::Cut(cut.clone()));
            }
        }
        payloads.extend(floors.into_iter().map(ControlPayload::Floors));
        payloads.push(ControlPayload::CaptureContract(contract));
        let mut batch = ControlBatchAccumulator::new(id)?;
        for (index, payload) in payloads.into_iter().enumerate() {
            batch.push(ControlCarrier {
                id,
                ordinal: u64::try_from(index)?
                    .checked_add(1)
                    .context("forget carrier ordinal exhausted")?,
                payload,
            })?;
        }
        let (envelope, carriers) = batch.finish()?;
        let plan = ControlPublicationPlan::new(envelope, carriers, &frontiers)?;
        guard.validate_reader(&reader)?;
        drop(witness);
        // The reservation initializes fresh CONTROL/CARRIER log+data successors
        // from the plan/endpoint floors. No extra PGC/copy successors are needed:
        // those classes' authority and endpoints are unchanged.
        let successors = BTreeMap::<u32, Vec<ControlSuccessorRequest>>::new();
        let reservation = log.reserve_control_publication(barrier, plan, &successors)?;
        Ok(ForgetStart::Reserved(Self {
            reservation: Some(reservation),
            verified: None,
            uncertain: false,
            written: false,
            installed: false,
        }))
    }

    /// One real reserved mutation, or fresh selected-closure verification.
    /// Failure leaves the exact claim and exclusion here, never as a bare plan.
    pub(crate) fn step(&mut self, log: &mut TxDurableLog) -> Result<ForgetProgress> {
        ensure!(!self.installed, "forget publication already installed");
        if self.verified.is_some() {
            return Ok(ForgetProgress::ReadyToInstall);
        }
        let reservation = self
            .reservation
            .as_mut()
            .context("forget reservation absent")?;
        if self.uncertain {
            if reservation.next_extent().is_some() || reservation.next_record_scope().is_some() {
                log.retry_control_step(reservation)?;
                self.uncertain = false;
                return Ok(ForgetProgress::More);
            }
            log.stabilize_control_seal(reservation)?;
            self.uncertain = false;
            self.written = true;
        } else if !self.written {
            self.uncertain = true;
            let outcome = log.publish_control_step(reservation)?;
            self.uncertain = false;
            self.written = outcome == ControlPublicationProgress::Written;
            return Ok(ForgetProgress::More);
        }
        self.verified = Some(ControlReservation::verify_finish(&mut self.reservation)?);
        Ok(ForgetProgress::ReadyToInstall)
    }

    /// B does not change resident objects/roots or GC epoch, so native/runtime
    /// atomic installation needs no caller-supplied class-discharge callback.
    pub(crate) fn install(
        &mut self,
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
    ) -> Result<()> {
        ensure!(
            !self.installed && self.verified.is_some(),
            "forget seal not ready"
        );
        log.install_control_publication(runtime, &mut self.verified, || {})?;
        self.installed = true;
        Ok(())
    }
}

/// Authenticate all physical namespaces, including provisional/data-only tails.
/// Malformed metadata is an error; a valid suffix causes explicit deferral.
fn no_suffix(
    prior: &ValidatedControlBundle,
    view: &BlockRegionBackendView<'_>,
    inventory: &ControlPhysicalInventory,
) -> Result<Option<ForgetDeferred>> {
    for (&stream, physical) in &inventory.streams {
        let scope = inventory.scope;
        let Some(captured) = prior
            .streams()
            .find(|s| s.scope == scope && s.stream == stream)
        else {
            return Ok(Some(ForgetDeferred::UncapturedStream { scope, stream }));
        };
        if scope.region == 0 && matches!(stream, GC_CONTROL_STREAM | GC_CARRIER_STREAM) {
            continue; // observed attempt frontiers and fresh endpoints cover these
        }
        let state = &captured.state;
        let (object_floor, undo_floor) = match state {
            CapturedStreamState::Closed(c) => {
                (c.next_object_data_sequence, c.next_undo_data_sequence)
            }
            CapturedStreamState::GenesisRetained {
                next_object_data_sequence,
                next_undo_data_sequence,
                ..
            } => (*next_object_data_sequence, *next_undo_data_sequence),
            CapturedStreamState::Abandoned(a) => (
                a.endpoint.next_object_data_sequence,
                a.endpoint.next_undo_data_sequence,
            ),
            CapturedStreamState::SupersededPrefix(p) => (
                p.endpoint.next_object_data_sequence,
                p.endpoint.next_undo_data_sequence,
            ),
        };
        // Exact empty PGC successor identity/links/full-span validation belongs
        // to the witness's reader-backed check. Do not equate empty allocations
        // with newer PGC records here; nonempty suffixes still defer below.
        for block in &physical.logs {
            let h = view.log_block_header(block.block)?;
            if !log_is_covered_or_empty(state, block.sequence, h.entry_count) {
                return Ok(Some(ForgetDeferred::UncoveredHistory { scope, stream }));
            }
        }
        // Empty reserved successors carry no publications. Inspect their real
        // tails, including data-only attempts which committed replay would miss.
        for (chunks, floor) in [
            (&physical.object_chunks, object_floor),
            (&physical.undo_chunks, undo_floor),
        ] {
            for (&sequence, &(block, _)) in chunks {
                if sequence >= floor {
                    let h = view.data_chunk_header(block)?;
                    if h.tail_block_delta != 0
                        || usize::try_from(h.tail_in_block)? != core::mem::size_of_val(&h)
                    {
                        return Ok(Some(ForgetDeferred::UncoveredHistory { scope, stream }));
                    }
                }
            }
        }
    }
    Ok(None)
}

fn log_is_covered_or_empty(state: &CapturedStreamState, sequence: u32, entries: u32) -> bool {
    if entries == 0 {
        return true;
    }
    let end = match state {
        CapturedStreamState::Closed(c) => Some(c.closed),
        CapturedStreamState::Abandoned(a) => a.endpoint.last_log,
        CapturedStreamState::SupersededPrefix(p) => p.endpoint.last_log,
        CapturedStreamState::GenesisRetained { .. } => None,
    };
    end.is_some_and(|p| sequence < p.sequence || (sequence == p.sequence && entries <= p.entry))
}

/// Re-encode only typed, selected A facts. Exact certificate bytes are preserved;
/// null globals, empty tables, versions and keyed sizes are not filtered away.
fn carried_facts(prior: &ValidatedControlBundle) -> Result<Vec<ControlPayload>> {
    let mut result = Vec::new();
    #[cfg(feature = "transaction-address-offset")]
    result.extend(
        prior
            .chain_members()
            .copied()
            .map(ControlPayload::ChainMember),
    );
    for copy in prior.copies() {
        result.push(ControlPayload::Copy(copy.certificate().encode()?));
    }
    #[cfg(feature = "transaction-gc-offset-moving")]
    {
        if let Some(trace) = prior.trace_rebind() {
            result.push(ControlPayload::TraceRebind(trace.payload().clone()));
        }
        for witness in prior.moves() {
            result.push(ControlPayload::Move(*witness.record()));
        }
        if let Some(epoch) = prior.moving_epoch() {
            result.push(ControlPayload::MovingEpoch(*epoch));
        }
        result.extend(
            prior
                .physical_roots()
                .iter()
                .cloned()
                .map(ControlPayload::PhysicalRoot),
        );
    }
    for root in prior.roots() {
        #[cfg(feature = "transaction-gc-offset-moving")]
        if prior
            .physical_roots()
            .iter()
            .any(|r| r.key == root.key() && r.version == root.version())
        {
            continue;
        }
        result.push(match root.key() {
            PersistentRootKey::Global {
                instance,
                global_index,
            } => ControlPayload::Global {
                instance,
                index: global_index,
                version: root.version(),
                roots: root.roots().to_vec(),
            },
            PersistentRootKey::Recovered => bail!("unkeyed recovered root cannot be carried"),
            PersistentRootKey::TableElement(key) => {
                let (instance, table, element) = key.coordinates();
                ControlPayload::Table {
                    instance,
                    table,
                    element,
                    version: root.version(),
                    roots: root.roots().to_vec(),
                }
            }
        });
    }
    for size in prior.sizes() {
        result.push(ControlPayload::Size {
            instance: size.instance(),
            memory: size.memory(),
            version: size.version(),
            pages: size.pages(),
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn abandoned() -> CapturedStreamState {
        CapturedStreamState::Abandoned(AbandonedStream {
            endpoint: CapturedEndpoint {
                last_log: Some(ControlLogPosition {
                    block: 9,
                    generation: 3,
                    sequence: 2,
                    entry: 4,
                }),
                next_log_sequence: 3,
                next_object_data_sequence: 8,
                next_undo_data_sequence: 4,
                application_commits: 1,
                next_txid: 3,
            },
            last_committed: None,
        })
    }
    #[test]
    fn forget_does_not_confuse_provisional_suffix_with_covered_end() {
        let state = abandoned();
        assert!(log_is_covered_or_empty(&state, 2, 4));
        assert!(!log_is_covered_or_empty(&state, 2, 5));
        assert!(!log_is_covered_or_empty(&state, 3, 1));
        assert!(log_is_covered_or_empty(&state, 3, 0));
    }
    #[test]
    fn forget_genesis_is_not_permission_to_drop_committed_or_provisional_entries() {
        let state = CapturedStreamState::GenesisRetained {
            first_log: None,
            next_log_sequence: 0,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        };
        assert!(!log_is_covered_or_empty(&state, 0, 1));
        assert!(log_is_covered_or_empty(&state, 0, 0));
    }
}
