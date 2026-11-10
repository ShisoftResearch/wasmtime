use crate::obj::ELF_WASMTIME_STACK_MAP;
use crate::prelude::*;
use cranelift_bitset::CompoundBitSet;
use object::write::{Object, StandardSegment};
use object::{LittleEndian, SectionKind, U32};

/// Builder for the `ELF_WASMTIME_STACK_MAP` section in compiled executables.
///
/// This format is parsed by `crate::stack_map`.
///
/// The current layout of the format is:
///
/// ```text
/// ┌─────────────────────┬───── 0x00 (relative, not necessarily aligned)
/// │ count: 4-byte LE    │
/// ├─────────────────────┼───── 0x04
/// │ pc1: 4-byte LE      │
/// │ pc2: 4-byte LE      │
/// │ ...                 │
/// │ pcN: 4-byte LE      │
/// ├─────────────────────┼───── 0x04 + 4 * count
/// │ offset1: 4-byte LE  │
/// │ offset1: 4-byte LE  │
/// │ ...                 │
/// │ offsetN: 4-byte LE  │
/// ├─────────────────────┼───── 0x04 + 8 * count
/// │ data[0]: 4-byte LE  │
/// │ data[1]: 4-byte LE  │
/// │ ...                 │
/// │ data[M]: 4-byte LE  │
/// └─────────────────────┴───── 0x04 + 8 * count + 4 * M
/// ```
///
/// Here `count` is the size of the `pcN` and `offsetN` arrays. The two arrays
/// are the same size and have corresponding entries in one another. When
/// looking up a stack map for a particular program counter:
///
/// * A binary search is performed on the `pcN` array.
/// * The corresponding `offsetM` value is looked up once the `pcM` entry,
///   matching the lookup pc, is found.
/// * The `offsetM` value is used to access `data[offsetM]` which is an array of
///   4-byte entries located after the `offset*` array. This stack map is then
///   encoded as below.
///
/// This encoding scheme is chosen so parsing this data structure effectively
/// isn't required. It's usable at-rest from a compiled artifact in a section of
/// an executable. Notably having offsets into the data array means that a stack
/// map is just a slice into the data array, and the entire data structure can
/// be "parsed" by reading `count` and otherwise just making sure various
/// offsets are in-bounds.
///
/// A stack map located at `data[offsetM]` is encoded as:
///
/// ```text
/// ┌───────────────────────────────────────────────────────┐
/// │ data[offsetM + 0]: frame_size: 4-byte LE              │
/// ├───────────────────────────────────────────────────────┤
/// │ data[offsetM + 1]: count: 4-byte LE                   │
/// ├───────────────────────────────────────────────────────┤
/// │ data[offsetM + 2 + 0]: bitmap: 4-byte LE              │
/// │ data[offsetM + 2 + 1]: bitmap: 4-byte LE              │
/// │ ...                                                   │
/// │ data[offsetM + 2 + count - 1]: bitmap: 4-byte LE      │
/// └───────────────────────────────────────────────────────┘
/// ```
///
/// Here `frame_size` and `count` are always greater than 0. Entries in the bit
/// map represent `stack_slot / 4` so must be multiplied by 4 to get the actual
/// stack offset entry. This is because all stack slots are aligned at 4 bytes
/// so by dividing them all by 4 we're able to compress the bit map that much
/// more.
#[derive(Default)]
pub struct StackMapSection {
    pcs: Vec<U32<LittleEndian>>,
    pointers_to_stack_map: Vec<U32<LittleEndian>>,
    stack_map_data: Vec<U32<LittleEndian>>,
    last_offset: u32,
}

impl StackMapSection {
    /// Appends stack map information for `code_offset` which has the specified
    /// `frame_size` and `frame_offsets` are the active GC references.
    pub fn push(
        &mut self,
        code_offset: u64,
        frame_size: u32,
        frame_offsets: impl ExactSizeIterator<Item = u32>,
    ) {
        self.push_with_slot_size(code_offset, frame_size, frame_offsets, 4);
    }

