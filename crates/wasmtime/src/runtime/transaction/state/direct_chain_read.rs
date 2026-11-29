//! Snapshot reads and write-source copies from the physical offset chain.
#![cfg(feature = "transaction-address-offset")]

use super::*;
use crate::runtime::transaction::direct_address::DirectRef;
use crate::runtime::transaction::object_value::{
    OBJECT_VALUE_ABI_LIVE_REF_KIND_I31, OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
    OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED, OBJECT_VALUE_ABI_TAG_REF, ObjectValueAbi,
};
use crate::runtime::transaction::persist::direct_address::user_read::{
    DirectBorrowedRead, DirectSelectionKey, DirectSelectionOutcome, DirectUserReadScope,
    DirectUserRecord,
};

// Bound only the managed mechanism. Longer histories retain the normal leased
// selection path; this is not a wall-clock bound or a new GC protocol.
const DIRECT_MUTATOR_NAVIGATION_HOPS: usize = 32;

enum ManagedDirectRead {
    Unavailable,
    Staged(ObjectId),
    Value(ObjectReadResult, Option<ObjectValueAbi>),
    /// Warm numeric slot already in the builtin's return ABI.
    Abi(ObjectValueAbi),
}

/// A persistent direct read. `ScalarAbi` carries a validated numeric slot whose
/// durable and live ABI coincide; it never holds a reference or i31.
#[derive(Debug)]
pub(crate) enum DirectReferenceRead {
    ScalarAbi(ObjectValueAbi),
    Value(ObjectValue, Option<ObjectValueAbi>),
}

impl DirectReferenceRead {
    pub(crate) fn into_value_and_abi(self) -> Result<(ObjectValue, Option<ObjectValueAbi>)> {
        Ok(match self {
            Self::ScalarAbi(abi) => (abi.to_object_value()?, Some(abi)),
            Self::Value(value, abi) => (value, abi),
        })
    }
}
use crate::runtime::transaction::persist::direct_address::{
    DirectObjectReadResult, DirectObjectValue,
};

impl TransactionState {
    /// Projects a visible physical version without consulting the RAM object
    /// history. Staged and volatile references keep the ordinary value path.
    pub(crate) fn read_direct_reference_value(
        &mut self,
        objects: &mut ObjectTable,
        raw: u64,
        request: ObjectRead,
    ) -> Result<Option<DirectReferenceRead>> {
        crate::runtime::transaction::read_cost_event!(DirectRequest);
        let DirectRef::Persistent(reference) = DirectRef::decode(raw)? else {
            crate::runtime::transaction::read_cost_event!(DirectNonPersistent);
            return Ok(None);
        };
        if matches!(
            request,
            ObjectRead::StructField(_) | ObjectRead::ArrayElement(_)
        ) {
            match self.try_managed_direct_read(objects, raw, reference, request)? {
                ManagedDirectRead::Abi(abi) => {
                    return Ok(Some(DirectReferenceRead::ScalarAbi(abi)));
                }
                ManagedDirectRead::Value(value, abi) => {
                    return Ok(Some(DirectReferenceRead::Value(value.into_value()?, abi)));
                }
                ManagedDirectRead::Staged(_) => return Ok(None),
                ManagedDirectRead::Unavailable => {}
            }
        }
        // The leased slow path may navigate an arbitrarily long history.
        crate::runtime::transaction::read_cost_event!(StrictFallback);
        self.suspend_direct_mutator_segment()?;
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct read requires an attached storage runtime")?
            .clone();
        let permit = runtime.begin_user_transaction_region()?;
        let homes = current_image_store(&runtime);
        if homes.is_some() {
            // Delayed install under MVCC reads homes through the store.
            self.attach_home_store_source();
        }
        let space = self.durable_log.direct_user_address_space(runtime)?;
        let scope = space.scope(&permit)?;
        let pinned = scope.resolve(reference)?;
        let object = pinned.identity();
        if self.staged_objects.contains_key(&object) {
            return Ok(None);
        }
        let granule = GranuleId::Object { object_id: object };
        ensure!(
            self.owns_granule_read(granule),
            "transactional object read permission was not acquired"
        );
        let version = self.current_object_version_for_granule(granule, objects)?;
        self.validate_active_read(granule, version)?;
        let context = self.active_visibility_read_context()?;
        let (value, abi) = read_selected_direct_request(
            &scope,
            pinned,
            &context,
            object,
            request,
            homes.as_deref(),
        )?;
        Ok(Some(DirectReferenceRead::Value(value.into_value()?, abi)))
    }

