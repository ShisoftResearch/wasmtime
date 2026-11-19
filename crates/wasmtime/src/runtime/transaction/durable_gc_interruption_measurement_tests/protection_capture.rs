//! Owned-mapping, read-only physical protection census at a host boundary.
//! No recovery reopen, retirement intent, allocator mutation, or durable write.
use super::super::durable_gc::page_store::GcPageRef;
use super::super::persist::gc_control::ControlScope;
use super::super::persist::{
    GC_COPY_STREAM, GcObjectChunkScanCursor, GcObjectValidation, GcPageReader,
};
use super::super::region_runtime::SourceKey;
use super::super::{ObjectId, PAGED_GC_STREAM, PersistentRecoveredRecordLocation};
use super::protection::{self, AttemptSnapshot, Extent, ExtentId, ImageId, Reason, Record, Scope};
use crate::Store;
use crate::prelude::*;
use crate::runtime::vm::TxLogEntryRole;
use crate::runtime::vm::block_region::{
    GcBlockKind, GcDataRecordHeader, GcDataRecordRole, ProtectedUncoveredLps,
    ValidatedControlBundle,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn key(id: ExtentId) -> Value {
    json!([
        id.incarnation.0,
        id.incarnation.1,
        id.region,
        id.chunk,
        id.generation
    ])
}
fn name(r: Reason) -> &'static str {
    match r {
        Reason::Current => "current",
        Reason::EpochE => "epoch_e",
        Reason::ObjectBody => "object_body",
        Reason::Dependency => "dependency",
        Reason::Control => "control",
        Reason::Recovery => "recovery",
        Reason::Source => "source",
        Reason::Reader => "reader",
        Reason::IdentityFence => "identity_fence",
        Reason::Unknown => "unknown",
    }
}
fn names(rs: &BTreeSet<Reason>) -> Vec<&'static str> {
    rs.iter().copied().map(name).collect()
}

struct Capture {
    extents: Vec<Extent>,
    objects: Vec<Value>,
    pgc_images: BTreeSet<ImageId>,
    pgc_publications: BTreeSet<ImageId>,
    pgc_complete: bool,
    e_present: bool,
    pgc_dependency_closure: Value,
}

/// Traverse each known selected page once. The native selector and existing
/// inventory parser supply evidence; absent/opaque links never imply garbage.
fn selected_pgc_closure(
    state: &super::super::state::TransactionState,
    reader: &GcPageReader,
) -> (BTreeSet<GcPageRef>, Value) {
    let selected = match state.protection_selected_manifest_for_test() {
        Ok(root) => root,
        Err(error) => {
            return (
                BTreeSet::new(),
                json!({"complete":false,"selected_manifest_ref":null,
            "resident_pages":0,"unknown":[],"selection_error":format!("{error:#}")}),
            );
        }
    };
    let mut pending = selected.into_iter().collect::<Vec<_>>();
    let mut visited = BTreeSet::new();
    let mut known = BTreeSet::new();
    let mut unknown = Vec::new();
    while let Some(reference) = pending.pop() {
        if !visited.insert(reference) {
            continue;
        }
        match reader.read_page(reference) {
            Ok(bytes) => {
                // An authenticated direct link protects this image even when
                // its opaque payload prevents discovering further children.
                known.insert(reference);
                match super::history::dependencies(&bytes) {
                    Ok(children) => pending.extend(children),
                    Err(error) => unknown.push(json!({"reference":reference.encode().to_vec(),"cause":format!("opaque dependency payload: {error:#}")})),
                }
            }
            Err(error) => unknown.push(json!({"reference":reference.encode().to_vec(),"cause":format!("missing or invalid addressed dependency: {error:#}")})),
        }
    }
    let description = json!({"complete":unknown.is_empty(),"selected_manifest_ref":selected.map(|r|r.encode().to_vec()),
        "resident_pages":known.len(),"unknown":unknown,"selection_error":null});
    (known, description)
}

