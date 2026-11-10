use cranelift_bitset::ScalarBitSet;
use object::{Bytes, LittleEndian, U32};

struct StackMapSection<'a> {
    pcs: &'a [U32<LittleEndian>],
    pointers_to_stack_map: &'a [U32<LittleEndian>],
    stack_map_data: &'a [U32<LittleEndian>],
}

impl<'a> StackMapSection<'a> {
    fn parse(section: &'a [u8]) -> Option<StackMapSection<'a>> {
        let mut section = Bytes(section);
        // NB: this matches the encoding written by `append_to` in the
        // `compile::stack_map` module.
        let pc_count = section.read::<U32<LittleEndian>>().ok()?;
        let pc_count = usize::try_from(pc_count.get(LittleEndian)).ok()?;
        let (pcs, section) =
            object::slice_from_bytes::<U32<LittleEndian>>(section.0, pc_count).ok()?;
        let (pointers_to_stack_map, section) =
            object::slice_from_bytes::<U32<LittleEndian>>(section, pc_count).ok()?;
        let stack_map_data = object::slice_from_all_bytes::<U32<LittleEndian>>(section).ok()?;
        Some(StackMapSection {
            pcs,
            pointers_to_stack_map,
            stack_map_data,
        })
    }

    fn lookup(&self, pc: u32) -> Option<StackMap<'a>> {
        let pc_index = self
            .pcs
            .binary_search_by_key(&pc, |v| v.get(LittleEndian))
            .ok()?;
        self.get(pc_index)
    }

    fn into_iter(self) -> impl Iterator<Item = (u32, StackMap<'a>)> + 'a {
        self.pcs
            .iter()
            .enumerate()
            .map(move |(i, pc)| (pc.get(LittleEndian), self.get(i).unwrap()))
    }

    /// Returns the stack map corresponding to the `i`th pc.
    fn get(&self, i: usize) -> Option<StackMap<'a>> {
        let pointer_to_stack_map = self.pointers_to_stack_map[i].get(LittleEndian) as usize;
        let data = self.stack_map_data.get(pointer_to_stack_map..)?;

        let (frame_size, data) = data.split_first()?;
        let (count, data) = data.split_first()?;
        let data = data.get(..count.get(LittleEndian) as usize)?;

        Some(StackMap {
            frame_size: frame_size.get(LittleEndian),
            data,
        })
    }
}

/// A map for determining where live GC references live in a stack frame.
///
/// Note that this is currently primarily documented as cranelift's
/// `binemit::StackMap`, so for detailed documentation about this please read
/// the docs over there.
pub struct StackMap<'a> {
    frame_size: u32,
    data: &'a [U32<LittleEndian>],
}

impl<'a> StackMap<'a> {
    /// Looks up a stack map for `pc` within the `section` provided.
    ///
    /// The `section` should be produced by `StackMapSection` in the
    /// `compile::stack_map` module. The `pc` should be relative to the start
    /// of the `.text` section in the final executable.
    pub fn lookup(pc: u32, section: &'a [u8]) -> Option<StackMap<'a>> {
        StackMapSection::parse(section)?.lookup(pc)
    }

    /// Iterate over the stack maps contained in the given stack map section.
    ///
    /// This function takes a `section` as its first argument which must have
    /// been created with `StackMapSection` builder. This is intended to be the
    /// raw `ELF_WASMTIME_STACK_MAP` section from the compilation artifact.
    ///
    /// The yielded offsets are relative to the start of the text section for
    /// this map's code object.
    pub fn iter(section: &'a [u8]) -> Option<impl Iterator<Item = (u32, StackMap<'a>)> + 'a> {
        Some(StackMapSection::parse(section)?.into_iter())
    }

    /// Returns the byte size of this stack map's frame.
    pub fn frame_size(&self) -> u32 {
        self.frame_size
    }

    /// Given a frame pointer, get the stack pointer.
    ///
    /// # Safety
    ///
    /// The `fp` must be the frame pointer at the code offset that this stack
    /// map is associated with.
    pub unsafe fn sp(&self, fp: *mut usize) -> *mut usize {
        let frame_size = usize::try_from(self.frame_size).unwrap();
        unsafe { fp.byte_sub(frame_size) }
    }