    /// A read by identity of a durable object under MVCC
    /// (`ObjectAccessAddressing::read_durable_object`): the member of its
    /// physical chain visible at the snapshot, selected exactly as a direct
    /// read of the object's word selects it (walk to the chain's tail, then
    /// back to the newest member committed at or before the snapshot).
    /// `None` when the object has no member in the region's chain registry
    /// (no physical chain holds its versions: a persistent record published
    /// outside a chain, e.g. by the file-backed fixtures, or none yet) or no
    /// persistent record; the visibility layer answers then, as before.
    ///
    /// Why the current record is not enough: it is the newest *installed*
    /// member. An MVCC commit installs its directory entries before it
    /// publishes its timestamp, one object at a time, and every later
    /// commit replaces them again, so a reader at snapshot `s` could see a
    /// version stamped above `s` for one object and the version at `s` for
    /// another (one side of a transfer). Every member stamped at or below
    /// `s` is decided and reachable from the record: ordered publication
    /// sets the visible timestamp only past decided prefixes, a member is
    /// installed (its forward cell set) before its decision, and GC keeps
    /// what a live snapshot can select.
    #[inline(never)]
    pub(crate) fn read_durable_object_at_snapshot(
        &mut self,
        objects: &mut ObjectTable,
        object: ObjectId,
        request: ObjectRead,
    ) -> Result<Option<ObjectReadResult>> {
        // A Store whose own log does not map the region (an in-memory
        // observer of a shared runtime in the fixtures) cannot navigate a
        // physical chain; its commits keep their history in the domains.
        if !self.has_native_direct_storage() {
            return Ok(None);
        }
        let Some(runtime) = self.shared_region_runtime.as_ref() else {
            return Ok(None);
        };
        if !runtime.direct_chain().has_object(object)? {
            return Ok(None);
        }
        let Some(raw) = self.direct_persistent_reference_for_object(objects, object)? else {
            return Ok(None);
        };
        Ok(match request {
            ObjectRead::Payload => Some(ObjectReadResult::Payload(
                self.read_payload_from_direct_reference(objects, raw)?,
            )),
            ObjectRead::ArrayLen => self
                .read_direct_array_len(objects, raw)?
                .map(ObjectReadResult::Len),
            ObjectRead::StructField(_) | ObjectRead::ArrayElement(_) => self
                .read_direct_reference_value(objects, raw, request)?
                .map(|read| {
                    read.into_value_and_abi()
                        .map(|(value, _)| ObjectReadResult::Value(value))
                })
                .transpose()?,
        })
    }

    /// Whether a read by identity of the in-place home `object` (MVCC with
    /// Undo or Redo) must select through the object's word
    /// (`read_durable_object_at_snapshot`) instead of the visibility layer.
    ///
    /// The visibility layer (`in_place::select`: the home version store,
    /// the MVCC domains, else the home) does not know when the home was
    /// born: a graph commit (birth or promotion) writes the home as a chain
    /// record, which the domains drop. So it is wrong in exactly two cases,
    /// both of which the word path's birth check gets right
    /// (`graph_commit_read_tests`):
    ///
    /// - the snapshot is older than the home's birth: with no store chain it
    ///   returns the home, and with one the first pre-image, stamped with the
    ///   coordinator baseline, both versions the snapshot must not see;
    /// - the domains hold a version visible at the snapshot, i.e. the
    ///   object's volatile history before its promotion: it shadows the
    ///   promotion's version and every later in-place one while the store
    ///   has no chain for the object.
    ///
    /// Otherwise the visibility layer is right and cheaper (it needs no
    /// leased source admission, `40e8372d6d`). Births and promotions are the
    /// only chain members of an in-place home, so the registry's newest
    /// committed timestamp of the object is its birth.
    pub(crate) fn in_place_identity_read_needs_word(&mut self, object: ObjectId) -> Result<bool> {
        if !self.has_native_direct_storage() {
            return Ok(false);
        }
        let Some(runtime) = self.shared_region_runtime.clone() else {
            return Ok(false);
        };
        let context = self.active_visibility_read_context()?;
        if runtime
            .direct_chain()
            .latest_object_timestamp(object)?
            .is_some_and(|born| born > context.snapshot)
        {
            return Ok(true);
        }
        Ok(context
            .visibility
            .read_object_history(context.snapshot, object, ObjectRead::Payload)?
            .is_some())
    }

