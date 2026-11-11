//! Single-threaded full tracing for a synchronous reference collector.
//!
//! The caller holds a stable graph for this entire function. The only working
//! state is a stack and a mark set. No partial result authorizes reclamation.

use super::{GcError, GcGraph, GcView, ReadBudget, ScanRead, SliceError};
use alloc::collections::BTreeSet;
use alloc::vec::Vec;

const FULL_READ: ReadBudget = ReadBudget {
    bytes: u64::MAX,
    work: u64::MAX,
};

fn item<E>(read: ScanRead, cursor: u64) -> Result<Option<(Option<u64>, u64)>, SliceError<E>> {
    match read {
        ScanRead::Item {
            target,
            next_cursor,
            work,
            ..
        } if next_cursor > cursor && work > 0 => Ok(Some((target, next_cursor))),
        ScanRead::End { work, .. } if work > 0 => Ok(None),
        _ => Err(SliceError::Protocol(GcError::GraphContract)),
    }
}

pub(crate) fn trace<G: GcGraph>(
    graph: &mut G,
    view: GcView,
) -> Result<BTreeSet<u64>, SliceError<G::Error>> {
    let mut pending = Vec::new();
    let mut live = BTreeSet::new();
    let mut cursor = 0;
    while let Some((target, next)) = item(
        graph
            .root_at(view, cursor, FULL_READ)
            .map_err(SliceError::Graph)?,
        cursor,
    )? {
        if let Some(target) = target {
            pending.push(target);
        }
        cursor = next;
    }
    while let Some(object) = pending.pop() {
        if !live.insert(object) {
            continue;
        }
        let mut cursor = 0;
        while let Some((target, next)) = item(
            graph
                .edge_at(view, object, cursor, FULL_READ)
                .map_err(SliceError::Graph)?,
            cursor,
        )? {
            if let Some(target) = target {
                pending.push(target);
            }
            cursor = next;
        }
    }
    Ok(live)
}

#[cfg(test)]
mod tests;