    fn push_with_slot_size(
        &mut self,
        code_offset: u64,
        frame_size: u32,
        frame_offsets: impl ExactSizeIterator<Item = u32>,
        slot_size: u32,
    ) {
        // NB: for now this only supports <=4GB text sections in object files.
        // Alternative schemes will need to be created for >32-bit offsets to
        // avoid making this section overly large.
        let code_offset = u32::try_from(code_offset).unwrap();

        // Sanity-check to ensure that functions are pushed in-order, otherwise
        // the `pcs` array won't be sorted which is our goal.
        assert!(code_offset >= self.last_offset);
        self.last_offset = code_offset;

        // Skip encoding information for this code offset if there's not
        // actually anything in the stack map.
        if frame_offsets.len() == 0 {
            return;
        }

        // Record parallel entries in `pcs`/`pointers_to_stack_map`.
        self.pcs.push(U32::new(LittleEndian, code_offset));
        self.pointers_to_stack_map.push(U32::new(
            LittleEndian,
            u32::try_from(self.stack_map_data.len()).unwrap(),
        ));

        // The frame data starts with the frame size and is then followed by
        // `offsets` represented as a bit set.
        self.stack_map_data.push(U32::new(LittleEndian, frame_size));

        let mut bits = CompoundBitSet::<u32>::default();
        for offset in frame_offsets {
            assert!(offset % slot_size == 0);
            if slot_size == 8 {
                assert!(
                    offset
                        .checked_add(slot_size)
                        .is_some_and(|end| end <= frame_size)
                );
            }
            bits.insert((offset / slot_size) as usize);
        }
        let count = bits.iter_scalars().count();
        self.stack_map_data
            .push(U32::new(LittleEndian, count as u32));
        for scalar in bits.iter_scalars() {
            self.stack_map_data.push(U32::new(LittleEndian, scalar.0));
        }
    }

    /// Finishes encoding this section into the `Object` provided.
    pub fn append_to(self, obj: &mut Object) {
        self.append_to_named_section(obj, ELF_WASMTIME_STACK_MAP);
    }

    fn append_to_named_section(self, obj: &mut Object, name: &str) {
        // Don't append anything for this section if there weren't any actual
        // stack maps present, no need to waste space!
        if self.pcs.is_empty() {
            return;
        }
        let section = obj.add_section(
            obj.segment_name(StandardSegment::Data).to_vec(),
            name.as_bytes().to_vec(),
            SectionKind::ReadOnlyData,
        );

        // NB: this matches the encoding expected by `lookup` in the
        // `crate::stack_maps` module.
        let amt = u32::try_from(self.pcs.len()).unwrap();
        obj.append_section_data(section, &amt.to_le_bytes(), 1);
        obj.append_section_data(section, object::bytes_of_slice(&self.pcs), 1);
        obj.append_section_data(
            section,
            object::bytes_of_slice(&self.pointers_to_stack_map),
            1,
        );
        obj.append_section_data(section, object::bytes_of_slice(&self.stack_map_data), 1);
    }
}

/// Builder for [`crate::obj::ELF_WASMTIME_TRANSACTION_STACK_MAP`].
///
/// The tables have the layout documented on [`StackMapSection`], but each bit
/// identifies an eight-byte root at `SP + bit * 8`. Only explicitly marked
/// transaction roots belong here; native GC roots remain in `StackMapSection`.
/// Empty maps and sections are omitted. PCs are relative to the text section.
#[cfg(feature = "transaction-address-offset")]
#[derive(Default)]
pub struct TransactionStackMapSection {
    inner: StackMapSection,
}

#[cfg(feature = "transaction-address-offset")]
impl TransactionStackMapSection {
    /// Adds a map in nondecreasing PC order.
    ///
    /// Each byte offset must be eight-byte aligned and the complete eight-byte
    /// root must fit within `frame_size`. Invalid inputs panic.
    pub fn push(
        &mut self,
        code_offset: u64,
        frame_size: u32,
        frame_offsets: impl ExactSizeIterator<Item = u32>,
    ) {
        self.inner
            .push_with_slot_size(code_offset, frame_size, frame_offsets, 8);
    }