    /// Copies the snapshot-visible source into the transaction's write
    /// workspace. This does not introduce another committed payload history.
    pub(crate) fn prepare_direct_write_source(
        &mut self,
        objects: &mut ObjectTable,
        raw: u64,
    ) -> Result<()> {
        let DirectRef::Persistent(_) = DirectRef::decode(raw)? else {
            return Ok(());
        };
        let object = self.object_id_for_transaction_ref_handle(objects, raw)?;
        if self.staged_objects.contains_key(&object) {
            return Ok(());
        }
        let payload = self.read_payload_from_direct_reference(objects, raw)?;
        self.stage_object_payload(objects, object, payload)?;
        Ok(())
    }

    pub(crate) fn read_payload_from_direct_reference(
        &mut self,
        objects: &mut ObjectTable,
        raw: u64,
    ) -> Result<ObjectPayload> {
        // Bulk reads never carry the managed segment's retained admission into
        // their normal leased traversal or payload allocation.
        self.suspend_direct_mutator_segment()?;
        let DirectRef::Persistent(reference) = DirectRef::decode(raw)? else {
            let object = self.object_id_for_transaction_ref_handle(objects, raw)?;
            return self.read_object_payload(objects, object);
        };
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct read requires attached storage")?
            .clone();
        let permit = runtime.begin_user_transaction_region()?;
        let homes = current_image_store(&runtime);
        if homes.is_some() {
            // Delayed install under MVCC reads homes through the store.
            self.attach_home_store_source();
        }
        let space = self.durable_log.direct_user_address_space(runtime)?;
        let scope = space.scope(&permit)?;
        let record = scope.resolve(reference)?;
        let object = record.identity();
        if let Some(staged) = self.staged_objects.get(&object) {
            return Ok(staged.payload().clone());
        }
        let granule = GranuleId::Object { object_id: object };
        ensure!(
            self.owns_granule_read(granule),
            "transactional object read permission was not acquired"
        );
        let version = self.current_object_version_for_granule(granule, objects)?;
        self.validate_active_read(granule, version)?;
        let context = self.active_visibility_read_context()?;
        read_selected_direct_request(
            &scope,
            record,
            &context,
            object,
            ObjectRead::Payload,
            homes.as_deref(),
        )?
        .0
        .into_payload()
    }

    pub(crate) fn read_direct_array_len(
        &mut self,
        objects: &mut ObjectTable,
        raw: u64,
    ) -> Result<Option<usize>> {
        let DirectRef::Persistent(reference) = DirectRef::decode(raw)? else {
            crate::runtime::transaction::read_cost_event!(DirectNonPersistent);
            return Ok(None);
        };
        match self.try_managed_direct_read(objects, raw, reference, ObjectRead::ArrayLen)? {
            ManagedDirectRead::Value(value, _) => return Ok(Some(value.into_len()?)),
            ManagedDirectRead::Abi(_) => bail!("direct array length produced a scalar slot"),
            ManagedDirectRead::Staged(object) => {
                return Ok(Some(self.read_array_len(objects, object)?));
            }
            ManagedDirectRead::Unavailable => {}
        }
        crate::runtime::transaction::read_cost_event!(StrictFallback);
        self.suspend_direct_mutator_segment()?;
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct length requires attached storage")?
            .clone();
        let permit = runtime.begin_user_transaction_region()?;
        let homes = current_image_store(&runtime);
        if homes.is_some() {
            // Delayed install under MVCC reads homes through the store.
            self.attach_home_store_source();
        }
        let space = self.durable_log.direct_user_address_space(runtime)?;
        let scope = space.scope(&permit)?;
        let record = scope.resolve(reference)?;
        let object = record.identity();
        if self.staged_objects.contains_key(&object) {
            return Ok(Some(self.read_array_len(objects, object)?));
        }
        let granule = GranuleId::Object { object_id: object };
        ensure!(
            self.owns_granule_read(granule),
            "transactional object read permission was not acquired"
        );
        let version = self.current_object_version_for_granule(granule, objects)?;
        self.validate_active_read(granule, version)?;
        let context = self.active_visibility_read_context()?;
        let (result, _) = read_selected_direct_request(
            &scope,
            record,
            &context,
            object,
            ObjectRead::ArrayLen,
            homes.as_deref(),
        )?;
        Ok(Some(result.into_len()?))
    }

