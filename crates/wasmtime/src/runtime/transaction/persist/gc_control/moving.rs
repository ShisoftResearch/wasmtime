//! The control records of the offset moving GC epoch (wire classes 7..=10).
//! Compiled only into `transaction-gc-offset-moving` builds, where
//! `PersistentOffset::MovingControl` names [`MovingControl`]; the shared codec
//! in `gc_control.rs` and `ranged.rs` reaches them through
//! [`MovingControlRecords`].
use super::*;
use crate::runtime::transaction::persist::direct_move::{
    DirectMoveEpoch, DirectMoveRecord, DirectMoveRoot,
};
use crate::runtime::transaction::persist::direct_trace_rebind::DirectTraceRebind;

/// A control record of the moving GC epoch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MovingControl {
    /// One survivor move.
    Move(DirectMoveRecord),
    /// A root rewritten to the survivors' physical slots.
    PhysicalRoot(DirectMoveRoot),
    /// The epoch record that closes the moves.
    MovingEpoch(DirectMoveEpoch),
    /// The paged-GC trace rebound to the moved survivors.
    TraceRebind(DirectTraceRebind),
}

/// The wire class of a [`MovingControl`] record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MovingClass {
    Move,
    PhysicalRoot,
    MovingEpoch,
    TraceRebind,
}

/// Normalized duplicate keys; a physical root shares the root key space.
#[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum MovingKey {
    Move(u64, u32),
    MovingEpoch,
    TraceRebind,
}

/// A physical root decoded one slot at a time.
#[derive(Debug)]
pub(crate) struct PhysicalRootDecode {
    key: PersistentRootKey,
    version: u32,
    count: usize,
    slots: Vec<[u8; 16]>,
}

fn physical_root_key(root: &DirectMoveRoot) -> Result<PayloadKey> {
    Ok(PayloadKey::Root(
        if matches!(root.key, PersistentRootKey::Global { .. }) {
            ControlClass::Global.wire()
        } else {
            ControlClass::Table.wire()
        },
        crate::runtime::transaction::persistent_root_logical_id(root.key)? & ((1u64 << 60) - 1),
    ))
}

impl MovingControlRecords for MovingControl {
    type Class = MovingClass;
    type Key = MovingKey;
    type StagedDecode = PhysicalRootDecode;

