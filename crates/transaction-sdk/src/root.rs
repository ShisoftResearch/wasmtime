use core::marker::PhantomData;
use core::mem::MaybeUninit;

use crate::{Persist, PersistentId, marker};

/// A root whose transactional-memory storage is placed by the Wasm linker.
///
/// Declare automatic roots as `static` values. The reserved bytes are never
/// accessed through ordinary Wasm memory; their linked address identifies the
/// corresponding range in transactional memory after rewriting.
#[repr(C)]
pub struct StaticRoot<T: Persist> {
    storage: MaybeUninit<T>,
    // Give zero-sized persistent types distinct linked addresses as well.
    reserved: u8,
}

// `storage` is only an address reservation. Persistent access is routed to the
// rewritten transactional memory and remains scoped by `Tx`.
unsafe impl<T: Persist> Sync for StaticRoot<T> {}

impl<T: Persist> StaticRoot<T> {
    pub const fn new() -> Self {
        Self {
            storage: MaybeUninit::uninit(),
            reserved: 0,
        }
    }

    #[inline(always)]
    pub fn id(&self) -> PersistentId {
        PersistentId::tmemory_offset(self.storage.as_ptr() as usize as u32)
    }
}

impl<T: Persist> Default for StaticRoot<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy)]
pub struct Root<T: Persist> {
    id: PersistentId,
    _marker: PhantomData<T>,
}

impl<T: Persist> Root<T> {
    pub const fn from_id(id: PersistentId) -> Self {
        Self {
            id,
            _marker: PhantomData,
        }
    }

    pub const fn tmemory_offset(offset: u32) -> Self {
        Self::from_id(PersistentId::tmemory_offset(offset))
    }

    pub const fn id(&self) -> PersistentId {
        self.id
    }
}

mod private {
    pub trait Sealed {}
}

/// A typed source of persistent root storage.
pub trait PersistentRoot<T: Persist>: private::Sealed {
    #[doc(hidden)]
    fn persistent_id(&self) -> PersistentId;
}

impl<T: Persist> private::Sealed for Root<T> {}

impl<T: Persist> PersistentRoot<T> for Root<T> {
    #[inline(always)]
    fn persistent_id(&self) -> PersistentId {
        self.id
    }
}

impl<T: Persist> private::Sealed for StaticRoot<T> {}

impl<T: Persist> PersistentRoot<T> for StaticRoot<T> {
    #[inline(always)]
    fn persistent_id(&self) -> PersistentId {
        PersistentId::tmemory_offset(self.storage.as_ptr() as usize as u32)
    }
}

#[derive(Clone, Copy)]
pub struct PRef<'tx, T: Persist> {
    id: PersistentId,
    _marker: PhantomData<&'tx T>,
}

impl<'tx, T: Persist> PRef<'tx, T> {
    #[inline(always)]
    pub(crate) const fn from_id(id: PersistentId) -> Self {
        Self {
            id,
            _marker: PhantomData,
        }
    }

    pub fn as_ref(self) -> &'tx T {
        unsafe { &*(marker::persistent_addr_mut(self.id) as *const T) }
    }
}

pub struct PMut<'tx, T: Persist> {
    id: PersistentId,
    _marker: PhantomData<&'tx mut T>,
}

impl<'tx, T: Persist> PMut<'tx, T> {
    #[inline(always)]
    pub(crate) const fn from_id(id: PersistentId) -> Self {
        Self {
            id,
            _marker: PhantomData,
        }
    }

    pub fn as_mut(self) -> &'tx mut T {
        unsafe { &mut *(marker::persistent_addr_mut(self.id) as *mut T) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    struct Pair {
        a: u32,
        b: u32,
    }

    unsafe impl Persist for Pair {
        const TYPE_NAME: &'static str = "Pair";
    }

    #[test]
    fn root_keeps_typed_persistent_identity() {
        let root = Root::<Pair>::tmemory_offset(64);
        assert_eq!(root.id().payload(), 64);
    }

    #[test]
    fn static_root_uses_its_linked_storage_address() {
        static ROOT: StaticRoot<Pair> = StaticRoot::new();

        assert_eq!(ROOT.id().kind(), crate::PersistentIdKind::TMemory);
        assert_eq!(
            ROOT.id().payload(),
            ROOT.storage.as_ptr() as usize as u32 as u64
        );
    }
}