    fn try_managed_direct_read(
        &mut self,
        objects: &mut ObjectTable,
        raw: u64,
        reference: crate::runtime::transaction::direct_address::PersistentDirectRef,
        request: ObjectRead,
    ) -> Result<ManagedDirectRead> {
        // In-place homes change their bytes under a cached frame or borrow
        // (`IMMUTABLE_VERSION_RECORDS`): every read takes the checked path.
        if !crate::runtime::transaction::components::derived::IMMUTABLE_VERSION_RECORDS {
            return Ok(ManagedDirectRead::Unavailable);
        }
        if let Some(value) = self.try_borrowed_direct_read(raw, request)? {
            return Ok(value);
        }
        crate::runtime::transaction::read_cost_event!(ManagedCold);
        let Some(grant) = self.direct_mutator_grant()? else {
            return Ok(ManagedDirectRead::Unavailable);
        };
        let scope = grant
            .space
            .collective_scope(&grant.guard, &grant.collective, grant.nonce)?;
        let initial = match self.cached_frame(raw) {
            Some(facts) => {
                crate::runtime::transaction::read_cost_event!(FrameHit);
                scope.attach_frame(&facts)?
            }
            None => {
                crate::runtime::transaction::read_cost_event!(FrameMiss);
                scope.resolve(reference)?
            }
        };
        ensure!(
            initial.reference() == reference,
            "direct receiver cache changes physical reference"
        );
        let object = initial.identity();
        // Persistent facts never shadow the transaction's own staged payload.
        if self.staged_objects.contains_key(&object) {
            crate::runtime::transaction::read_cost_event!(StagedRead);
            return Ok(ManagedDirectRead::Staged(object));
        }
        let granule = GranuleId::Object { object_id: object };
        ensure!(
            self.owns_granule_read(granule),
            "transactional object read permission was not acquired"
        );
        let version = self.current_object_version_for_granule(granule, objects)?;
        self.validate_active_read(granule, version)?;
        let key = self.direct_selection_key(version)?;
        // The anchor stays distinct from the snapshot-selected physical frame.
        let anchor_facts = initial.frame_facts()?;
        let selected = if let Some(facts) = self.cached_selected(raw, key) {
            crate::runtime::transaction::read_cost_event!(SelectedHit);
            Some(scope.attach_selected(&facts, reference, &key)?)
        } else {
            crate::runtime::transaction::read_cost_event!(SelectionMiss);
            match scope.select_version_from_keyed_bounded(
                initial,
                &key,
                DIRECT_MUTATOR_NAVIGATION_HOPS,
            )? {
                DirectSelectionOutcome::Selected(selected) => selected,
                DirectSelectionOutcome::StrictFallback => {
                    crate::runtime::transaction::read_cost_event!(LongNavigationFallback);
                    self.suspend_direct_mutator_segment()?;
                    return Ok(ManagedDirectRead::Unavailable);
                }
            }
        };
        if let Some(record) = selected {
            ensure!(
                record.identity() == object,
                "direct version identity mismatch"
            );
            let result = match record.read(request)? {
                DirectObjectReadResult::Value(value) => {
                    let (value, abi) =
                        project_direct_chain_value_with_cache(&scope, value, Some(self))?;
                    (ObjectReadResult::Value(value), abi)
                }
                DirectObjectReadResult::Len(length) => (ObjectReadResult::Len(length), None),
                DirectObjectReadResult::Payload(_) => {
                    bail!("managed direct path requires a scalar or length request")
                }
            };
            // Bind this body to the same CC version sampled before selection,
            // rather than labeling an older body with a later read version.
            // MVCC keeps its fixed snapshot, but permission/CC checks still run.
            let after = self.current_object_version_for_granule(granule, objects)?;
            self.validate_active_read(granule, after)?;
            if after != version {
                self.suspend_direct_mutator_segment()?;
                return Ok(ManagedDirectRead::Unavailable);
            }
            self.cache_frame(raw, anchor_facts)?;
            self.cache_selected(raw, key, record.selected_facts()?);
            let witness = if READ_WITNESSES {
                self.shared_region_runtime
                    .as_ref()
                    .context("direct read requires shared runtime")?
                    .capture_object_read_witness(
                        self.active_transaction_required()?,
                        granule,
                        version,
                    )?
            } else {
                None
            };
            if let Some(view) = record.into_borrowed_view()? {
                self.cache_borrowed(raw, view, witness)?;
            }
            return Ok(ManagedDirectRead::Value(result.0, result.1));
        }
        let after = self.current_object_version_for_granule(granule, objects)?;
        self.validate_active_read(granule, after)?;
        if after != version {
            self.suspend_direct_mutator_segment()?;
            return Ok(ManagedDirectRead::Unavailable);
        }
        self.cache_frame(raw, anchor_facts)?;
        // An older MVCC snapshot can precede the first physical promotion.
        // Consult the same volatile-period history as the normal leased path.
        if MULTIVERSION {
            let context = self.active_visibility_read_context()?;
            if let Some(value) = context.read_object_request(object, request, || Ok(None))? {
                return Ok(ManagedDirectRead::Value(value, None));
            }
        }
        bail!("direct object is not visible at transaction snapshot")
    }