    /// Given the stack pointer, get a reference to each live GC reference in
    /// the stack frame.
    ///
    /// # Safety
    ///
    /// The `sp` must be the stack pointer at the code offset that this stack
    /// map is associated with.
    pub unsafe fn live_gc_refs(&self, sp: *mut usize) -> impl Iterator<Item = *mut u32> + '_ {
        self.offsets().map(move |i| {
            log::trace!("Live GC ref in frame at frame offset {i:#x}");
            let i = usize::try_from(i).unwrap();
            let ptr_to_gc_ref = unsafe { sp.byte_add(i) };

            // Assert that the pointer is inside this stack map's frame.
            assert!({
                let delta = ptr_to_gc_ref as usize - sp as usize;
                let frame_size = usize::try_from(self.frame_size).unwrap();
                delta < frame_size
            });

            ptr_to_gc_ref.cast::<u32>()
        })
    }

    /// Returns the offsets that this stack map registers GC references at.
    pub fn offsets(&self) -> impl Iterator<Item = u32> + '_ {
        // Here `self.data` is a bit set of offsets divided by 4, so iterate
        // over all the bits in `self.data` and multiply their position by 4.
        let bit_positions = self.data.iter().enumerate().flat_map(|(i, word)| {
            ScalarBitSet(word.get(LittleEndian))
                .iter()
                .map(move |bit| (i as u32) * 32 + u32::from(bit))
        });

        bit_positions.map(|pos| pos * 4)
    }
}

/// Locations of live 64-bit transaction roots at a safepoint.
///
/// This only decodes [`crate::obj::ELF_WASMTIME_TRANSACTION_STACK_MAP`]. Its
/// bitmap uses eight-byte slots, independently of the four-byte native GC
/// bitmap decoded by [`StackMap`]. Root values are opaque `u64`s to this layer.
#[cfg(feature = "transaction-address-offset")]
pub struct TransactionStackMap<'a> {
    inner: StackMap<'a>,
}

#[cfg(feature = "transaction-address-offset")]
impl<'a> TransactionStackMap<'a> {
    fn from_inner(inner: StackMap<'a>) -> Option<Self> {
        let map = Self { inner };
        // Validate the whole root, not just its starting byte. Use u64
        // arithmetic so malformed bitmap positions cannot wrap at 4GB.
        if map
            .byte_offsets()
            .any(|offset| offset + 8 > u64::from(map.frame_size()))
        {
            return None;
        }
        Some(map)
    }

    /// Looks up a text-section-relative PC in a transaction stack-map section.
    ///
    /// Returns `None` for an absent map or invalid map encoding, including roots
    /// that do not fit completely within the frame.
    pub fn lookup(pc: u32, section: &'a [u8]) -> Option<Self> {
        Self::from_inner(StackMapSection::parse(section)?.lookup(pc)?)
    }

    /// Iterates over text-section-relative PCs and their transaction maps.
    ///
    /// Returns `None` if the section or any of its maps is invalid. An absent
    /// section (an empty byte slice) also returns `None`.
    pub fn iter(section: &'a [u8]) -> Option<impl Iterator<Item = (u32, Self)> + 'a> {
        let section = StackMapSection::parse(section)?;
        for i in 0..section.pcs.len() {
            Self::from_inner(section.get(i)?)?;
        }
        Some(section.into_iter().map(|(pc, inner)| (pc, Self { inner })))
    }

    /// Returns this frame's size in bytes.
    pub fn frame_size(&self) -> u32 {
        self.inner.frame_size
    }

    /// Computes the stack pointer from this frame's frame pointer.
    ///
    /// # Safety
    ///
    /// `fp` must be the frame pointer at this map's safepoint.
    pub unsafe fn sp(&self, fp: *mut usize) -> *mut usize {
        unsafe { self.inner.sp(fp) }
    }

    /// Returns the byte offsets from SP of the explicitly marked roots.
    pub fn offsets(&self) -> impl Iterator<Item = u32> + '_ {
        // Construction validated that every complete root fits in a u32 frame.
        self.byte_offsets().map(|offset| offset as u32)
    }

    fn byte_offsets(&self) -> impl Iterator<Item = u64> + '_ {
        self.inner.data.iter().enumerate().flat_map(|(i, word)| {
            ScalarBitSet(word.get(LittleEndian))
                .iter()
                .map(move |bit| ((i as u64) * 32 + u64::from(bit)) * 8)
        })
    }

    /// Returns pointers to the live 64-bit transaction roots in this frame.
    ///
    /// # Safety
    ///
    /// `sp` must be the stack pointer at this map's safepoint and refer to a
    /// live frame of at least `frame_size()` bytes. It must be eight-byte
    /// aligned. The caller must ensure exclusive access before writing roots.
    pub unsafe fn live_transaction_refs(
        &self,
        sp: *mut usize,
    ) -> impl Iterator<Item = *mut u64> + '_ {
        assert_eq!(sp.addr() % 8, 0);
        self.offsets().map(move |offset| {
            let offset = usize::try_from(offset).unwrap();
            unsafe { sp.byte_add(offset).cast::<u64>() }
        })
    }
}
