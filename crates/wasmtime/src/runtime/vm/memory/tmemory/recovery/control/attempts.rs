//! One metadata capture shared by seal selection, carrier reduction and attempt
//! allocation. Orphan/provisional LPs advance observed maxima, never authority.
//! No body reads, durable reservations, log deletion, or recovery activation.
use super::super::super::durable_log::{BlockMeta, LogBlockHeader, StorageIncarnation};
use super::inventory::PhysicalInventory;
use super::semantic::ValidatedControlBundle;
use super::*;
use crate::runtime::transaction::persist::gc_control::ControlScope;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct AttemptEntry {
    pub(super) position: ReplayPosition,
    pub(super) entry: TxLogEntry,
    entry_count: u32,
}
#[derive(Clone, Copy, Debug)]
pub(super) enum AttemptStream {
    Control,
    Carrier,
}
impl AttemptEntry {
    /// Recheck captured metadata before either commit reducer consumes it.
    /// This detects split-step changes; callers must still hold a quiescent view.
    pub(super) fn validate(&self, view: &BlockRegionBackendView<'_>) -> Result<()> {
        let p = self.position;
        let meta = view.block_meta(p.block)?;
        let header = view.log_block_header(p.block)?;
        let current = view.log_block_entry(p.block, p.entry)?;
        self.validate_observation(view.storage_incarnation()?, meta, header, current)
    }