    fn class_from_wire(n: u32) -> Option<MovingClass> {
        match n {
            7 => Some(MovingClass::Move),
            8 => Some(MovingClass::PhysicalRoot),
            9 => Some(MovingClass::MovingEpoch),
            10 => Some(MovingClass::TraceRebind),
            _ => None,
        }
    }
    fn class_wire(class: MovingClass) -> u32 {
        match class {
            MovingClass::Move => 7,
            MovingClass::PhysicalRoot => 8,
            MovingClass::MovingEpoch => 9,
            MovingClass::TraceRebind => 10,
        }
    }
    fn class(&self) -> MovingClass {
        match self {
            Self::Move(_) => MovingClass::Move,
            Self::PhysicalRoot(_) => MovingClass::PhysicalRoot,
            Self::MovingEpoch(_) => MovingClass::MovingEpoch,
            Self::TraceRebind(_) => MovingClass::TraceRebind,
        }
    }
    fn root_key(&self) -> Option<PersistentRootKey> {
        match self {
            Self::PhysicalRoot(root) => Some(root.key),
            _ => None,
        }
    }
    fn key(&self) -> Result<PayloadKey> {
        Ok(match self {
            Self::Move(record) => {
                record.validate()?;
                PayloadKey::Moving(MovingKey::Move(
                    record.replacement.object,
                    record.replacement.version,
                ))
            }
            Self::PhysicalRoot(root) => {
                root.validate()?;
                physical_root_key(root)?
            }
            Self::TraceRebind(trace) => {
                trace.encode()?;
                PayloadKey::Moving(MovingKey::TraceRebind)
            }
            Self::MovingEpoch(epoch) => {
                epoch.encode()?;
                PayloadKey::Moving(MovingKey::MovingEpoch)
            }
        })
    }
    fn encoded_len(&self) -> Result<usize> {
        Ok(match self {
            Self::Move(record) => record.encode()?.len(),
            Self::PhysicalRoot(root) => root.encode()?.len(),
            Self::MovingEpoch(epoch) => epoch.encode()?.len(),
            Self::TraceRebind(trace) => trace.encode()?.len(),
        })
    }
    fn encode_into(&self, out: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Move(record) => out.extend_from_slice(&record.encode()?),
            Self::PhysicalRoot(root) => out.extend_from_slice(&root.encode()?),
            Self::MovingEpoch(epoch) => out.extend_from_slice(&epoch.encode()?),
            Self::TraceRebind(trace) => out.extend_from_slice(&trace.encode()?),
        }
        Ok(())
    }
    fn decode(class: MovingClass, bytes: &[u8]) -> Result<Self> {
        Ok(match class {
            MovingClass::TraceRebind => Self::TraceRebind(DirectTraceRebind::decode(bytes)?),
            MovingClass::Move => Self::Move(DirectMoveRecord::decode(bytes)?),
            MovingClass::PhysicalRoot => Self::PhysicalRoot(DirectMoveRoot::decode(bytes)?),
            MovingClass::MovingEpoch => Self::MovingEpoch(DirectMoveEpoch::decode(bytes)?),
        })
    }

    fn fixed_payload_limit(class: MovingClass) -> Result<usize> {
        Ok(match class {
            MovingClass::Move => DirectMoveRecord::ENCODED_LEN,
            MovingClass::MovingEpoch => 8 + 8 + 20 + 8 + 8 + 8 + 8 + 4,
            MovingClass::TraceRebind => 188 + 340,
            MovingClass::PhysicalRoot => {
                bail!("variable control payload requires staged decoding")
            }
        })
    }
    fn staged_decode_start(
        class: MovingClass,
        r: &mut Reader<'_>,
    ) -> Result<Option<PhysicalRootDecode>> {
        if class != MovingClass::PhysicalRoot {
            return Ok(None);
        }
        ensure!(r.take(8)? == b"GCPR0001", "unknown physical root format");
        let key = crate::runtime::transaction::persistent_root_key_from_logical_id(r.u64()?)?
            .context("invalid physical root key")?;
        let version = r.u32()?;
        let count = r.u32()? as usize;
        ensure!(
            count.checked_mul(16) == Some(r.remaining()),
            "physical root slot framing mismatch"
        );
        ensure!(
            !matches!(key, PersistentRootKey::Recovered),
            "moving root must have a key"
        );
        crate::runtime::transaction::persistent_root_logical_id(key)?;
        ensure!(
            !matches!(key, PersistentRootKey::Global { .. }) || count == 1,
            "moving global requires one physical slot"
        );
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(count)
            .context("physical root allocation failed")?;
        Ok(Some(PhysicalRootDecode {
            key,
            version,
            count,
            slots,
        }))
    }
    fn staged_decode_unit(
        staged: PhysicalRootDecode,
        bytes: &[u8],
        at: &mut usize,
    ) -> Result<StagedMovingDecode<Self>> {
        let PhysicalRootDecode {
            key,
            version,
            count,
            mut slots,
        } = staged;
        if slots.len() == count {
            return Ok(StagedMovingDecode::Complete(Self::PhysicalRoot(
                DirectMoveRoot {
                    key,
                    version,
                    slots,
                },
            )));
        }
        let mut r = Reader::new(&bytes[*at..]);
        let slot: [u8; 16] = r.take(16)?.try_into().unwrap();
        crate::runtime::transaction::persist::direct_address::decode_direct_root_slot(&slot)?;
        slots
            .try_reserve(1)
            .context("physical root allocation failed")?;
        slots.push(slot);
        *at += r.at;
        Ok(StagedMovingDecode::Continue(PhysicalRootDecode {
            key,
            version,
            count,
            slots,
        }))
    }
    fn encodes_staged(&self) -> bool {
        matches!(self, Self::PhysicalRoot(_))
    }
    fn staged_encode_unit(
        &self,
        phase: &mut u8,
        at: &mut usize,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        let Self::PhysicalRoot(root) = self else {
            bail!("moving control record is not encoded in stages")
        };
        if *phase == 1 {
            out.extend_from_slice(b"GCPR0001");
            put64(
                out,
                crate::runtime::transaction::persistent_root_logical_id(root.key)?,
            );
            put32(out, root.version);
            put32(out, u32::try_from(root.slots.len())?);
            *phase = 2;
        } else if let Some(slot) = root.slots.get(*at) {
            out.extend_from_slice(slot);
            *at += 1;
        } else {
            return Ok(false);
        }
        Ok(true)
    }
    fn decoded_key(&self) -> Result<PayloadKey> {
        // The staged decoder validated every slot; `key` would rewalk them.
        match self {
            Self::PhysicalRoot(root) => physical_root_key(root),
            _ => self.key(),
        }
    }
}

/// Constructors for the moving records, for the moving capture and forget
/// paths.
impl ControlPayload {
    pub(crate) fn moved(record: DirectMoveRecord) -> Self {
        Self::Moving(MovingControl::Move(record))
    }
    pub(crate) fn physical_root(root: DirectMoveRoot) -> Self {
        Self::Moving(MovingControl::PhysicalRoot(root))
    }
    pub(crate) fn moving_epoch(epoch: DirectMoveEpoch) -> Self {
        Self::Moving(MovingControl::MovingEpoch(epoch))
    }
    pub(crate) fn trace_rebind(trace: DirectTraceRebind) -> Self {
        Self::Moving(MovingControl::TraceRebind(trace))
    }
    /// The physical root this payload carries, or the payload itself.
    pub(crate) fn into_physical_root(self) -> core::result::Result<DirectMoveRoot, Self> {
        match self {
            Self::Moving(MovingControl::PhysicalRoot(root)) => Ok(root),
            other => Err(other),
        }
    }
}