/// Parent hook: call only outside guest execution, with no active workspace.
/// The actual runtime interlock excludes commits and additional Store attaches.
pub(super) fn observe(store: &Store<()>) -> Result<Value> {
    let state = store.transaction_state();
    ensure!(
        state.active_transaction().is_none(),
        "protection census during transaction"
    );
    let runtime = state
        .shared_region_runtime
        .as_ref()
        .context("protection requires shared runtime")?;
    runtime.with_protection_observation_for_test(|probe| {
        let captured = capture(store, probe)?;
        // Conservative Unknown is explicit per record/extent. This local
        // accounting scope covers the submitted union, not exact cause capture.
        let accounting = Scope { physical_inventory: true, object_bodies: true, current: true,
            epoch_e: true, dependencies: true, control: true, recovery: true, sources: true,
            readers: true, retirement_predicates: true };
        let t = protection::measure(accounting, &captured.extents).map_err(|e| crate::format_err!("{e}"))?;
        let reasons: BTreeMap<_,_> = t.record_bytes_by_reason.iter().map(|(r,n)| (name(*r),*n)).collect();
        let extents: Vec<_> = captured.extents.iter().map(|e| json!({"key":key(e.id),"bytes":e.bytes,
            "header_bytes":e.header_bytes,"padding_bytes":e.padding_bytes,"unknown_bytes":e.unknown_bytes,
            "reasons":names(&e.fences),"retirement_eligible":e.retirement_eligible,
            "records":e.records.iter().map(|r| json!({"offset":r.id.offset,"bytes":r.id.bytes,
                "digest":r.id.digest,"reasons":names(&r.reasons),"proven_obsolete":r.proven_obsolete})).collect::<Vec<_>>() })).collect();
        Ok(json!({"format":"native-protection-v1", "exact":false,
            "scope":{"physical_inventory":true,"object_bodies":true,"current":true,
                "epoch_e":true,"dependencies":false,"control":false,"recovery":false,
                "sources":true,"readers":false,"retirement_predicates":true},
            "conservative_fences":["copy-stream recovery", "surviving log pointers", "all non-object/non-PGC records", "source retirement registry aggregates readers/source leases, overlapping intents/quarantine and capacity without individual attribution"],
            "scope_description":"all active/sealed native payload extents; free/retired/allocator metadata excluded; E absence is exact when no retained view exists; logical current means resident directory winner, not graph reachability",
            "reclaimability_proof":"WholeDead completed mark+cleanup retain(id)==false; native next_gc_object_chunk excludes writable and copy-stream chunks; source retirement registry unblocked; surviving logs checked independently; unknown/control history never inferred garbage",
            "coverage":{"selected_control_closure":true,"uncovered_lp_protection":true,
                "source_reader_union":true,"allocator_tail_eligibility":true,
                "remaining_unknown":"in-progress/unselected control/history, immutable layout/nonobject requirements and unproven object versions remain explicitly unknown"},
            "pgc_dependency_closure":captured.pgc_dependency_closure,
            "e_present":captured.e_present,"record_bytes_by_reason":reasons,"extents":extents,"objects":captured.objects,
            "totals":{"physical_bytes":t.physical_bytes,"record_bytes":t.record_bytes,"header_bytes":t.header_bytes,
                "padding_bytes":t.padding_bytes,"unknown_bytes":t.unknown_bytes,
                "directly_protected_record_bytes":t.directly_protected_record_bytes,
                "obsolete_but_protected_record_bytes":t.obsolete_but_protected_record_bytes,
                "unknown_record_bytes":t.unknown_record_bytes,"reclaimable_record_bytes":t.reclaimable_record_bytes,
                "reclaimable_extent_bytes":t.reclaimable_extent_bytes,"reclaimable_extents":t.reclaimable_extents}}))
    })
}

/// Isolated failed-GC-call fixture hook. Exactly scoped to validated PGC image
/// identities, whose publications have the production PGC LP predicate. Does
/// not claim complete produced object-copy or ordinary application images.
pub(super) fn attempt_snapshot(store: &Store<()>) -> Result<AttemptSnapshot> {
    let state = store.transaction_state();
    ensure!(
        state.active_transaction().is_none(),
        "attempt snapshot during transaction"
    );
    let runtime = state
        .shared_region_runtime
        .as_ref()
        .context("attempt snapshot runtime missing")?;
    runtime.with_protection_observation_for_test(|probe| {
        let c = capture(store, probe)?;
        Ok(AttemptSnapshot {
            images: c.pgc_images,
            published: c.pgc_publications,
            inventory_complete: c.pgc_complete,
            publications_complete: c.pgc_complete,
        })
    })
}