    /// Reuse a selected immutable body within its admitted execution segment.
    /// This path borrows every capability; it creates no session or encoded
    /// value buffer, and does not clone/re-publish receiver facts.
    #[cfg(all(test, not(feature = "transaction-mvcc")))]
    pub(super) fn borrowed_direct_read_only_for_test(
        &mut self,
        raw: u64,
        request: ObjectRead,
    ) -> Result<bool> {
        Ok(self.try_borrowed_direct_read(raw, request)?.is_some())
    }

    fn try_borrowed_direct_read(
        &mut self,
        raw: u64,
        request: ObjectRead,
    ) -> Result<Option<ManagedDirectRead>> {
        crate::runtime::transaction::read_cost_event!(BorrowedAttempt);
        if self.terminal_commit_active {
            self.invalidate_direct_mutator();
            return Ok(None);
        }
        // Preflight may inspect whole State, but its errors are consumed only
        // after the cleanup guard owns the cache. A rejected context must drop
        // cached capabilities and actual admission just like a decoder error.
        let context = self.direct_read_snapshot().and_then(|snapshot| {
            self.active
                .context("direct read requires active transaction")
                .map(|transaction| (snapshot, transaction))
        });
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct read requires shared runtime");
        let staged = &self.staged_objects;
        let permissions = &self.read_granules;
        let Some(mut owner) = self
            .mutator
            .get_mut()
            .expect("direct mutator cache poisoned")
            .borrow_read_cache()
        else {
            crate::runtime::transaction::read_cost_event!(BorrowedNoOwner);
            return Ok(None);
        };
        let workspace = owner.workspace();
        let result = (|| {
            let (snapshot, transaction) = context?;
            let runtime = runtime?;
            let cache = owner.cache();
            let grant = cache
                .segment
                .as_ref()
                .expect("borrowed cache retains its guard");
            let Some(receiver) = cache.receivers.iter_mut().find(|r| r.raw == raw) else {
                crate::runtime::transaction::read_cost_event!(BorrowedNoReceiver);
                return Ok(None);
            };
            let Some(view) = receiver.borrowed.as_ref() else {
                // An own-write receiver never installs a borrowed view. Its
                // frame identity was authenticated under this same live
                // segment (the cache is cleared at every handoff), which is
                // all the cold path would establish before routing a staged
                // object to the transaction's own payload. Staged priority
                // precedes admission on the view path below as well.
                let object = receiver.frame.identity();
                if staged.contains_key(&object) {
                    crate::runtime::transaction::read_cost_event!(StagedRead);
                    return Ok(Some(ManagedDirectRead::Staged(object)));
                }
                crate::runtime::transaction::read_cost_event!(BorrowedNoView);
                return Ok(None);
            };
            let object = view.identity();
            if staged.contains_key(&object) {
                crate::runtime::transaction::read_cost_event!(StagedRead);
                return Ok(Some(ManagedDirectRead::Staged(object)));
            }
            let granule = GranuleId::Object { object_id: object };
            crate::runtime::transaction::read_cost_event!(ReadPermissionCheck);
            ensure!(
                permissions.contains(&granule),
                "transactional object read permission was not acquired"
            );
            let key =
                DirectSelectionKey::new(transaction.0, snapshot, workspace, view.read_version());
            if view.key() != key {
                crate::runtime::transaction::read_cost_event!(BorrowedWrongKey);
                return Ok(None);
            }
            runtime.validate_user_admission_fast(&grant.guard)?;
            // SAFETY: cold insertion authenticated anchor/source/guard/context
            // and the entire immutable payload. This private receiver belongs
            // to the unchanged borrowed owner, whose actual permit is live and
            // admission was checked above. Staged priority and permission hold.
            // This concrete callback cannot reenter State or leak mapped bytes.
            // Hold its Result (including decoder errors) until certification.
            let decoded = unsafe { view.read_admitted(request) };
            if READ_WITNESSES
                && !receiver
                    .read_witness
                    .is_some_and(|w| runtime.validate_object_read_witness(w))
            {
                // A successful canonical check of this exact selected version
                // linearizes the owned result while the authority lock is held.
                // Later changes cannot invalidate that earlier observation; the
                // next read must check/recertify again. Never adopt a raw epoch.
                receiver.read_witness = runtime.capture_object_read_witness(
                    transaction,
                    granule,
                    key.read_version(),
                )?;
                if receiver.read_witness.is_none() {
                    return Ok(None);
                }
            }
            let value = match decoded? {
                DirectBorrowedRead::ScalarAbi(abi) => {
                    return Ok(Some(ManagedDirectRead::Abi(abi)));
                }
                DirectBorrowedRead::Value(value) => value,
                DirectBorrowedRead::ColdRequired => return Ok(None),
            };
            match value {
                DirectObjectReadResult::Value(DirectObjectValue::Value(value)) => Ok(Some(
                    ManagedDirectRead::Value(ObjectReadResult::Value(value), None),
                )),
                DirectObjectReadResult::Value(value) => {
                    // Finish parent decoding and semantic certification before
                    // any child resolution. Defer insertion until this closure
                    // ends so adoption can borrow the actual destination cache.
                    let mut discovered = None;
                    let (value, abi) = project_admitted_direct_value(value, |child, identity| {
                        let is_staged = staged.contains_key(&identity);
                        crate::runtime::transaction::read_cost_event!(
                            ChildStaged,
                            u64::from(is_staged)
                        );
                        if !is_staged {
                            if let Some(target) =
                                cache.receivers.iter().find(|r| r.raw == child.as_raw())
                            {
                                crate::runtime::transaction::read_cost_event!(ChildCacheHit);
                                ensure!(
                                    target.frame.identity() == identity,
                                    "direct child cache changes cached identity"
                                );
                                return Ok(());
                            }
                        }
                        let facts = {
                            let scope = grant.space.collective_scope(
                                &grant.guard,
                                &grant.collective,
                                grant.nonce,
                            )?;
                            crate::runtime::transaction::read_cost_event!(ChildResolve);
                            let record = scope.resolve_with_cached_identity(child, identity)?;
                            if is_staged {
                                None
                            } else {
                                Some(record.frame_facts()?)
                            }
                        };
                        if let Some(facts) = facts {
                            discovered = Some((child.as_raw(), facts));
                        }
                        Ok(())
                    })?;
                    if let Some((raw, frame)) = discovered {
                        cache.insert_frame(raw, frame)?;
                    }
                    Ok(Some(ManagedDirectRead::Value(
                        ObjectReadResult::Value(value),
                        abi,
                    )))
                }
                DirectObjectReadResult::Len(length) => Ok(Some(ManagedDirectRead::Value(
                    ObjectReadResult::Len(length),
                    None,
                ))),
                DirectObjectReadResult::Payload(_) => {
                    bail!("borrowed direct path requires scalar or length request")
                }
            }
        })();
        if matches!(
            &result,
            Ok(Some(ManagedDirectRead::Value(..) | ManagedDirectRead::Abi(_)))
        ) {
            crate::runtime::transaction::read_cost_event!(BorrowedHit);
        }
        if result.is_ok() {
            owner.complete();
        }
        result
    }
}

