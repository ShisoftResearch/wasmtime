//! Actual mapping I/O faults for storage-protocol tests only.
use super::*;
use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MappingIoFaultKind {
    Write,
    Flush,
    FenceData,
    FenceAll,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MappingIoFaultTiming {
    Before,
    After,
}
#[derive(Debug)]
struct Fault {
    key: StorageCoordinationKey,
    kind: MappingIoFaultKind,
    nth: usize,
    seen: usize,
    timing: MappingIoFaultTiming,
}
thread_local! { static FAULT: RefCell<Option<Fault>> = const { RefCell::new(None) }; }
#[must_use]
pub(crate) struct MappingIoFaultGuard {
    previous: Option<Fault>,
    _same_thread: PhantomData<Rc<()>>,
}
impl Drop for MappingIoFaultGuard {
    fn drop(&mut self) {
        FAULT.with(|slot| *slot.borrow_mut() = self.previous.take());
    }
}
/// The nth matching actual backing/kind operation fails exactly once. Other
/// files/operation kinds do not consume its count. After models lost ack.
pub(crate) fn inject_mapping_io_fault(
    key: StorageCoordinationKey,
    kind: MappingIoFaultKind,
    nth: usize,
    timing: MappingIoFaultTiming,
) -> MappingIoFaultGuard {
    assert!(nth > 0);
    let previous = FAULT.with(|slot| {
        slot.replace(Some(Fault {
            key,
            kind,
            nth,
            seen: 0,
            timing,
        }))
    });
    MappingIoFaultGuard {
        previous,
        _same_thread: PhantomData,
    }
}
pub(super) fn before(mapping: &FileBackedMapping, kind: MappingIoFaultKind) -> Result<()> {
    check(mapping, kind, MappingIoFaultTiming::Before)
}
pub(super) fn after(mapping: &FileBackedMapping, kind: MappingIoFaultKind) -> Result<()> {
    check(mapping, kind, MappingIoFaultTiming::After)
}
fn check(
    mapping: &FileBackedMapping,
    kind: MappingIoFaultKind,
    timing: MappingIoFaultTiming,
) -> Result<()> {
    if FAULT.with(|slot| slot.borrow().is_none()) {
        return Ok(());
    }
    let key = mapping.storage_coordination_key()?;
    let fail = FAULT.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(fault) = slot.as_mut() else {
            return false;
        };
        if fault.key != key || fault.kind != kind {
            return false;
        }
        if timing == MappingIoFaultTiming::Before {
            fault.seen = fault.seen.saturating_add(1);
        }
        if fault.seen == fault.nth && fault.timing == timing {
            *slot = None;
            true
        } else {
            false
        }
    });
    ensure!(!fail, "injected actual mapping {kind:?} fault {timing:?}");
    Ok(())
}

#[cfg(test)]
mod tests;
