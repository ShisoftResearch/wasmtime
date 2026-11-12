//! Snapshot reads and write-source copies from the physical offset chain.
#![cfg(feature = "transaction-address-offset")]

use super::*;
use crate::runtime::transaction::direct_address::{DirectRef, PersistentDirectRef};
use crate::runtime::transaction::object_value::{
    OBJECT_VALUE_ABI_LIVE_REF_KIND_I31, OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
    OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED, OBJECT_VALUE_ABI_TAG_REF, ObjectValueAbi,
};
use crate::runtime::transaction::persist::direct_address::{
    DirectAddressSpace, DirectObjectReadResult, DirectObjectValue, DirectSourceAdmission,
    PinnedPersistentRecord,
};

impl TransactionState {
    /// Projects a visible physical version without consulting the RAM object
    /// history. Staged and volatile references keep the ordinary value path.
    pub(crate) fn read_direct_reference_value(
        &mut self,
        objects: &mut ObjectTable,
        raw: u64,
        request: ObjectRead,
    ) -> Result<Option<(ObjectValue, Option<ObjectValueAbi>)>> {
        let DirectRef::Persistent(reference) = DirectRef::decode(raw)? else {
            return Ok(None);
        };
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct read requires an attached storage runtime")?
            .clone();
        let permit = runtime.begin_user_transaction_region()?;
        let space = self.durable_log.direct_address_space(runtime)?;
        let admission = DirectSourceAdmission::User(&permit);
        let pinned = space.resolve(reference, admission)?;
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
        let (value, abi) =
            read_selected_direct_request(&space, reference, admission, &context, object, request)?;
        Ok(Some((value.into_value()?, abi)))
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
        let space = self.durable_log.direct_address_space(runtime)?;
        let admission = DirectSourceAdmission::User(&permit);
        let record = space.resolve(reference, admission)?;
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
            &space,
            reference,
            admission,
            &context,
            object,
            ObjectRead::Payload,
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
            return Ok(None);
        };
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct length requires attached storage")?
            .clone();
        let permit = runtime.begin_user_transaction_region()?;
        let space = self.durable_log.direct_address_space(runtime)?;
        let admission = DirectSourceAdmission::User(&permit);
        let record = space.resolve(reference, admission)?;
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
            &space,
            reference,
            admission,
            &context,
            object,
            ObjectRead::ArrayLen,
        )?;
        Ok(Some(result.into_len()?))
    }
}

fn read_selected_direct_request(
    space: &DirectAddressSpace,
    reference: PersistentDirectRef,
    admission: DirectSourceAdmission<'_>,
    context: &VisibilityReadContext,
    object: ObjectId,
    request: ObjectRead,
) -> Result<(ObjectReadResult, Option<ObjectValueAbi>)> {
    #[cfg(feature = "transaction-mvcc")]
    let snapshot = context.snapshot;
    #[cfg(not(feature = "transaction-mvcc"))]
    let snapshot = {
        let _ = context;
        u64::MAX
    };
    if let Some(record) = space.select_version(reference, snapshot, admission)? {
        ensure!(
            record.identity() == object,
            "direct version identity mismatch"
        );
        return project_direct_chain_record(space, &record, admission, request);
    }

    // Offset MVCC retains RAM object history only for the volatile period
    // before first promotion. It may satisfy an older snapshot when no physical
    // version is eligible, but must never shadow a selected physical version.
    // No current heap body may supply a fallback for an invisible new object.
    #[cfg(feature = "transaction-mvcc")]
    if let Some(value) = context.read_object_request(object, request, || Ok(None))? {
        return Ok((value, None));
    }
    bail!("direct object is not visible at transaction snapshot")
}

fn project_direct_chain_record(
    space: &DirectAddressSpace,
    record: &PinnedPersistentRecord,
    admission: DirectSourceAdmission<'_>,
    request: ObjectRead,
) -> Result<(ObjectReadResult, Option<ObjectValueAbi>)> {
    match record.read(request)? {
        DirectObjectReadResult::Value(value) => {
            let (value, abi) = project_direct_chain_value(space, admission, value)?;
            Ok((ObjectReadResult::Value(value), abi))
        }
        DirectObjectReadResult::Len(len) => Ok((ObjectReadResult::Len(len), None)),
        DirectObjectReadResult::Payload(values) => {
            let mut payload = Vec::with_capacity(values.len());
            for value in values {
                payload.push(project_direct_chain_value(space, admission, value)?.0);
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
    space: &DirectAddressSpace,
    admission: DirectSourceAdmission<'_>,
    value: DirectObjectValue,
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
            // Validate and pin the stored physical child word. Its cached
            // logical identity certifies the header; it never locates a body
            // or replaces the raw ABI with a newer object-table address.
            space.resolve_with_cached_identity(child, identity, admission)?;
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