/// The home version store an offset read consults besides the home: only
/// where it may hold a version the home lacks (`HOME_OVERLAY`: delayed
/// install, MVCC snapshots of in-place homes, validated current reads);
/// `None` in every other build, so their reads keep no store.
#[inline(always)]
fn current_image_store(
    runtime: &crate::runtime::transaction::region_runtime::TransactionRegionRuntime,
) -> Option<std::sync::Arc<crate::runtime::transaction::home_versions::SelectedHomeStore>> {
    if crate::runtime::transaction::version_store::HOME_OVERLAY {
        runtime.home_versions().cloned()
    } else {
        None
    }
}

/// `homes` is the region's home version store, where an offset read
/// consults it (`current_image_store`). A selected record is the object's
/// home, born at or before the snapshot (design D1: a singleton chain whose
/// aux birth stamp `select_version_from` checks); `read_in_place_home`
/// answers from it and the store.
fn read_selected_direct_request<'a>(
    scope: &DirectUserReadScope<'a>,
    initial: DirectUserRecord<'a>,
    context: &VisibilityReadContext,
    object: ObjectId,
    request: ObjectRead,
    homes: Option<&crate::runtime::transaction::home_versions::SelectedHomeStore>,
) -> Result<(ObjectReadResult, Option<ObjectValueAbi>)> {
    let snapshot = if MULTIVERSION { context.snapshot } else { u64::MAX };
    use crate::runtime::transaction::version_store::HOME_OVERLAY;
    // Every store branch reads the build constant first, so builds without
    // a home overlay (Zero) compile none of it.
    if let Some(record) = scope.select_version_from(initial, snapshot)? {
        ensure!(
            record.identity() == object,
            "direct version identity mismatch"
        );
        if HOME_OVERLAY {
            if let Some(homes) = homes {
                return read_in_place_home(scope, &record, context, object, request, homes);
            }
        }
        return project_direct_chain_record(scope, &record, request);
    }

    // Offset MVCC retains RAM object history only for the volatile period
    // before first promotion. It may satisfy an older snapshot when no physical
    // version is eligible, but must never shadow a selected physical version.
    // No current heap body may supply a fallback for an invisible new object.
    // Over in-place homes the home version store is not asked here: its
    // versions are all of the home, born after the snapshot.
    if HOME_OVERLAY && homes.is_some() {
        if let Some(value) = context
            .visibility
            .read_object_history(context.snapshot, object, request)?
        {
            return Ok((value, None));
        }
        bail!("direct object is not visible at transaction snapshot")
    }
    if MULTIVERSION {
        if let Some(value) = context.read_object_request(object, request, || Ok(None))? {
            return Ok((value, None));
        }
    }
    bail!("direct object is not visible at transaction snapshot")
}