    /// Check fixed metadata already read under the caller's stable observation.
    /// This does not read or authenticate the referenced publication body.
    pub(super) fn validate_observation(
        &self,
        incarnation: StorageIncarnation,
        meta: BlockMeta,
        header: LogBlockHeader,
        current: TxLogEntry,
    ) -> Result<()> {
        let p = self.position;
        ensure!(
            incarnation == p.incarnation
                && meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::Log
                && meta.generation == p.generation
                && meta.chunk_start == p.block
                && meta.chunk_blocks == 1
                && meta.owner_thread == p.stream
                && header.magic == LOG_BLOCK_MAGIC
                && header.stream_id == p.stream
                && header.block_seq == p.sequence
                && header.entry_count == self.entry_count
                && p.entry < header.entry_count
                && current.validate_crc32()
                && current == self.entry,
            "selected carrier log changed during scan or control seal metadata changed"
        );
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ObservedAttempts {
    pub(crate) max_control_serial: Option<u64>,
    pub(crate) max_carrier_nonce: Option<u64>,
    pub(crate) max_control_txid: Option<u32>,
    pub(crate) max_carrier_txid: Option<u32>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ControlAllocationFrontiers {
    pub(crate) scope: ControlScope,
    pub(crate) next_control_serial: u64,
    pub(crate) next_attempt_nonce: u64,
    pub(crate) next_control_txid: u32,
    pub(crate) next_carrier_txid: u32,
}
#[derive(Debug)]
pub(crate) struct ControlAttemptMetadata {
    scope: ControlScope,
    observed: ObservedAttempts,
    control: Vec<AttemptEntry>,
    carriers: Vec<AttemptEntry>,
}
impl ControlAttemptMetadata {
    pub(crate) fn scope(&self) -> ControlScope {
        self.scope
    }
    #[cfg(test)]
    pub(crate) fn observed(&self) -> ObservedAttempts {
        self.observed
    }
    pub(super) fn entries(&self, stream: AttemptStream) -> &[AttemptEntry] {
        match stream {
            AttemptStream::Control => &self.control,
            AttemptStream::Carrier => &self.carriers,
        }
    }
    /// Arithmetic result only, not a durable allocation reservation. Once logs
    /// are retired the writer must preserve every txid maximum in retained newer
    /// LPs or an independently durable protocol; scalar floors omit txids.
    /// Data-only attempts are intentionally not counted: without an LP they
    /// cannot supply committed carriers, and control LPs encode serial not nonce.
    pub(crate) fn allocation_frontiers(
        &self,
        selected: Option<&ValidatedControlBundle>,
    ) -> Result<ControlAllocationFrontiers> {
        let mut serial = next_u64(self.observed.max_control_serial)?;
        let mut nonce = next_u64(self.observed.max_carrier_nonce)?;
        let mut control_txid = self.observed.max_control_txid;
        let mut carrier_txid = self.observed.max_carrier_txid;
        let mut control_floor = 1;
        let mut carrier_floor = 1;
        if let Some(bundle) = selected {
            let floors = bundle
                .floor(self.scope)
                .context("selected bundle lacks attempt scope floors")?;
            serial = serial.max(floors.next_control_serial);
            nonce = nonce.max(floors.next_attempt_nonce);
            if bundle.id().scope == self.scope {
                serial = serial.max(
                    bundle
                        .id()
                        .serial
                        .checked_add(1)
                        .context("control serial exhausted")?,
                );
                nonce = nonce.max(
                    bundle
                        .id()
                        .nonce
                        .checked_add(1)
                        .context("control nonce exhausted")?,
                );
            }
            // Only these two namespaces affect attempt txid floors. The
            // complete selected contract is strictly keyed; two lookups avoid
            // scanning unrelated application streams in one frontier unit.
            for stream in [GC_CONTROL_STREAM, GC_CARRIER_STREAM] {
                let key = (self.scope, stream);
                let streams = &bundle.contract().streams;
                if let Ok(at) = streams.binary_search_by_key(&key, |s| (s.scope, s.stream)) {
                    let s = &streams[at];
                    let (floor, maximum) = if stream == GC_CONTROL_STREAM {
                        (&mut control_floor, &mut control_txid)
                    } else {
                        (&mut carrier_floor, &mut carrier_txid)
                    };
                    *floor = (*floor).max(s.state.next_txid_floor());
                    if let crate::runtime::transaction::persist::gc_control::CapturedStreamState::Closed(c) = &s.state {
                        *maximum = Some(maximum.map_or(c.final_txid, |n| n.max(c.final_txid)));
                    }
                }
            }
        }
        ensure!(
            control_floor <= u32::MAX >> 1 && carrier_floor <= u32::MAX >> 1,
            "selected maintenance transaction IDs exhausted"
        );
        Ok(ControlAllocationFrontiers {
            scope: self.scope,
            next_control_serial: serial,
            next_attempt_nonce: nonce,
            next_control_txid: next_txid(control_txid)?.max(control_floor),
            next_carrier_txid: next_txid(carrier_txid)?.max(carrier_floor),
        })
    }
}
fn next_u64(maximum: Option<u64>) -> Result<u64> {
    maximum.map_or(Ok(1), |n| {
        n.checked_add(1)
            .context("control attempt identity exhausted")
    })
}
fn next_txid(maximum: Option<u32>) -> Result<u32> {
    let next = maximum
        .map_or(Some(1), |n| n.checked_add(1))
        .context("control transaction ID exhausted")?;
    ensure!(next <= u32::MAX >> 1, "control transaction ID exhausted");
    Ok(next)
}

#[derive(Debug, Default)]
pub(crate) struct ControlAttemptCursor {
    staged: ranged::AttemptRead,
    scope: Option<ControlScope>,
    stream: usize,
    block: usize,
    entry: u32,
    header: Option<(u32, u32, u32, u32)>,
    previous_sequence: Option<u32>,
    observed: ObservedAttempts,
    control: Vec<AttemptEntry>,
    carriers: Vec<AttemptEntry>,
    allocation_only: bool,
    done: bool,
    poisoned: bool,
}
impl ControlAttemptCursor {
    /// Read the same validated metadata/maxima without retaining LP vectors
    /// that an allocation-only consumer would otherwise destroy at finish.
    pub(crate) fn allocation_only() -> Self {
        Self {
            allocation_only: true,
            ..Self::default()
        }
    }
    /// Reuses the complete immutable inventory. One unit reads/revalidates a
    /// header and at most one LP. Keep inventory and mapped views stable through
    /// finish; this is not a concurrent snapshot protocol.
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        inventory: &PhysicalInventory,
        work: usize,
    ) -> Result<bool> {
        ensure!(!self.poisoned, "control attempt scan requires restart");
        let result = self.step_inner(view, inventory, work);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn step_inner(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        inventory: &PhysicalInventory,
        work: usize,
    ) -> Result<bool> {
        ensure!(work > 0, "control attempt scan requires positive work");
        // Preserve this older API's one-header/LP work unit and its per-call
        // revalidation behavior. The cooperative API ranges those same pure
        // validators instead of manufacturing byte charges around these reads.
        let inc = view.storage_incarnation()?;
        let scope = inventory.scope;
        ensure!(
            scope.incarnation_high == inc.high
                && scope.incarnation_low == inc.low
                && self.scope.is_none_or(|old| old == scope),
            "control attempt storage scope changed"
        );
        self.scope = Some(scope);
        for _ in 0..work {
            if self.done {
                break;
            }
            if self.stream == 2 {
                self.done = true;
                break;
            }
            let stream = [GC_CONTROL_STREAM, GC_CARRIER_STREAM][self.stream];
            let Some(address) = inventory
                .streams
                .get(&stream)
                .and_then(|s| s.logs.get(self.block))
                .copied()
            else {
                self.advance_stream();
                continue;
            };
            let meta = view.block_meta(address.block)?;
            let header = view.log_block_header(address.block)?;
            self.validate_block(view.block_size(), address, meta, header, stream)?;
            if self.entry == header.entry_count {
                self.previous_sequence = Some(address.sequence);
                self.block += 1;
                self.entry = 0;
                self.header = None;
                continue;
            }
            ensure!(
                self.entry < header.entry_count,
                "control attempt entry exceeds captured count"
            );
            let entry = view.log_block_entry(address.block, self.entry)?;
            self.admit_entry(address, header, entry, stream)?;
            self.entry += 1;
        }
        Ok(self.done)
    }
    fn advance_stream(&mut self) {
        self.stream += 1;
        self.block = 0;
        self.entry = 0;
        self.header = None;
        self.previous_sequence = None;
    }
    pub(crate) fn finish(self) -> Result<Arc<ControlAttemptMetadata>> {
        ensure!(
            self.done && !self.poisoned,
            "control attempt scan incomplete or failed"
        );
        Ok(Arc::new(ControlAttemptMetadata {
            scope: self.scope.context("control attempt scope missing")?,
            observed: self.observed,
            control: self.control,
            carriers: self.carriers,
        }))
    }
}
/// Bootstrap index ONLY: control/carrier allocation and log headers, never data
/// headers or bodies. Not a complete semantic inventory. After newest-seal
/// selection and selected closure validation, semantic recovery separately
/// captures the complete PhysicalInventory. This is an additional O(blocks)
/// metadata pass, not a second LP buffer.
pub(super) fn inventory(
    view: &BlockRegionBackendView<'_>,
    region: u32,
) -> Result<PhysicalInventory> {
    let inc = view.storage_incarnation()?;
    let mut result = PhysicalInventory {
        scope: ControlScope {
            incarnation_high: inc.high,
            incarnation_low: inc.low,
            region,
        },
        streams: BTreeMap::new(),
    };
    let capacity = view
        .block_size()
        .checked_sub(size_of::<super::super::super::durable_log::LogBlockHeader>())
        .context("control bootstrap block too short")?
        / size_of::<TxLogEntry>();
    for at in 0..view.num_blocks() {
        let block = u32::try_from(at).context("control bootstrap block index overflow")?;
        let meta = view.block_meta(block)?;
        if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::Log {
            continue;
        }
        if !matches!(meta.owner_thread, GC_CONTROL_STREAM | GC_CARRIER_STREAM) {
            continue;
        }
        let header = view.log_block_header(block)?;
        ensure!(
            meta.chunk_start == block
                && meta.chunk_blocks == 1
                && header.magic == LOG_BLOCK_MAGIC
                && header.stream_id == meta.owner_thread
                && header.entry_count as usize <= capacity,
            "control bootstrap log header identity mismatch"
        );
        let stream = result.streams.entry(header.stream_id).or_default();
        stream
            .logs
            .push(super::super::committed_scan::IndexedLogBlock {
                block,
                generation: meta.generation,
                sequence: header.block_seq,
            });
        stream.next_log_sequence = stream.next_log_sequence.max(
            header
                .block_seq
                .checked_add(1)
                .context("control bootstrap sequence exhausted")?,
        );
    }
    for stream in result.streams.values_mut() {
        stream.logs.sort_unstable_by_key(|log| log.sequence);
        ensure!(
            stream
                .logs
                .windows(2)
                .all(|pair| pair[0].sequence < pair[1].sequence),
            "duplicate or conflicting control log block sequence"
        );
    }
    Ok(result)
}
#[cfg(test)]
mod tests;

mod ranged;
