//! User transaction permits, counted on per-thread stripes.
//!
//! Each stripe holds a permit count and a `CLOSED` bit. A permit enters
//! without `gc_state` only by a compare-exchange on its own stripe that finds
//! `CLOSED` clear. Freezing sets `CLOSED` on every stripe with a fetch-or,
//! which returns that stripe's count. Both are read-modify-writes of one word,
//! so each lock-free entry is either already in the frozen count or fails.
//! While frozen, only `gc_state` holders add permits, so a frozen count is
//! exact and can only fall.
//!
//! The stripes are frozen while user admission is closed: closing the mirror
//! freezes them first. A `gc_state` holder that reads an exact count freezes
//! them too, which keeps new users out until it releases the lock, as the
//! mutex alone did. They thaw when `gc_state` is released with the mirror open.
use super::*;
use core::ops::{Deref, DerefMut};
use std::sync::atomic::AtomicBool;

const STRIPES: usize = 64;
const CLOSED: u64 = 1 << 63;

#[derive(Debug, Default)]
#[repr(align(128))]
struct Stripe(AtomicU64);

#[derive(Debug)]
pub(super) struct UserPermitStripes {
    stripes: [Stripe; STRIPES],
    /// Written only under `gc_state`.
    frozen: AtomicBool,
}

impl Default for UserPermitStripes {
    fn default() -> Self {
        Self {
            stripes: core::array::from_fn(|_| Stripe::default()),
            frozen: AtomicBool::new(false),
        }
    }
}

fn thread_stripe() -> usize {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::thread_local! {
        static STRIPE: usize = (NEXT.fetch_add(1, Ordering::Relaxed) as usize) % STRIPES;
    }
    STRIPE.with(|stripe| *stripe)
}

impl UserPermitStripes {
    /// Enter without `gc_state`; `None` while frozen.
    pub(super) fn try_enter(&self) -> Option<usize> {
        let index = thread_stripe();
        let stripe = &self.stripes[index].0;
        let mut current = stripe.load(Ordering::Relaxed);
        loop {
            if current & CLOSED != 0 {
                return None;
            }
            match stripe.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(index),
                Err(observed) => current = observed,
            }
        }
    }

    /// Enter under `gc_state`, after the caller checked canonical admission.
    pub(super) fn enter_locked(&self, _state: &GcStateGuard<'_>) -> Result<usize> {
        let index = thread_stripe();
        let previous = self.stripes[index].0.fetch_add(1, Ordering::AcqRel);
        if (previous & !CLOSED) + 1 >= CLOSED {
            self.stripes[index].0.fetch_sub(1, Ordering::AcqRel);
            bail!("active transaction commit count overflow");
        }
        Ok(index)
    }

    pub(super) fn exit(&self, index: usize) {
        self.stripes[index].0.fetch_sub(1, Ordering::AcqRel);
    }

    /// Freeze every stripe and return the exact permit count.
    pub(super) fn freeze(&self) -> u64 {
        self.frozen.store(true, Ordering::Relaxed);
        self.stripes
            .iter()
            .map(|stripe| stripe.0.fetch_or(CLOSED, Ordering::AcqRel) & !CLOSED)
            .sum()
    }

    /// Sum without freezing. A permit held across the call is counted.
    pub(super) fn observe(&self) -> u64 {
        self.stripes
            .iter()
            .map(|stripe| stripe.0.load(Ordering::Acquire) & !CLOSED)
            .sum()
    }

    fn thaw(&self) {
        if self.frozen.load(Ordering::Relaxed) {
            self.frozen.store(false, Ordering::Relaxed);
            for stripe in &self.stripes {
                stripe.0.fetch_and(!CLOSED, Ordering::AcqRel);
            }
        }
    }
}

/// `gc_state`, released only after the stripes match the admission mirror.
pub(super) struct GcStateGuard<'a> {
    guard: Option<MutexGuard<'a, GcCoordinationState>>,
    runtime: &'a TransactionRegionRuntimeInner,
}

impl<'a> GcStateGuard<'a> {
    pub(super) fn new(
        guard: MutexGuard<'a, GcCoordinationState>,
        runtime: &'a TransactionRegionRuntimeInner,
    ) -> Self {
        Self {
            guard: Some(guard),
            runtime,
        }
    }

    /// Exact count of user permits. Keeps new users out until release.
    pub(super) fn user_commits(&self) -> u64 {
        self.runtime.user_permits.freeze()
    }

    /// At least every permit held across the call; admits new users meanwhile.
    pub(super) fn user_commits_observed(&self) -> u64 {
        self.runtime.user_permits.observe()
    }

    /// Wait on a condition variable paired with `gc_state`.
    pub(super) fn wait(mut self, condvar: &std::sync::Condvar) -> Result<Self> {
        self.release();
        let runtime = self.runtime;
        let guard = self.guard.take().expect("live gc_state guard");
        let guard = condvar
            .wait(guard)
            .map_err(|_| crate::format_err!("transaction GC coordination lock poisoned"))?;
        Ok(Self::new(guard, runtime))
    }

    fn release(&self) {
        let Some(state) = &self.guard else {
            return;
        };
        self.runtime
            .attached_stores_hint
            .store(state.attached_stores, Ordering::Release);
        if !std::thread::panicking()
            && self.runtime.user_admission_open.load(Ordering::Acquire)
        {
            self.runtime.user_permits.thaw();
        }
    }
}

impl Deref for GcStateGuard<'_> {
    type Target = GcCoordinationState;
    fn deref(&self) -> &GcCoordinationState {
        self.guard.as_ref().expect("live gc_state guard")
    }
}

impl DerefMut for GcStateGuard<'_> {
    fn deref_mut(&mut self) -> &mut GcCoordinationState {
        self.guard.as_mut().expect("live gc_state guard")
    }
}

impl Drop for GcStateGuard<'_> {
    fn drop(&mut self) {
        self.release();
    }
}