    /// Finishes encoding into the independent transaction stack-map section.
    pub fn append_to(self, obj: &mut Object) {
        self.inner
            .append_to_named_section(obj, crate::obj::ELF_WASMTIME_TRANSACTION_STACK_MAP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack_map::StackMap;
    use object::{Object, ObjectSection};

    fn roundtrip(maps: &[(u64, u32, &[u32])]) {
        let mut section = StackMapSection::default();
        for (pc, frame, offsets) in maps {
            println!("append {pc}");
            section.push(*pc, *frame, offsets.iter().copied());
        }
        let mut object = object::write::Object::new(
            object::BinaryFormat::Elf,
            object::Architecture::X86_64,
            object::Endianness::Little,
        );
        section.append_to(&mut object);
        let elf = object.write().unwrap();

        let image = object::File::parse(&elf[..]).unwrap();
        let data = image
            .sections()
            .find(|s| s.name().ok() == Some(ELF_WASMTIME_STACK_MAP))
            .unwrap()
            .data()
            .unwrap();

        for (pc, frame, offsets) in maps {
            println!("lookup {pc}");
            let map = match StackMap::lookup(*pc as u32, data) {
                Some(map) => map,
                None => {
                    assert!(offsets.is_empty());
                    continue;
                }
            };
            assert_eq!(map.frame_size(), *frame);

            let map_offsets = map.offsets().collect::<Vec<_>>();
            assert_eq!(map_offsets, *offsets);
        }

        let mut expected = maps.iter();
        'outer: for (pc, map) in StackMap::iter(data).unwrap() {
            while let Some((expected_pc, expected_frame, expected_offsets)) = expected.next() {
                if expected_offsets.is_empty() {
                    continue;
                }
                assert_eq!(*expected_pc, u64::from(pc));
                assert_eq!(*expected_frame, map.frame_size());
                let offsets = map.offsets().collect::<Vec<_>>();
                assert_eq!(offsets, *expected_offsets);
                continue 'outer;
            }
            panic!("didn't find {pc:#x} in expected list");
        }
        assert!(expected.next().is_none());
    }

    #[test]
    fn roundtrip_many() {
        roundtrip(&[(0, 4, &[0])]);
        roundtrip(&[
            (0, 4, &[0]),
            (4, 200, &[0, 4, 20, 180]),
            (200, 20, &[12]),
            (600, 0, &[]),
            (800, 20, &[0, 4, 8, 12, 16]),
            (1200, 2000, &[1800, 1804, 1808, 1900]),
        ]);
    }

    fn empty_object() -> object::write::Object<'static> {
        object::write::Object::new(
            object::BinaryFormat::Elf,
            object::Architecture::X86_64,
            object::Endianness::Little,
        )
    }

    #[test]
    fn native_encoding_unchanged() {
        let mut section = StackMapSection::default();
        section.push(100, 32, [0, 4, 20, 28].into_iter());
        let mut obj = empty_object();
        section.append_to(&mut obj);
        let elf = obj.write().unwrap();
        let image = object::File::parse(&elf[..]).unwrap();
        let data = image
            .section_by_name(ELF_WASMTIME_STACK_MAP)
            .unwrap()
            .data()
            .unwrap();
        let expected: Vec<u8> = [1u32, 100, 0, 32, 1, 0xa3]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        assert_eq!(data, expected);
    }

    #[test]
    fn empty_native_section_is_omitted() {
        for with_empty_map in [false, true] {
            let mut section = StackMapSection::default();
            if with_empty_map {
                section.push(16, 32, [].into_iter());
            }
            let mut obj = empty_object();
            section.append_to(&mut obj);
            let elf = obj.write().unwrap();
            let image = object::File::parse(&elf[..]).unwrap();
            assert!(image.section_by_name(ELF_WASMTIME_STACK_MAP).is_none());
        }
    }

    #[cfg(feature = "transaction-address-offset")]
    mod transaction {
        use super::*;
        use crate::{TransactionStackMap, obj::ELF_WASMTIME_TRANSACTION_STACK_MAP};

