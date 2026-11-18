#![allow(dead_code)]

//! The 64-bit transactional direct-reference codec. Native WasmGC is separate.
//!
//! Persistent offsets are relative to an explicitly admitted storage image;
//! these words are not portable between Stores/backings by themselves.
//! Bits 63..51 hold a 13-bit generation; bits 50..2 hold the byte offset;
//! bits 1..0 are 10. Four-byte alignment preserves unpadded native records.

use crate::prelude::*;

pub(crate) const MAX_DIRECT_GENERATION: u32 = (1 << 13) - 1;
pub(crate) const MAX_DIRECT_FILE_OFFSET: u64 = (1 << 51) - 4;
/// Durable direct record format discriminator, including scalar-only records.
pub(crate) const DIRECT_OBJECT_RECORD_FLAG: u16 = 0x8000;
const OFFSET_MASK: u64 = (1 << 51) - 4;
const VOLATILE_TAG: u64 = 1 << 63;
const EXTERN_TAG: u64 = 1 << 62;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct PersistentDirectRef {
    file_offset: u64,
    generation: u32,
}

impl PersistentDirectRef {
    pub(crate) fn new(file_offset: u64, generation: u32) -> Result<Self> {
        ensure!(
            file_offset <= MAX_DIRECT_FILE_OFFSET && file_offset & 3 == 0,
            "direct persistent offset must be 4-byte aligned and fit 51 bits"
        );
        ensure!(
            generation <= MAX_DIRECT_GENERATION,
            "direct generation exceeds 13 bits"
        );
        Ok(Self {
            file_offset,
            generation,
        })
    }

    pub(crate) fn file_offset(self) -> u64 {
        self.file_offset
    }
    pub(crate) fn generation(self) -> u32 {
        self.generation
    }
    pub(crate) fn as_raw(self) -> u64 {
        (u64::from(self.generation) << 51) | self.file_offset | 2
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DirectRef {
    Null,
    Persistent(PersistentDirectRef),
    Volatile(u32),
    Extern(u32),
    I31(i32),
}

impl DirectRef {
    pub(crate) fn decode(raw: u64) -> Result<Self> {
        // Persistent generations use BOTH high tag bits. Classify low bits
        // first or generations >=2048/4096 become extern/volatile handles.
        match raw & 3 {
            2 => Ok(Self::Persistent(PersistentDirectRef::new(
                raw & OFFSET_MASK,
                (raw >> 51) as u32,
            )?)),
            1 | 3 => {
                ensure!(raw <= u64::from(u32::MAX), "noncanonical direct i31");
                Ok(Self::I31((raw as u32 as i32) >> 1))
            }
            0 if raw == 0 => Ok(Self::Null),
            0 => {
                let tag = raw & (VOLATILE_TAG | EXTERN_TAG);
                ensure!(
                    tag == VOLATILE_TAG || tag == EXTERN_TAG,
                    "invalid direct handle tag"
                );
                let handle = (raw & !(VOLATILE_TAG | EXTERN_TAG)) >> 2;
                let handle = u32::try_from(handle).context("direct handle exceeds u32")?;
                ensure!(handle != 0, "direct handle cannot be zero");
                Ok(if tag == VOLATILE_TAG {
                    Self::Volatile(handle)
                } else {
                    Self::Extern(handle)
                })
            }
            _ => unreachable!(),
        }
    }

    pub(crate) fn as_raw(self) -> Result<u64> {
        Ok(match self {
            Self::Null => 0,
            Self::Persistent(reference) => reference.as_raw(),
            Self::Volatile(handle) | Self::Extern(handle) => {
                ensure!(handle != 0, "direct handle cannot be zero");
                (if matches!(self, Self::Volatile(_)) {
                    VOLATILE_TAG
                } else {
                    EXTERN_TAG
                }) | (u64::from(handle) << 2)
            }
            Self::I31(value) => {
                ensure!(
                    (-0x4000_0000..=0x3fff_ffff).contains(&value),
                    "direct i31 out of range"
                );
                u64::from(((value as u32) << 1) | 1)
            }
        })
    }

    /// Volatile and native bridge references must never enter a durable graph.
    pub(crate) fn decode_durable(raw: u64) -> Result<Self> {
        let reference = Self::decode(raw)?;
        ensure!(
            matches!(reference, Self::Null | Self::Persistent(_) | Self::I31(_)),
            "process-local direct reference in persistent record"
        );
        Ok(reference)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistent_generation_high_bits_are_not_handle_tags() {
        for generation in [0, 1, 2048, 4096, MAX_DIRECT_GENERATION] {
            for offset in [0, 4, 8, MAX_DIRECT_FILE_OFFSET] {
                let pointer = PersistentDirectRef::new(offset, generation).unwrap();
                assert_eq!(
                    DirectRef::decode(pointer.as_raw()).unwrap(),
                    DirectRef::Persistent(pointer)
                );
                assert_eq!(pointer.as_raw() & 3, 2);
                assert_eq!(pointer.as_raw(), (u64::from(generation) << 51) | offset | 2);
            }
        }
        assert_eq!(
            PersistentDirectRef::new(4, 4096).unwrap().as_raw(),
            VOLATILE_TAG | 6
        );
        assert_eq!(
            PersistentDirectRef::new(4, 8191).unwrap().as_raw() & (VOLATILE_TAG | EXTERN_TAG),
            VOLATILE_TAG | EXTERN_TAG
        );
    }

    #[test]
    fn canonical_words_round_trip_and_reject_truncation() {
        for reference in [
            DirectRef::Null,
            DirectRef::Volatile(u32::MAX),
            DirectRef::Extern(7),
            DirectRef::I31(-0x4000_0000),
            DirectRef::I31(-1),
            DirectRef::I31(0),
            DirectRef::I31(0x3fff_ffff),
        ] {
            assert_eq!(
                DirectRef::decode(reference.as_raw().unwrap()).unwrap(),
                reference
            );
        }
        for raw in [
            4,
            VOLATILE_TAG,
            EXTERN_TAG,
            VOLATILE_TAG | EXTERN_TAG | 4,
            VOLATILE_TAG | (1 << 34),
            (1 << 32) | 1,
        ] {
            assert!(DirectRef::decode(raw).is_err(), "accepted {raw:#x}");
        }
        for offset in [1, 2, 3, 5, 6, 7] {
            assert!(PersistentDirectRef::new(offset, 0).is_err());
        }
        assert!(PersistentDirectRef::new(1 << 51, 0).is_err());
        assert!(PersistentDirectRef::new(8, MAX_DIRECT_GENERATION + 1).is_err());
        assert!(DirectRef::decode_durable(DirectRef::Volatile(7).as_raw().unwrap()).is_err());
        assert!(DirectRef::decode_durable(DirectRef::Extern(7).as_raw().unwrap()).is_err());
    }
}