/// A read of an in-place home (design 2.6), whose record `record` is born at
/// or before the reader's snapshot:
///
/// - MVCC snapshot (`SNAPSHOT_PINS_VERSION_STORE`): the store's version at the
///   snapshot, else the home, under the lock in-place registration takes
///   (`Visibility::read_home_version`);
/// - validated current read (`VALIDATED_HOME_READS`: the reader excludes no
///   committer): the store's newest committed version, else a copy of the
///   home no chain mutation overlapped (`VersionStore::current_read`);
/// - delayed install (`CURRENT_IN_STORE`, lock-based): the newest committed
///   image not yet installed, else the home. The reader holds the object's
///   read lock, so no image of it is registered or committed meanwhile, and
///   an install writes the home before it drops the image;
/// - otherwise the home.
///
/// Every version the store holds is a complete home frame in the durable
/// encoding (`DirectUserRecord::read_image`).
fn read_in_place_home(
    scope: &DirectUserReadScope<'_>,
    record: &DirectUserRecord<'_>,
    context: &VisibilityReadContext,
    object: ObjectId,
    request: ObjectRead,
    homes: &crate::runtime::transaction::home_versions::SelectedHomeStore,
) -> Result<(ObjectReadResult, Option<ObjectValueAbi>)> {
    use crate::runtime::transaction::home_versions::CurrentRead;
    use crate::runtime::transaction::version_store::{
        SNAPSHOT_PINS_VERSION_STORE, SelectedVersionStore, VALIDATED_HOME_READS, VersionStore,
    };
    let image =
        |bytes: &[u8]| project_direct_chain_read(scope, record, record.read_image(bytes, request)?);
    if SNAPSHOT_PINS_VERSION_STORE {
        return context
            .visibility
            .read_home_version(context.snapshot, object, image, || {
                project_direct_chain_record(scope, record, request)
            })?
            .context("direct object is not visible at transaction snapshot");
    }
    let offset = record.reference().file_offset();
    if VALIDATED_HOME_READS {
        return match <SelectedVersionStore as VersionStore>::current_read(homes, object, offset, || {
            record.frame_bytes()
        })? {
            CurrentRead::Overlay(bytes) => image(&bytes),
            CurrentRead::Home(bytes) => image(&bytes),
        };
    }
    if <SelectedVersionStore as VersionStore>::CURRENT_IN_STORE {
        if let Some(bytes) =
            <SelectedVersionStore as VersionStore>::current_uninstalled_image(homes, object, offset)
        {
            return image(&bytes);
        }
    }
    project_direct_chain_record(scope, record, request)
}

fn project_direct_chain_record(
    scope: &DirectUserReadScope<'_>,
    record: &DirectUserRecord<'_>,
    request: ObjectRead,
) -> Result<(ObjectReadResult, Option<ObjectValueAbi>)> {
    project_direct_chain_read(scope, record, record.read(request)?)
}

fn project_direct_chain_read(
    scope: &DirectUserReadScope<'_>,
    record: &DirectUserRecord<'_>,
    read: DirectObjectReadResult,
) -> Result<(ObjectReadResult, Option<ObjectValueAbi>)> {
    match read {
        DirectObjectReadResult::Value(value) => {
            let (value, abi) = project_direct_chain_value(scope, value)?;
            Ok((ObjectReadResult::Value(value), abi))
        }
        DirectObjectReadResult::Len(len) => Ok((ObjectReadResult::Len(len), None)),
        DirectObjectReadResult::Payload(values) => {
            let mut payload = Vec::with_capacity(values.len());
            for value in values {
                payload.push(project_direct_chain_value(scope, value)?.0);
            }
            let payload = match record.kind() {
                ObjectKind::Struct => ObjectPayload::Struct(payload),
                ObjectKind::Array => ObjectPayload::Array(payload),
                _ => bail!("direct payload is not an aggregate"),
            };
            Ok((ObjectReadResult::Payload(payload), None))
        }
    }
}

