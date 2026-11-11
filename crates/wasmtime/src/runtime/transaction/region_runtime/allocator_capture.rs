//! Ranged RAM allocator observation under actual capture admission.
//! A header is an observation, not a permit or publication authority.
use super::*;
use core::ops::Bound::{Excluded, Unbounded};

#[derive(Clone, Debug)]
pub(crate) struct DurableStreamAllocatorHeader {
    epoch: Arc<()>,
    pub(crate) next_stream_id: u32,
    pub(crate) selected_birth_floor: Option<u32>,
    pub(crate) assigned_len: usize,
}

impl PartialEq for DurableStreamAllocatorHeader {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.epoch, &other.epoch)
            && self.next_stream_id == other.next_stream_id
            && self.selected_birth_floor == other.selected_birth_floor
            && self.assigned_len == other.assigned_len
    }
}
impl Eq for DurableStreamAllocatorHeader {}

impl DurableLogSegmentRegistry {
    pub(super) fn invalidate_capture_observation(&mut self) {
        self.observation_epoch = Arc::new(());
    }

    pub(super) fn set_assigned_scope(&mut self, stream: u32, scope: ControlScope) {
        if self.assigned_log_segment_stream_ids[&stream].scope != Some(scope) {
            self.invalidate_capture_observation();
            self.assigned_log_segment_stream_ids
                .get_mut(&stream)
                .unwrap()
                .scope = Some(scope);
        }
    }

    fn capture_header(&self) -> Result<DurableStreamAllocatorHeader> {
        Ok(DurableStreamAllocatorHeader {
            epoch: self.observation_epoch.clone(),
            // A shared issuer can advance without mutating this registry.
            next_stream_id: self.current_next()?,
            selected_birth_floor: self.selected_birth_floor,
            assigned_len: self.assigned_log_segment_stream_ids.len(),
        })
    }
}

impl TransactionRegionRuntime {
    fn with_capture_allocator<R>(
        &self,
        permit: &PersistentGcRegionPermit,
        read: impl FnOnce(&DurableLogSegmentRegistry) -> Result<R>,
    ) -> Result<R> {
        ensure!(
            Arc::ptr_eq(&self.0, &permit.runtime.0),
            "foreign stream capture permit"
        );
        // Preserve the bulk API's lock order and keep admission held until
        // the fixed header or one actual BTree entry has been observed.
        let admission = self.lock_gc_state()?;
        ensure!(
            admission.gc_active && admission.active_user_commits == 0,
            "stream capture requires active quiescent GC admission"
        );
        let registry = self.lock_log_segments()?;
        read(&registry)
    }

    pub(crate) fn capture_durable_stream_allocator_header(
        &self,
        permit: &PersistentGcRegionPermit,
    ) -> Result<DurableStreamAllocatorHeader> {
        self.with_capture_allocator(permit, |registry| registry.capture_header())
    }

    /// Read one actual assignment strictly after `after`, or explicit end.
    /// Every request checks the entire fixed header before exposing an entry.
    pub(crate) fn capture_durable_stream_allocator_entry(
        &self,
        permit: &PersistentGcRegionPermit,
        expected: &DurableStreamAllocatorHeader,
        after: Option<u32>,
    ) -> Result<Option<(DurableLogSegment, Option<ControlScope>)>> {
        self.with_capture_allocator(permit, |registry| {
            ensure!(
                registry.capture_header()? == *expected,
                "stream allocator changed during control metadata capture"
            );
            let start = after.map_or(Unbounded, Excluded);
            Ok(registry
                .assigned_log_segment_stream_ids
                .range((start, Unbounded))
                .next()
                .map(|(&stream_id, assigned)| {
                    (
                        DurableLogSegment {
                            stream_id,
                            lease_id: assigned.lease_id,
                        },
                        assigned.scope,
                    )
                }))
        })
    }
}

#[cfg(test)]
mod tests;
