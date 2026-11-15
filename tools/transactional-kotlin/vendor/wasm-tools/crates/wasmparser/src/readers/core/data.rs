/* Copyright 2018 Mozilla Foundation
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

use crate::{BinaryReader, ConstExpr, EntityNamespace, Error, FromReader, Result, SectionLimited};
use core::ops::Range;

/// Represents a data segment in a core WebAssembly module.
#[derive(Debug, Clone)]
pub struct Data<'a> {
    /// The namespace occupied by this data segment.
    pub namespace: EntityNamespace,
    /// The kind of data segment.
    pub kind: DataKind<'a>,
    /// The data of the data segment.
    pub data: &'a [u8],
    /// The range of the data segment.
    pub range: Range<u64>,
}

/// The kind of data segment.
#[derive(Debug, Clone)]
pub enum DataKind<'a> {
    /// The data segment is passive.
    Passive,
    /// The data segment is active.
    Active {
        /// The memory index for the data segment.
        memory_index: u32,
        /// The initialization expression for the data segment.
        offset_expr: ConstExpr<'a>,
    },
    /// An active data segment whose memory index was explicitly encoded.
    ///
    /// This is distinct from [`DataKind::Active`] when the memory index is
    /// zero: both forms address the same memory, but have different binary
    /// encodings.
    ActiveWithMemoryIndex {
        /// The memory index for this data segment.
        memory_index: u32,
        /// The initialization expression for the data segment.
        offset_expr: ConstExpr<'a>,
    },
}

/// A reader for the data section of a WebAssembly module.
pub type DataSectionReader<'a> = SectionLimited<'a, Data<'a>>;

impl<'a> FromReader<'a> for Data<'a> {
    fn from_reader(reader: &mut BinaryReader<'a>) -> Result<Self> {
        let segment_start = reader.original_position();

        // The current handling of the flags is largely specified in the `bulk-memory` proposal,
        // which at the time this comment is written has been merged to the main specification
        // draft.
        //
        // Notably, this proposal allows multiple different encodings of the memory index 0. `00`
        // and `02 00` are both valid ways to specify the 0-th memory. However it also makes
        // another encoding of the 0-th memory `80 00` no longer valid.
        //
        // We, however maintain this by parsing `flags` as a LEB128 integer. In that case, `80 00`
        // encoding is parsed out as `0` and is therefore assigned a `memidx` 0, even though the
        // current specification draft does not allow for this.
        //
        // See also https://github.com/WebAssembly/spec/issues/1439
        let flags = reader.read_var_u32()?;
        if flags & !0x43 != 0 {
            return Err(Error::new(
                "invalid flags byte in data segment",
                segment_start,
            ));
        }
        let mode = flags & 0x03;
        let namespace = if flags & 0x40 != 0 {
            EntityNamespace::Transactional
        } else {
            EntityNamespace::Ordinary
        };
        let kind = match mode {
            1 => DataKind::Passive,
            0 | 2 => {
                let memory_index = if mode == 0 { 0 } else { reader.read_var_u32()? };
                let offset_expr = reader.read()?;
                if mode == 0 {
                    DataKind::Active {
                        memory_index,
                        offset_expr,
                    }
                } else {
                    DataKind::ActiveWithMemoryIndex {
                        memory_index,
                        offset_expr,
                    }
                }
            }
            _ => {
                return Err(Error::new(
                    "invalid flags byte in data segment",
                    segment_start,
                ));
            }
        };

        let data = reader.read_reader()?;
        Ok(Data {
            namespace,
            kind,
            data: data.remaining_buffer(),
            range: segment_start..data.range().end,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{DataKind, DataSectionReader};
    use crate::BinaryReader;

    #[test]
    fn transactional_data_bits_preserve_all_modes() {
        let bytes = [
            3, 0x40, 0x41, 0x00, 0x0b, 0, 0x41, 0, 0x42, 0, 0x41, 0x00, 0x0b, 0,
        ];
        let reader = DataSectionReader::new(BinaryReader::new(&bytes, 0)).unwrap();
        let data = reader
            .into_iter()
            .collect::<crate::Result<alloc::vec::Vec<_>>>()
            .unwrap();
        assert!(
            data.iter()
                .all(|segment| segment.namespace == crate::EntityNamespace::Transactional)
        );
        assert!(matches!(
            data[0].kind,
            DataKind::Active {
                memory_index: 0,
                ..
            }
        ));
        assert!(matches!(data[1].kind, DataKind::Passive));
        assert!(matches!(
            data[2].kind,
            DataKind::ActiveWithMemoryIndex {
                memory_index: 0,
                ..
            }
        ));
    }
}