        #[test]
        fn independent_sections_roundtrip() {
            let mut native = StackMapSection::default();
            let mut transaction = TransactionStackMapSection::default();
            native.push(16, 272, [4, 12].into_iter());
            transaction.push(16, 272, [0, 16, 256, 264].into_iter());
            // A safepoint may have roots in only one channel.
            native.push(32, 16, [4].into_iter());
            transaction.push(32, 16, [].into_iter());
            native.push(48, 16, [].into_iter());
            transaction.push(48, 16, [8].into_iter());
            let mut obj = empty_object();
            native.append_to(&mut obj);
            transaction.append_to(&mut obj);
            let elf = obj.write().unwrap();
            let image = object::File::parse(&elf[..]).unwrap();
            let native = image
                .section_by_name(ELF_WASMTIME_STACK_MAP)
                .unwrap()
                .data()
                .unwrap();
            let transaction = image
                .section_by_name(ELF_WASMTIME_TRANSACTION_STACK_MAP)
                .unwrap()
                .data()
                .unwrap();

            let map = StackMap::lookup(16, native).unwrap();
            assert_eq!(map.offsets().collect::<Vec<_>>(), [4, 12]);
            let map = TransactionStackMap::lookup(16, transaction).unwrap();
            assert_eq!(map.frame_size(), 272);
            assert_eq!(map.offsets().collect::<Vec<_>>(), [0, 16, 256, 264]);
            assert!(TransactionStackMap::lookup(32, transaction).is_none());
            assert!(StackMap::lookup(48, native).is_none());
            assert!(TransactionStackMap::lookup(17, transaction).is_none());
            let maps = TransactionStackMap::iter(transaction)
                .unwrap()
                .map(|(pc, map)| (pc, map.frame_size(), map.offsets().collect::<Vec<_>>()))
                .collect::<Vec<_>>();
            assert_eq!(maps, [(16, 272, vec![0, 16, 256, 264]), (48, 16, vec![8])]);

            let mut frame = [0u64; 34];
            frame[0] = 0x1234_5678_9abc_def0;
            let sp = frame.as_mut_ptr().cast::<usize>();
            // SAFETY: this aligned allocation is a live frame of 272 bytes.
            let roots = unsafe { map.live_transaction_refs(sp).collect::<Vec<_>>() };
            assert_eq!(roots.len(), 4);
            for (root, index) in roots.iter().zip([0, 2, 32, 33]) {
                assert_eq!(*root, frame.as_mut_ptr().wrapping_add(index));
            }
            // SAFETY: the first root points into the live frame above.
            assert_eq!(unsafe { *roots[0] }, 0x1234_5678_9abc_def0);
            let fp = sp.wrapping_byte_add(272);
            // SAFETY: fp is the frame pointer corresponding to this map.
            assert_eq!(unsafe { map.sp(fp) }, sp);
        }

        #[test]
        fn empty_sections() {
            for with_empty_map in [false, true] {
                let mut section = TransactionStackMapSection::default();
                if with_empty_map {
                    section.push(16, 32, [].into_iter());
                }
                let mut obj = empty_object();
                section.append_to(&mut obj);
                let elf = obj.write().unwrap();
                let image = object::File::parse(&elf[..]).unwrap();
                assert!(
                    image
                        .section_by_name(ELF_WASMTIME_TRANSACTION_STACK_MAP)
                        .is_none()
                );
            }
            assert!(TransactionStackMap::lookup(0, &[]).is_none());
            assert!(TransactionStackMap::iter(&[]).is_none());
            let zero_count = 0u32.to_le_bytes();
            assert_eq!(TransactionStackMap::iter(&zero_count).unwrap().count(), 0);
        }

        #[test]
        fn rejects_invalid_root_locations() {
            for (frame_size, offset) in [(16, 4), (12, 8), (8, 8), (0, 0), (u32::MAX, u32::MAX - 7)]
            {
                assert!(
                    std::panic::catch_unwind(|| {
                        TransactionStackMapSection::default().push(
                            16,
                            frame_size,
                            [offset].into_iter(),
                        );
                    })
                    .is_err()
                );
            }
        }

        #[test]
        fn decoder_rejects_invalid_maps() {
            // An eight-byte root at offset 8 cannot fit in a 12-byte frame.
            // Also exercise invalid data pointers and truncated bitmaps.
            for words in [
                [1u32, 16, 0, 12, 1, 2],
                [1, 16, 100, 16, 1, 1],
                [1, 16, 0, 16, 2, 1],
            ] {
                let data: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
                assert!(TransactionStackMap::lookup(16, &data).is_none());
                assert!(TransactionStackMap::iter(&data).is_none());
            }
        }
    }
}