fn capture(store: &Store<()>, probe: &dyn Fn(SourceKey) -> Result<bool>) -> Result<Capture> {
    let state = store.transaction_state();
    let runtime = state
        .shared_region_runtime
        .as_ref()
        .context("protection runtime missing")?;
    let log = &state.durable_log;
    let reader = log.gc_page_reader()?;
    let mut predicate_reader = log.gc_page_reader()?;
    let (selected_pages, pgc_dependency_closure) = selected_pgc_closure(state, &reader);
    let mut current = BTreeSet::new();
    let mut epoch = BTreeSet::new();
    let mut objects = Vec::new();
    let mut after = None;
    while let Some((id, entry)) = runtime.next_persistent_directory_candidate(after)? {
        after = Some(id);
        if let Some(entry) = entry {
            if entry.record_source.is_some() {
                let r = log.describe_gc_resident_object_extent(&entry)?.address();
                current.insert((
                    r.incarnation_high,
                    r.incarnation_low,
                    r.region,
                    r.block,
                    r.offset,
                    r.generation,
                    r.object,
                    r.version,
                ));
                objects.push(json!({"view":"current","object":id.object_index,"version":entry.record_version,
                    "source":[r.incarnation_high,r.incarnation_low,r.region,r.chunk,r.block,r.generation,r.offset,r.len]}));
            }
        }
    }
    let e_winners = state.protection_e_winners_for_test()?;
    let e_present = !e_winners.is_empty();
    for w in e_winners {
        let r = log
            .describe_gc_object_extent(PersistentRecoveredRecordLocation {
                object_id: ObjectId {
                    object_index: w.object_id,
                },
                version: w.version,
                data_block: w.data_block,
                data_offset: w.data_offset,
                record_len: w.record_len,
            })?
            .address();
        epoch.insert((
            r.incarnation_high,
            r.incarnation_low,
            r.region,
            r.block,
            r.offset,
            r.generation,
            r.object,
            r.version,
        ));
        objects.push(json!({"view":"epoch_e","object":w.object_id,"version":w.version,
            "source":[r.incarnation_high,r.incarnation_low,r.region,r.chunk,r.block,r.generation,r.offset,r.len]}));
    }
    // Existing native candidate enumeration supplies actual backend tail
    // exclusion; do not infer writable status from Active/Sealed metadata.
    let mut eligible = BTreeSet::new();
    let mut cursor = GcObjectChunkScanCursor::default();
    while !cursor.done {
        let step = log.next_gc_object_chunk(&mut cursor, 1024)?;
        if let Some(c) = step.chunk {
            eligible.insert(ExtentId {
                incarnation: (c.incarnation_high, c.incarnation_low),
                region: c.region,
                chunk: c.chunk,
                generation: c.generation,
            });
        }
    }
    // All surviving pointers are coarse chunk fences (even non-LP entries),
    // exactly the conservative check used by history data retirement.
    let selected = ValidatedControlBundle::read_selected(&reader, 0)?;
    let uncovered = selected
        .as_ref()
        .map(|s| ProtectedUncoveredLps::read(&reader, s))
        .transpose()?;
    let mut control_sources = BTreeSet::new();
    if let Some(selected) = &selected {
        for witness in selected.copies() {
            let r = witness.certificate().replacement;
            control_sources.insert(ExtentId {
                incarnation: (r.incarnation_high, r.incarnation_low),
                region: r.region,
                chunk: r.chunk,
                generation: r.generation,
            });
        }
        for (region, position, entry) in selected.protection_refs_for_test() {
            reader.with_region_view(region, |view| {
                let inc = view.storage_incarnation()?;
                ensure!(
                    position.incarnation == inc,
                    "selected control log incarnation mismatch"
                );
                let log_meta = view.block_meta(position.block)?;
                ensure!(
                    log_meta.generation == position.generation && log_meta.is_active_or_sealed()?,
                    "selected control log generation mismatch"
                );
                control_sources.insert(ExtentId {
                    incarnation: (inc.high, inc.low),
                    region,
                    chunk: log_meta.chunk_start,
                    generation: log_meta.generation,
                });
                let data_meta = view.block_meta(entry.data_block)?;
                ensure!(
                    data_meta.generation == entry.data_block_generation()
                        && data_meta.is_active_or_sealed()?,
                    "selected control carrier generation mismatch"
                );
                control_sources.insert(ExtentId {
                    incarnation: (inc.high, inc.low),
                    region,
                    chunk: data_meta.chunk_start,
                    generation: data_meta.generation,
                });
                Ok(())
            })?;
        }
    }
    let mut pointers = BTreeSet::new();
    let mut publications = BTreeSet::new();
    for region in 0..reader.region_count()? {
        reader.with_region_view(region, |view| {
            let inc = view.storage_incarnation()?;
            for block in 0..view.num_blocks() {
                let block = u32::try_from(block)?;
                let meta = view.block_meta(block)?;
                if !meta.is_active_or_sealed()? || meta.kind()? != GcBlockKind::Log {
                    continue;
                }
                let h = view.log_block_header(block)?;
                for n in 0..h.entry_count {
                    let e = view.log_block_entry(block, n)?;
                    ensure!(
                        e.validate_crc32(),
                        "invalid surviving log entry in protection census"
                    );
                    if (e.data_block as usize) < view.num_blocks() {
                        let dm = view.block_meta(e.data_block)?;
                        if dm.generation == e.data_block_generation() {
                            pointers.insert(ExtentId {
                                incarnation: (inc.high, inc.low),
                                region,
                                chunk: dm.chunk_start,
                                generation: dm.generation,
                            });
                        }
                    }
                    if h.stream_id == PAGED_GC_STREAM
                        && e.role()? == TxLogEntryRole::Gc
                        && e.tx_meta & 1 != 0
                    {
                        publications.insert((
                            region,
                            e.data_block,
                            e.data_offset,
                            e.data_block_generation(),
                            e.logical_id,
                            e.version,
                        ));
                    }
                }
            }
            Ok(())
        })?;
    }
    let mut bases = Vec::new();
    let mut next_base = 0u32;
    for region in 0..reader.region_count()? {
        bases.push(next_base);
        next_base = next_base
            .checked_add(
                reader.with_region_view(region, |view| Ok(u32::try_from(view.num_blocks())?))?,
            )
            .context("cohort block address overflow")?;
    }
    let mut out = Capture {
        extents: Vec::new(),
        objects,
        pgc_images: BTreeSet::new(),
        pgc_publications: BTreeSet::new(),
        pgc_complete: true,
        e_present,
        pgc_dependency_closure,
    };
    for region in 0..reader.region_count()? {
        reader.with_region_view(region, |view| {
            let inc=view.storage_incarnation()?; let size=view.block_size();
            for block in 0..view.num_blocks() {
                let block=u32::try_from(block)?; let meta=view.block_meta(block)?;
                if !meta.is_active_or_sealed()? || meta.chunk_start!=block || meta.kind()?==GcBlockKind::Metadata {continue;}
                let id=ExtentId{incarnation:(inc.high,inc.low),region,chunk:block,generation:meta.generation};
                let bytes=u64::from(meta.chunk_blocks).checked_mul(size as u64).context("extent capacity overflow")?;
                let mut extent=Extent{id,bytes,header_bytes:0,padding_bytes:0,unknown_bytes:0,records:Vec::new(),fences:BTreeSet::new(),retirement_eligible:None};
                let source=SourceKey{incarnation_high:inc.high,incarnation_low:inc.low,region,chunk:block,span_blocks:meta.chunk_blocks,generation:meta.generation};
                if probe(source)? {extent.fences.insert(Reason::Source);}
                if control_sources.contains(&id) {extent.fences.insert(Reason::Control);}
                if let Some(uncovered) = &uncovered {
                    if uncovered.protects_extent(ControlScope {incarnation_high:inc.high,incarnation_low:inc.low,region},
                        block,meta.chunk_blocks,meta.generation,meta.kind()?==GcBlockKind::Log)? {
                        extent.fences.insert(Reason::Dependency);
                    }
                }
                if pointers.contains(&id) {extent.fences.insert(Reason::Recovery);}
                if meta.kind()? == GcBlockKind::Log {
                    let header = view.log_block_header(block)?;
                    extent.header_bytes = core::mem::size_of_val(&header) as u64;
                    extent.fences.extend([Reason::Control, Reason::Recovery]);
                    let mut at = extent.header_bytes;
                    for n in 0..header.entry_count {
                        let entry = view.log_block_entry(block, n)?;
                        ensure!(entry.validate_crc32(), "invalid census log entry");
                        let len = core::mem::size_of_val(&entry) as u64;
                        extent.records.push(Record { id: ImageId { extent:id, offset:at, bytes:len,
                            digest:u64::from(crc32fast::hash(&view.read(block as usize*size+at as usize,len as usize)?)) },
                            reasons:[Reason::Control,Reason::Recovery,Reason::Unknown].into(), proven_obsolete:false });
                        at = at.checked_add(len).context("log census overflow")?;
                    }
                    extent.padding_bytes = bytes.checked_sub(at).context("log entries exceed extent")?;
                    out.extents.push(extent); continue;
                }
                if meta.kind()?!=GcBlockKind::ObjectData {
                    extent.fences.extend([Reason::Control,Reason::Recovery]);
                    extent.unknown_bytes=bytes; out.extents.push(extent); continue;
                }
                let h=view.data_chunk_header(block)?;
                let tail=(h.tail_block_delta as usize).checked_mul(size).and_then(|n|n.checked_add(h.tail_in_block as usize)).context("chunk tail overflow")?;
                let mut at=core::mem::size_of_val(&h);
                ensure!(h.chunk_blocks==meta.chunk_blocks && at<=tail && tail as u64<=bytes,"invalid native chunk tail");
                extent.header_bytes=at as u64; extent.padding_bytes=bytes-tail as u64;
                extent.retirement_eligible=Some(eligible.contains(&id));
                if h.stream_id==(0x4000_0000|GC_COPY_STREAM) {extent.fences.insert(Reason::Recovery);}
                while at<tail {
                    let parsed=(|| -> Result<(Record,Option<GcPageRef>,Option<(u64,u32)>)> {
                        ensure!(tail-at>=24,"short native record header");
                        let base=block as usize*size+at;
                        let data=GcDataRecordHeader::from_bytes(view.read(base,24)?)?;
                        let len=24usize.checked_add(data.payload_len as usize).context("record size overflow")?;
                        ensure!(len<=tail-at,"record exceeds native tail");
                        let mut reasons=BTreeSet::new(); let mut obsolete=false; let mut pgc=None; let mut object=None;
                        let digest;
                        if data.role()?==GcDataRecordRole::TObjectPub {
                            let (_,oid)=crate::runtime::vm::unpack_object_granule_id(data.logical_id)?;
                            let location=PersistentRecoveredRecordLocation{object_id:ObjectId{object_index:oid},version:data.version,
                                data_block:bases[region as usize].checked_add(block).and_then(|b| b.checked_add(u32::try_from(at/size).ok()?)).context("cohort record address overflow")?, data_offset:u32::try_from(at%size)?,record_len:data.payload_len as u64};
                            let mut validation=GcObjectValidation::from_extent(log.describe_gc_object_extent(location)?)?;
                            while !validation.step(view,4096,1)?.done {}
                            let validated=validation.finish()?; let r=validated.reference();
                            digest=u64::from(r.checksum); object=Some((oid,data.version));
                            let address=(inc.high,inc.low,region,r.block,r.offset,meta.generation,oid,data.version);
                            if current.contains(&address){reasons.insert(Reason::Current);}
                            if epoch.contains(&address){reasons.insert(Reason::EpochE);}
                            match state.protection_retain_object_for_test(&mut predicate_reader,oid).unwrap_or(None) {
                                Some(false) if reasons.is_empty()=>obsolete=true,
                                Some(true)=>{reasons.insert(Reason::IdentityFence);},
                                _=>{reasons.insert(Reason::Unknown);},
                            }
                        } else if data.role()?==GcDataRecordRole::Gc && h.stream_id==(0x4000_0000|PAGED_GC_STREAM) {
                            ensure!(len>=44,"short PGC envelope"); let raw=view.read(base,len)?;
                            let kind=match &raw[36..40]{b"GCP1"=>0,b"GCM1"=>1,_=>bail!("unknown PGC image")};
                            let checksum=u32::from_le_bytes(raw[len-4..].try_into().unwrap());
                            let r=GcPageRef{incarnation_high:inc.high,incarnation_low:inc.low,region,chunk:block,
                                block:block+u32::try_from(at/size)?,generation:meta.generation,offset:u32::try_from(at%size)?,len:u32::try_from(len)?,
                                stream:PAGED_GC_STREAM,txid:data.version,epoch:data.logical_id,sequence:u64::from_le_bytes(raw[24..32].try_into().unwrap()),checksum,kind};
                            reader.read_page(r)?; digest=u64::from(checksum); pgc=Some(r);
                            if selected_pages.contains(&r) { reasons.insert(Reason::Dependency); }
                            else {
                                // Absence from this closure is not obsolescence:
                                // old readers, opaque/in-flight contexts and
                                // unselected control may still protect an image.
                                reasons.insert(Reason::Unknown);
                            }
                        } else {digest=u64::from(crc32fast::hash(&view.read(base,len)?)); reasons.extend([Reason::Control,Reason::Recovery,Reason::Unknown]);}
                        Ok((Record{id:ImageId{extent:id,offset:at as u64,bytes:len as u64,digest},reasons,proven_obsolete:obsolete},pgc,object))
                    })();
                    let Ok((record,pgc,object))=parsed else {extent.unknown_bytes=(tail-at) as u64;
                        if h.stream_id==(0x4000_0000|PAGED_GC_STREAM){out.pgc_complete=false;} break;};
                    if let Some(r)=pgc {
                        out.pgc_images.insert(record.id);
                        if publications.contains(&(region,r.block,r.offset,r.generation,r.epoch,r.txid)){out.pgc_publications.insert(record.id);}
                    }
                    if let Some((oid,version))=object {out.objects.push(json!({"view":"physical","object":oid,"version":version,"extent":key(id),"offset":record.id.offset,"bytes":record.id.bytes}));}
                    at+=record.id.bytes as usize; extent.records.push(record);
                }
                out.extents.push(extent);
            } Ok(())
        })?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::durable_gc::{
        GcView,
        paged::{MIN_FLUSH_BYTES, PagedDurableGc, PagedGcConfig},
    };
    use crate::runtime::vm::block_region::{
        MappingIoFaultKind, MappingIoFaultTiming, StorageBackingPin, inject_mapping_io_fault,
    };
    use crate::{Config, Engine, Instance, Module, TransactionPersistentGcConfig};

    fn fixture() -> Result<(tempfile::TempDir, Store<()>, Instance)> {
        let dir = tempfile::tempdir()?;
        let mut config = Config::new();
        config.wasm_gc(true).retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, super::super::GRAPH)?;
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(
            &module,
            dir.path().join("memory"),
            dir.path().join("log"),
            256,
        )?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(i32, i32, i32, i32), ()>(&mut store, "seed")?
            .call(&mut store, (32, 8, 10000, 1))?;
        Ok((dir, store, instance))
    }

    #[test]
    fn native_file_current_shared_chunks_and_reader_release() -> Result<()> {
        let (_dir, store, _instance) = fixture()?;
        let before = observe(&store)?;
        assert!(
            before["totals"]["directly_protected_record_bytes"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert!(before["extents"].as_array().unwrap().iter().any(|e| {
            e["records"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["reasons"].as_array().unwrap().contains(&json!("current")))
                .count()
                > 1
        }));
        let state = store.transaction_state();
        let runtime = state.shared_region_runtime.as_ref().unwrap().clone();
        let e = before["extents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| {
                e["records"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["reasons"].as_array().unwrap().contains(&json!("current")))
            })
            .unwrap();
        let k = e["key"].as_array().unwrap();
        let source = SourceKey {
            incarnation_high: k[0].as_u64().unwrap(),
            incarnation_low: k[1].as_u64().unwrap(),
            region: k[2].as_u64().unwrap() as u32,
            chunk: k[3].as_u64().unwrap() as u32,
            generation: k[4].as_u64().unwrap() as u32,
            span_blocks: 1,
        };
        let admission = runtime.begin_user_transaction_region()?;
        let lease = runtime.acquire_source_lease(source, &admission)?;
        drop(admission);
        let pinned = observe(&store)?;
        assert!(pinned["record_bytes_by_reason"]["source"].as_u64().unwrap() > 0);
        assert_eq!(
            before["totals"]["physical_bytes"],
            pinned["totals"]["physical_bytes"]
        );
        drop(lease);
        let released = observe(&store)?;
        assert_eq!(
            released["record_bytes_by_reason"]["source"]
                .as_u64()
                .unwrap_or(0),
            0
        );
        assert_eq!(before["totals"], released["totals"]);
        Ok(())
    }

    #[test]
    fn native_failed_checkpoint_image_delta_separates_ack_loss() -> Result<()> {
        let mut saw_unpublished = false;
        let mut saw_published_after_error = false;
        // Enumerate real operation ordinals on a fresh warm fixture. A fence
        // may belong to allocator/dependency/log flushing; ordinal two is not
        // assumed to be the publication acknowledgment boundary.
        for fence in 1..=16 {
            let (dir, mut store, _instance) = fixture()?;
            let mut gc = PagedDurableGc::new(
                1,
                GcView {
                    generation: 1,
                    publication_cut: 1,
                    birth_frontier: 64,
                },
                0,
                b"",
                PagedGcConfig {
                    max_dirty_pages: None,
                    max_batch_work: 8,
                },
            )?;
            // Explicit flush is required: needs_flush is a scheduling threshold,
            // not a statement that a newly constructed collector is unchanged.
            let (sequence, txid) = {
                let mut pages = store.transaction_state_mut().durable_log.gc_page_store(
                    PAGED_GC_STREAM,
                    1,
                    0,
                    1,
                )?;
                loop {
                    if gc.flush_step(&mut pages, MIN_FLUSH_BYTES)?.done {
                        break;
                    }
                }
                (pages.next_sequence(), pages.next_txid())
            };
            let root = gc.manifest_ref().unwrap();
            assert_eq!(
                store
                    .transaction_state()
                    .protection_selected_manifest_for_test()?,
                Some(root)
            );
            let reader = store.transaction_state().durable_log.gc_page_reader()?;
            let (closure, description) = selected_pgc_closure(store.transaction_state(), &reader);
            assert_eq!(description["complete"], true);
            assert!(closure.contains(&root));
            let before = attempt_snapshot(&store)?;
            gc.set_context(b"isolated-failed-update")?;
            let pin = StorageBackingPin::open_existing(&dir.path().join("log"))?;
            let fault = inject_mapping_io_fault(
                pin.key().clone(),
                MappingIoFaultKind::FenceData,
                fence,
                MappingIoFaultTiming::After,
            );
            let result = (|| -> Result<()> {
                let mut pages = store.transaction_state_mut().durable_log.gc_page_store(
                    PAGED_GC_STREAM,
                    1,
                    sequence,
                    txid,
                )?;
                loop {
                    if gc.flush_step(&mut pages, MIN_FLUSH_BYTES)?.done {
                        break;
                    }
                }
                Ok(())
            })();
            let error = match result {
                Err(error) => error,
                Ok(()) => {
                    drop(fault);
                    break;
                }
            };
            assert!(format!("{error:#}").contains("injected actual mapping"));
            drop(fault);
            let after = attempt_snapshot(&store)?;
            let delta = protection::failed_attempt(&before, &after, true)
                .map_err(|e| crate::format_err!("{e}"))?;
            assert!(delta.exact);
            assert!(
                delta.produced_bytes > 0,
                "warm append must produce a physical PGC image before dependency fence"
            );
            assert_eq!(
                delta.produced_bytes,
                delta.produced_published_bytes + delta.produced_unpublished_bytes
            );
            assert_eq!(delta.disappeared_bytes, 0);
            saw_unpublished |= delta.produced_unpublished_bytes > 0;
            saw_published_after_error |= delta.produced_published_bytes > 0;
            if delta.produced_published_bytes > 0 {
                // Publication committed even though the writer never learned
                // its new manifest handle. Selection must come from native
                // authority, not this poisoned collector's old RAM reference.
                let native_root = store
                    .transaction_state()
                    .protection_selected_manifest_for_test()?
                    .unwrap();
                assert_ne!(Some(native_root), gc.manifest_ref());
                let reader = store.transaction_state().durable_log.gc_page_reader()?;
                let (closure, description) =
                    selected_pgc_closure(store.transaction_state(), &reader);
                assert!(closure.contains(&native_root));
                // This fixture's arbitrary context is deliberately opaque to
                // the runtime-context walker; the root stays positively pinned
                // while undiscoverable children remain unknown.
                assert_eq!(description["complete"], false);
                assert!(!description["unknown"].as_array().unwrap().is_empty());
            }
            if saw_unpublished && saw_published_after_error {
                break;
            }
        }
        assert!(
            saw_unpublished,
            "no actual prepublication failure with produced images observed"
        );
        assert!(
            saw_published_after_error,
            "no actual publication-visible acknowledgment loss observed"
        );
        Ok(())
    }

    #[cfg(feature = "transaction-mvcc")]
    #[cfg(any(
        feature = "transaction-gc-retained",
        feature = "transaction-gc-parallel"
    ))]
    #[cfg_attr(
        any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
        ignore = "tells E from current by the record version, which an in-place home never changes; the in-place default collector (Reference) does not interleave. In-place E views: in_place_gc_tests, in_place_mvcc_tests, in_place_mvcc_redo_tests"
    )]
    #[test]
    fn native_file_distinguishes_current_and_retained_e_versions() -> Result<()> {
        let (_dir, mut store, instance) = fixture()?;
        let config = TransactionPersistentGcConfig {
            slice_bytes: 256,
            slice_work: 1,
            slices_per_batch: 1,
            metadata_work: 8,
            max_slices: Some(1),
            interleave_transactions: true,
            ..Default::default()
        };
        let mut mutated = false;
        for _ in 0..20000 {
            let report = store.transaction_persistent_gc(config)?;
            let observed = observe(&store)?;
            if observed["e_present"] == true {
                let runtime = store
                    .transaction_state()
                    .shared_region_runtime
                    .as_ref()
                    .unwrap()
                    .clone();
                if let Ok(admission) = runtime.begin_user_transaction_region() {
                    drop(admission);
                    instance
                        .get_typed_func::<(i32, i32), ()>(&mut store, "churn")?
                        .call(&mut store, (1, 0))?;
                    let changed = observe(&store)?;
                    let objects = changed["objects"].as_array().unwrap();
                    assert!(objects.iter().filter(|o| o["view"] == "epoch_e").any(|e| {
                        objects.iter().any(|c| {
                            c["view"] == "current"
                                && c["object"] == e["object"]
                                && c["version"] != e["version"]
                        })
                    }));
                    mutated = true;
                    break;
                }
            }
            assert!(
                !report.complete,
                "cycle finished before an interleaving boundary"
            );
        }
        assert!(mutated, "no immutable E/user boundary observed");
        Ok(())
    }

    #[test]
    // The census observes the marked graph before physical cleanup. A
    // synchronous collector exposes no host boundary between those phases.
    #[cfg(any(
        feature = "transaction-gc-retained",
        feature = "transaction-gc-parallel"
    ))]
    #[cfg_attr(
        any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
        ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
    )]
    fn native_file_shared_live_dead_and_final_generation_reuse() -> Result<()> {
        let (_dir, mut store, instance) = fixture()?;
        let config = TransactionPersistentGcConfig {
            slice_bytes: 64 * 1024,
            slice_work: 64,
            slices_per_batch: 1,
            metadata_work: 128,
            max_slices: Some(1),
            ..Default::default()
        };
        // Preserve the first node graph via $extra while the next seed drops
        // only its array. This guarantees a genuine shared live/dead chunk;
        // replacing every root alone can leave only wholly dead chunks.
        instance
            .get_typed_func::<(i32, i32), ()>(&mut store, "churn")?
            .call(&mut store, (1, 0))?;
        let mut old_generations = BTreeMap::new();
        let mut saw_shared_dead = false;
        let mut saw_reuse = false;
        let mut saw_actual_obsolete = false;
        let mut saw_actual_retirement = false;
        for round in 0..3 {
            instance
                .get_typed_func::<(i32, i32, i32, i32), ()>(&mut store, "seed")?
                .call(&mut store, (32, 8, 20000 + round * 100, 1))?;
            // Close only the existing object stream tails, so the production
            // retirement predicate can inspect their complete native chunks.
            let reader = store.transaction_state().durable_log.gc_page_reader()?;
            let mut streams = BTreeSet::new();
            for region in 0..reader.region_count()? {
                reader.with_region_view(region, |view| {
                    for b in 0..view.num_blocks() {
                        let b = u32::try_from(b)?;
                        let m = view.block_meta(b)?;
                        if m.is_active_or_sealed()?
                            && m.kind()? == GcBlockKind::ObjectData
                            && m.chunk_start == b
                        {
                            let stream = view.data_chunk_header(b)?.stream_id;
                            let transaction_stream = stream & 0x3fff_ffff;
                            if transaction_stream < 0x1fff_fff8 {
                                streams.insert(transaction_stream);
                            }
                        }
                    }
                    Ok(())
                })?;
            }
            for stream in streams {
                store
                    .transaction_state_mut()
                    .durable_log
                    .force_gc_stream_rollover_for_test(stream, false, true)?;
            }
            let mut complete = false;
            for step in 0..4096 {
                let measurement = super::super::super::persist::protection_measurement::begin();
                let r = store.transaction_persistent_gc(config)?;
                let decisions = measurement.finish();
                let events = decisions["events"].as_array().unwrap();
                saw_actual_obsolete |= events.iter().any(|e| {
                    e["decision"] == "proven_obsolete_record"
                        || e["decision"] == "proven_obsolete_extent"
                });
                saw_actual_retirement |= decisions["retired_extent_bytes"].as_u64().unwrap() > 0;
                let control_retired: u64 = events
                    .iter()
                    .filter(|e| e["path"] == "control" && e["decision"] == "retired")
                    .map(|e| e["extent_bytes"].as_u64().unwrap())
                    .sum();
                assert_eq!(control_retired, r.control_retired_bytes);
                // Keep every operational decision, but avoid a full body/
                // history census on bookkeeping-only slices. Sample actual
                // object predicates and retirement boundaries plus progress.
                let relevant = !saw_shared_dead
                    && events.iter().any(|e| {
                        e["path"] == "whole_dead"
                            && matches!(
                                e["decision"].as_str(),
                                Some("retain_record" | "proven_obsolete_record")
                            )
                    });
                if step % 256 == 0 {
                    std::eprintln!(
                        "native protection round={round} step={step} phase={} shared_dead={saw_shared_dead} reuse={saw_reuse} obsolete={saw_actual_obsolete} retired={saw_actual_retirement}",
                        store.transaction_state().durable_gc_phase()
                    );
                }
                if !relevant && !r.complete && step % 256 != 0 {
                    continue;
                }
                let sample = observe(&store)?;
                for e in sample["extents"].as_array().unwrap() {
                    let k = e["key"].as_array().unwrap();
                    let address = (
                        k[0].as_u64().unwrap(),
                        k[1].as_u64().unwrap(),
                        k[2].as_u64().unwrap(),
                        k[3].as_u64().unwrap(),
                    );
                    let generation = k[4].as_u64().unwrap();
                    if let Some(old) = old_generations.insert(address, generation) {
                        saw_reuse |= old < generation;
                    }
                    let records = e["records"].as_array().unwrap();
                    saw_shared_dead |= records.iter().any(|r| r["proven_obsolete"] == true)
                        && records
                            .iter()
                            .any(|r| r["reasons"].as_array().unwrap().contains(&json!("current")));
                }
                if r.complete {
                    complete = true;
                    break;
                }
            }
            std::eprintln!(
                "native protection completed round={round} shared_dead={saw_shared_dead} reuse={saw_reuse} obsolete={saw_actual_obsolete} retired={saw_actual_retirement}"
            );
            assert!(
                complete,
                "fixture GC did not finish within the deterministic call budget"
            );
            assert!(
                saw_shared_dead,
                "first controlled cycle did not expose the deliberately shared current/dead array chunk"
            );
            if saw_shared_dead && saw_reuse {
                break;
            }
        }
        assert!(
            saw_shared_dead,
            "no shared current/obsolete native chunk observed"
        );
        assert!(saw_reuse, "no final native chunk generation reuse observed");
        assert!(
            saw_actual_obsolete,
            "no production obsolete predicate observed"
        );
        assert!(
            saw_actual_retirement,
            "no confirmed guarded retirement observed"
        );
        Ok(())
    }
}