fn project_direct_chain_value(
    scope: &DirectUserReadScope<'_>,
    value: DirectObjectValue,
) -> Result<(ObjectValue, Option<ObjectValueAbi>)> {
    project_direct_chain_value_with_cache(scope, value, None)
}

fn project_direct_chain_value_with_cache(
    scope: &DirectUserReadScope<'_>,
    value: DirectObjectValue,
    state: Option<&TransactionState>,
) -> Result<(ObjectValue, Option<ObjectValueAbi>)> {
    project_admitted_direct_value(value, |child, identity| {
        // Validate and pin the stored physical child word. Its cached
        // logical identity certifies the header; it never locates a body
        // or replaces the raw ABI with a newer object-table address.
        if let Some(state) = state {
            let staged = state.staged_objects.contains_key(&identity);
            let record = match (!staged)
                .then(|| state.cached_frame(child.as_raw()))
                .flatten()
            {
                Some(facts) => scope.attach_frame(&facts)?,
                None => scope.resolve_with_cached_identity(child, identity)?,
            };
            ensure!(
                record.reference() == child && record.identity() == identity,
                "direct child cache changes physical reference or cached identity"
            );
            if !staged {
                state.cache_frame(child.as_raw(), record.frame_facts()?)?;
            }
        } else {
            scope.resolve_with_cached_identity(child, identity)?;
        }
        Ok(())
    })
}

/// ABI conversion consumes owned decoded values only. Physical targets must
/// pass admission before an ABI reference can be returned; null/i31 need none.
fn project_admitted_direct_value(
    value: DirectObjectValue,
    mut admit: impl FnMut(
        crate::runtime::transaction::direct_address::PersistentDirectRef,
        ObjectId,
    ) -> Result<()>,
) -> Result<(ObjectValue, Option<ObjectValueAbi>)> {
    let (reference, identity) = match value {
        DirectObjectValue::Reference {
            reference,
            identity,
        } => (reference, identity),
        DirectObjectValue::Value(value) => return Ok((value, None)),
    };
    let (value, kind) = match reference {
        DirectRef::Persistent(child) => {
            let identity = identity.context("missing direct child identity")?;
            admit(child, identity)?;
            (
                ObjectValue::Ref(Some(identity)),
                OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
            )
        }
        DirectRef::Null => (
            ObjectValue::Ref(None),
            OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED,
        ),
        DirectRef::I31(value) => (ObjectValue::I31(value), OBJECT_VALUE_ABI_LIVE_REF_KIND_I31),
        _ => bail!("volatile reference in persistent object"),
    };
    let abi = ObjectValueAbi::from_live_parts(OBJECT_VALUE_ABI_TAG_REF, reference.as_raw()?, kind)?;
    Ok((value, Some(abi)))
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use crate::runtime::transaction::direct_address::PersistentDirectRef;

    #[test]
    fn borrowed_target_projection_preserves_original_alias_and_requires_admission() -> Result<()> {
        let original = PersistentDirectRef::new(4096 + 28, 3)?;
        let identity = ObjectId { object_index: 42 };
        let mut admissions = 0;
        let (value, abi) = project_admitted_direct_value(
            DirectObjectValue::Reference {
                reference: DirectRef::Persistent(original),
                identity: Some(identity),
            },
            |reference, object| {
                assert_eq!(reference, original);
                assert_eq!(object, identity);
                admissions += 1;
                Ok(())
            },
        )?;
        assert_eq!(admissions, 1);
        assert_eq!(value, ObjectValue::Ref(Some(identity)));
        assert_eq!(abi.unwrap().as_parts().1, original.as_raw());
        assert!(
            project_admitted_direct_value(
                DirectObjectValue::Reference {
                    reference: DirectRef::Persistent(original),
                    identity: Some(identity)
                },
                |_, _| bail!("target identity rejected"),
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn borrowed_null_and_i31_projection_never_resolves_a_target() -> Result<()> {
        for (reference, expected) in [
            (DirectRef::Null, ObjectValue::Ref(None)),
            (DirectRef::I31(-7), ObjectValue::I31(-7)),
        ] {
            let (value, abi) = project_admitted_direct_value(
                DirectObjectValue::Reference {
                    reference,
                    identity: None,
                },
                |_, _| panic!("null/i31 must not resolve storage"),
            )?;
            assert_eq!(value, expected);
            assert_eq!(abi.unwrap().as_parts().1, reference.as_raw()?);
        }
        Ok(())
    }
}
