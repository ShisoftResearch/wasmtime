use core::marker::PhantomData;

use crate::{PMut, PRef, Persist, PersistentRoot};

pub struct Tx<'tx> {
    _marker: PhantomData<&'tx mut ()>,
}

impl<'tx> Tx<'tx> {
    pub unsafe fn from_marker() -> Self {
        Self {
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn root_ref<'borrow, T: Persist>(
        &'borrow self,
        root: &(impl PersistentRoot<T> + ?Sized),
    ) -> PRef<'borrow, T> {
        PRef::from_id(root.persistent_id())
    }

    /// ```compile_fail
    /// use wasmtime_transaction_sdk::{PMut, Persist, StaticRoot, transaction};
    ///
    /// #[repr(C)]
    /// struct Counter {
    ///     value: u32,
    /// }
    ///
    /// unsafe impl Persist for Counter {
    ///     const TYPE_NAME: &'static str = "Counter";
    /// }
    ///
    /// static ROOT: StaticRoot<Counter> = StaticRoot::new();
    /// let leaked: PMut<'static, Counter> = transaction!(tx, { tx.root_mut(&ROOT) });
    /// let _ = leaked;
    /// ```
    #[inline(always)]
    pub fn root_mut<'borrow, T: Persist>(
        &'borrow mut self,
        root: &(impl PersistentRoot<T> + ?Sized),
    ) -> PMut<'borrow, T> {
        PMut::from_id(root.persistent_id())
    }

    /// Fail this transaction with `code`; nothing it staged takes effect.
    #[inline(always)]
    pub fn abort(&mut self, code: u32) -> ! {
        crate::marker::abort(code)
    }

    pub fn write_root<T: Persist>(&mut self, root: &(impl PersistentRoot<T> + ?Sized), value: T) {
        crate::marker::mark_transaction_func();

        let dst = unsafe { crate::marker::persistent_addr_mut(root.persistent_id()) }
            .cast::<core::mem::MaybeUninit<u8>>();
        let src = core::ptr::addr_of!(value).cast::<core::mem::MaybeUninit<u8>>();
        for offset in 0..core::mem::size_of::<T>() {
            unsafe {
                let byte = core::ptr::read_volatile(src.add(offset));
                core::ptr::write_volatile(dst.add(offset), byte);
            }
        }
        core::mem::forget(value);
    }
}
