//! Test-only observations of existing retirement calls. Events are RAM-only,
//! thread-local, and optional. Repeated predicate probes count as repeated work;
//! they are not a second physical storage inventory or retirement authority.
use crate::runtime::transaction::SourceKey;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::string::String;
use std::vec::Vec;

thread_local! { static EVENTS: RefCell<Option<Vec<Value>>> = const { RefCell::new(None) }; }
pub(crate) struct Run {
    previous: Option<Vec<Value>>,
    finished: bool,
}
pub(crate) fn begin() -> Run {
    let previous = EVENTS.with(|s| s.replace(Some(Vec::new())));
    Run {
        previous,
        finished: false,
    }
}
pub(crate) fn record(
    path: &'static str,
    decision: &'static str,
    key: SourceKey,
    offset: Option<u64>,
    record_bytes: u64,
) {
    EVENTS.with(|slot| {
        if let Some(events)=slot.borrow_mut().as_mut() {
            events.push(json!({"path":path,"decision":decision,
                "key":[key.incarnation_high,key.incarnation_low,key.region,key.chunk,key.generation],
                "span_blocks":key.span_blocks,"extent_bytes":u64::from(key.span_blocks)*crate::runtime::vm::block_region::BLOCK_SIZE as u64,
                "offset":offset,"record_bytes":record_bytes}));
        }
    });
}
impl Run {
    pub(crate) fn finish(mut self) -> Value {
        let events = EVENTS
            .with(|s| s.replace(self.previous.take()))
            .unwrap_or_default();
        self.finished = true;
        let mut grouped = BTreeMap::<String, (u64, u64, BTreeMap<Vec<u64>, u64>)>::new();
        let mut retired = BTreeMap::<Vec<u64>, u64>::new();
        for event in &events {
            let group = grouped
                .entry(event["decision"].as_str().unwrap().into())
                .or_default();
            group.0 = group.0.checked_add(1).expect("retirement event overflow");
            group.1 = group
                .1
                .checked_add(event["record_bytes"].as_u64().unwrap())
                .expect("retirement probe byte overflow");
            let key: Vec<u64> = event["key"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap())
                .collect();
            let bytes = event["extent_bytes"].as_u64().unwrap();
            group.2.insert(key.clone(), bytes);
            if event["decision"] == "retired" {
                retired.insert(key, bytes);
            }
        }
        let by_decision: BTreeMap<_, _> = grouped
            .into_iter()
            .map(|(decision, (event_count, record_probe_bytes, extents))| {
                let bytes = extents
                    .values()
                    .try_fold(0u64, |n, v| n.checked_add(*v))
                    .expect("retirement extent total overflow");
                (
                    decision,
                    json!({"event_count":event_count,"record_probe_bytes":record_probe_bytes,
                "unique_extent_bytes":bytes,"unique_extents":extents.len()}),
                )
            })
            .collect();
        let retired_extent_bytes = retired
            .values()
            .try_fold(0u64, |n, v| n.checked_add(*v))
            .expect("retired byte total overflow");
        json!({"format":"native-retirement-decisions-v1","events":events,
            "by_decision":by_decision,"retired_extent_bytes":retired_extent_bytes,"retired_extents":retired.len(),
            "scope":"existing whole-dead, PGC history and selected-control retirement; repeated probes are work, not disjoint storage bytes; source_or_transition_guard aggregates readers/source leases/intents/quarantine; errors remain uncertain and never count as retired"})
    }
}
impl Drop for Run {
    fn drop(&mut self) {
        if !self.finished {
            EVENTS.with(|s| s.replace(self.previous.take()));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::prelude::*;
    use crate::runtime::transaction::persist::{GcObjectRetirementCursor, TxDurableLog};
    use crate::runtime::transaction::region_runtime::TransactionRegionRuntime;
    use crate::runtime::vm::block_region::{BLOCK_SIZE, FileBackedMemoryBlockRegion};

    #[test]
    fn native_empty_extent_reader_guard_decisions_then_final_reuse() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("protected");
        let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32)?;
        // Empty closed extent: WholeDead requires no invented liveness result.
        let chunk = region.alloc_data_chunk(0x4000_0007, 0, 64)?;
        region.flush_data_chunk(chunk)?;
        let tail = region.alloc_data_chunk(0x4000_0007, 1, 64)?;
        region.flush_data_chunk(tail)?;
        region.fence()?;
        let inc = region.view().storage_incarnation()?;
        let meta = region.view().block_meta(chunk)?;
        let key = SourceKey {
            incarnation_high: inc.high,
            incarnation_low: inc.low,
            region: 0,
            chunk,
            span_blocks: meta.chunk_blocks,
            generation: meta.generation,
        };
        drop(region);
        let mut log = TxDurableLog::open_file_backed(&path)?;
        let reader = log.gc_page_reader()?;
        let before =
            reader.with_region_view(0, |view| Ok(view.block_meta(chunk)?.as_bytes().to_vec()))?;
        let runtime = TransactionRegionRuntime::default();
        let _store = runtime.attach_store();
        let user = runtime.begin_user_transaction_region()?;
        // Reader leases exclude physical reuse across differing generations.
        let lease = runtime.acquire_source_lease(
            SourceKey {
                generation: key.generation + 1,
                ..key
            },
            &user,
        )?;
        let alias = lease.try_clone()?;
        drop(user);
        runtime.set_durable_gc_pending(true)?;
        let admission = runtime.begin_durable_gc_with_policy()?;
        let authority = runtime.source_retirement_authority(admission.permit())?;
        let mut cursor = GcObjectRetirementCursor::default();
        let observing = begin();
        loop {
            let report = log.retire_dead_object_chunks_step(
                &mut cursor,
                1,
                &mut |_| panic!("empty chunk has no object callback"),
                &authority,
            )?;
            if report.blocked {
                break;
            }
            assert!(!report.done, "reader-protected empty extent was not tested");
        }
        let blocked = observing.finish();
        assert!(
            blocked["by_decision"]["blocked_source_or_transition_guard"]["unique_extent_bytes"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(blocked["retired_extent_bytes"], 0);
        assert_eq!(
            before,
            reader.with_region_view(0, |view| Ok(view.block_meta(chunk)?.as_bytes().to_vec()))?
        );
        drop(lease);
        let still = log.retire_dead_object_chunks_step(
            &mut cursor,
            1,
            &mut |_| panic!("empty chunk"),
            &authority,
        )?;
        assert!(
            still.blocked,
            "cloned reader still owns the same physical fence"
        );
        drop(alias);
        let observing = begin();
        let retired = log.retire_dead_object_chunks_step(
            &mut cursor,
            1,
            &mut |_| panic!("empty chunk"),
            &authority,
        )?;
        assert_eq!(retired.retired_data_chunks.as_slice(), &[chunk]);
        let measured = observing.finish();
        assert_eq!(
            measured["retired_extent_bytes"],
            u64::from(key.span_blocks) * BLOCK_SIZE as u64
        );
        assert_eq!(
            measured["by_decision"]["backend_retired"]["unique_extents"],
            1
        );
        assert_eq!(measured["by_decision"]["retired"]["unique_extents"], 1);
        drop(authority);
        drop(admission);
        drop(reader);
        drop(log);
        let mut region = FileBackedMemoryBlockRegion::open_for_test(&path)?;
        let reused = region.alloc_data_chunk(0x4000_0008, 0, 64)?;
        assert_eq!(reused, chunk);
        assert_eq!(
            region.view().block_meta(reused)?.generation,
            key.generation + 1
        );
        Ok(())
    }
}
