use crate::prelude::*;
use alloc::sync::Arc;
use core::mem::size_of;
use std::sync::{Mutex, MutexGuard};

const CLASSES: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub(crate) enum ResourceClass {
    Metadata,
    Payload,
    Workspace,
    Snapshot,
    Bindings,
    Types,
    Recovery,
    Scratch,
}

impl ResourceClass {
    pub(crate) fn permits_payload(self) -> bool {
        matches!(
            self,
            Self::Payload | Self::Workspace | Self::Snapshot | Self::Recovery
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResourceLimits {
    pub(crate) total_bytes: usize,
    pub(crate) class_bytes: [usize; CLASSES],
    pub(crate) max_reservations: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        let total_bytes = 256 * 1024 * 1024;
        Self {
            total_bytes,
            class_bytes: [total_bytes; CLASSES],
            max_reservations: 65_536,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ResourceUsage {
    /// Requested capacities plus live reservation headers, not allocator/RSS bytes.
    pub(crate) reserved_bytes: usize,
    pub(crate) peak_reserved_bytes: usize,
    pub(crate) by_class: [usize; CLASSES],
    pub(crate) peak_by_class: [usize; CLASSES],
    pub(crate) live_reservations: usize,
    pub(crate) peak_reservations: usize,
    /// Fixed owner and Arc header; excludes backend/global-allocator overhead.
    pub(crate) fixed_owner_bytes: usize,
}

#[derive(Debug)]
struct Shared {
    limits: ResourceLimits,
    state: Mutex<ResourceUsage>,
}

/// Cloning shares one quota across attached consumers, rather than multiplying
/// the allowance. No lock is retained during allocation, I/O or callbacks.
#[derive(Clone, Debug)]
pub(crate) struct ResourceBudget(Arc<Shared>);

impl ResourceBudget {
    pub(crate) fn new(limits: ResourceLimits) -> Result<Self> {
        ensure!(
            limits
                .class_bytes
                .iter()
                .all(|limit| *limit <= limits.total_bytes),
            "resource class exceeds aggregate limit"
        );
        Ok(Self(Arc::new(Shared {
            limits,
            state: Mutex::new(ResourceUsage {
                fixed_owner_bytes: size_of::<Shared>() + 2 * size_of::<usize>(),
                ..ResourceUsage::default()
            }),
        })))
    }

    fn lock(&self) -> Result<MutexGuard<'_, ResourceUsage>> {
        self.0
            .state
            .lock()
            .map_err(|_| crate::format_err!("access resource budget poisoned"))
    }

    pub(crate) fn limits(&self) -> ResourceLimits {
        self.0.limits
    }
    pub(crate) fn usage(&self) -> Result<ResourceUsage> {
        Ok(*self.lock()?)
    }

    pub(crate) fn reserve(
        &self,
        class: ResourceClass,
        bytes: usize,
    ) -> Result<ResourceReservation> {
        let charged = bytes
            .checked_add(size_of::<ResourceReservation>())
            .context("resource reservation size overflow")?;
        let mut state = self.lock()?;
        let count = state
            .live_reservations
            .checked_add(1)
            .context("resource owner count overflow")?;
        let total = state
            .reserved_bytes
            .checked_add(charged)
            .context("aggregate resource overflow")?;
        let category = state.by_class[class as usize]
            .checked_add(charged)
            .context("resource class overflow")?;
        ensure!(
            count <= self.0.limits.max_reservations,
            "access resource owner limit reached"
        );
        ensure!(
            total <= self.0.limits.total_bytes,
            "aggregate access resource limit reached"
        );
        ensure!(
            category <= self.0.limits.class_bytes[class as usize],
            "access resource class limit reached"
        );
        state.live_reservations = count;
        state.reserved_bytes = total;
        state.by_class[class as usize] = category;
        state.peak_reservations = state.peak_reservations.max(count);
        state.peak_reserved_bytes = state.peak_reserved_bytes.max(total);
        state.peak_by_class[class as usize] = state.peak_by_class[class as usize].max(category);
        Ok(ResourceReservation {
            owner: self.clone(),
            class,
            bytes,
        })
    }
}

/// No infallible Clone and no detached byte count: each owner keeps its charge
/// until drop, including after its creator's cache or budget handle is gone.
#[derive(Debug)]
pub(crate) struct ResourceReservation {
    owner: ResourceBudget,
    class: ResourceClass,
    bytes: usize,
}

impl ResourceReservation {
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
    pub(crate) fn class(&self) -> ResourceClass {
        self.class
    }
    pub(crate) fn budget(&self) -> &ResourceBudget {
        &self.owner
    }
    pub(crate) fn try_clone(&self) -> Result<Self> {
        self.owner.reserve(self.class, self.bytes)
    }

    pub(crate) fn resize(&mut self, bytes: usize) -> Result<()> {
        let old = self.bytes + size_of::<Self>();
        let new = bytes
            .checked_add(size_of::<Self>())
            .context("resource resize overflow")?;
        let mut state = self.owner.lock()?;
        let total = state
            .reserved_bytes
            .checked_sub(old)
            .and_then(|n| n.checked_add(new))
            .context("aggregate resource resize overflow")?;
        let category = state.by_class[self.class as usize]
            .checked_sub(old)
            .and_then(|n| n.checked_add(new))
            .context("resource class resize overflow")?;
        ensure!(
            total <= self.owner.0.limits.total_bytes,
            "aggregate access resource limit reached"
        );
        ensure!(
            category <= self.owner.0.limits.class_bytes[self.class as usize],
            "access resource class limit reached"
        );
        state.reserved_bytes = total;
        state.by_class[self.class as usize] = category;
        state.peak_reserved_bytes = state.peak_reserved_bytes.max(total);
        state.peak_by_class[self.class as usize] =
            state.peak_by_class[self.class as usize].max(category);
        drop(state);
        self.bytes = bytes;
        Ok(())
    }

    /// Ownership transfer changes classification without temporarily releasing
    /// the aggregate charge or allocating/copying the resource.
    pub(crate) fn reclassify(&mut self, class: ResourceClass) -> Result<()> {
        if class == self.class {
            return Ok(());
        }
        let charged = self.bytes + size_of::<Self>();
        let mut state = self.owner.lock()?;
        let category = state.by_class[class as usize]
            .checked_add(charged)
            .context("resource transfer overflow")?;
        ensure!(
            category <= self.owner.0.limits.class_bytes[class as usize],
            "access resource class limit reached"
        );
        state.by_class[self.class as usize] -= charged;
        state.by_class[class as usize] = category;
        state.peak_by_class[class as usize] = state.peak_by_class[class as usize].max(category);
        drop(state);
        self.class = class;
        Ok(())
    }
}

impl Drop for ResourceReservation {
    fn drop(&mut self) {
        let charged = self.bytes + size_of::<Self>();
        let mut state = self
            .owner
            .0
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.reserved_bytes -= charged;
        state.by_class[self.class as usize] -= charged;
        state.live_reservations -= 1;
    }
}

#[cfg(test)]
mod tests;
