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

use crate::{
    BinaryReader, ConstExpr, EntityNamespace, Error, ExternalKind, FromReader, OperatorsReader,
    OperatorsReaderAllocations, RefType, Result, SectionLimited,
};
use core::ops::Range;

use crate::{SectionLimitedIntoIter, SectionLimitedIntoIterWithOffsets};

/// Represents a core WebAssembly element segment.
#[derive(Clone)]
pub struct Element<'a> {
    /// The namespace occupied by this element segment.
    pub namespace: EntityNamespace,
    /// The kind of the element segment.
    pub kind: ElementKind<'a>,
    /// The initial elements of the element segment.
    pub items: ElementItems<'a>,
    /// The range of the the element segment.
    pub range: Range<u64>,
}

/// The kind of element segment.
#[derive(Clone)]
pub enum ElementKind<'a> {
    /// The element segment is passive.
    Passive,
    /// The element segment is active.
    Active {
        /// The index of the table being initialized.
        table_index: Option<u32>,
        /// The initial expression of the element segment.
        offset_expr: ConstExpr<'a>,
    },
    /// The element segment is declared.
    Declared,
}

/// Represents the items of an element segment.
#[derive(Clone)]
pub enum ElementItems<'a> {
    /// This element contains function indices.
    Functions(FunctionElementItems<'a>),
    /// This element contains constant expressions used to initialize the table.
    Expressions(RefType, SectionLimited<'a, ConstExpr<'a>>),
}

/// A sequence of function indices and the reference namespace used for them.
#[derive(Clone, Debug)]
pub struct FunctionElementItems<'a> {
    reader: SectionLimited<'a, u32>,
    namespace: EntityNamespace,
}

impl<'a> FunctionElementItems<'a> {
    /// Returns the number of function indices in this sequence.
    pub fn count(&self) -> u32 {
        self.reader.count()
    }

    /// Returns the reference namespace selected by the segment encoding.
    pub fn namespace(&self) -> EntityNamespace {
        self.namespace
    }

    /// Returns an iterator that includes each function index's byte offset.
    pub fn into_iter_with_offsets(self) -> SectionLimitedIntoIterWithOffsets<'a, u32> {
        self.reader.into_iter_with_offsets()
    }
}

impl<'a> IntoIterator for FunctionElementItems<'a> {
    type Item = Result<u32>;
    type IntoIter = SectionLimitedIntoIter<'a, u32>;

    fn into_iter(self) -> Self::IntoIter {
        self.reader.into_iter()
    }
}

/// A reader for the element section of a WebAssembly module.
pub type ElementSectionReader<'a> = SectionLimited<'a, Element<'a>>;

impl<'a> FromReader<'a> for Element<'a> {
    fn from_reader(reader: &mut BinaryReader<'a>) -> Result<Self> {
        let elem_start = reader.original_position();
        // The current handling of the flags is largely specified in the `bulk-memory` proposal,
        // which at the time this commend is written has been merged to the main specification
        // draft.
        //
        // Notably, this proposal allows multiple different encodings of the table index 0. `00`
        // and `02 00` are both valid ways to specify the 0-th table. However it also makes
        // another encoding of the 0-th memory `80 00` no longer valid.
        //
        // We, however maintain this support by parsing `flags` as a LEB128 integer. In that case,
        // `80 00` encoding is parsed out as `0` and is therefore assigned a `tableidx` 0, even
        // though the current specification draft does not allow for this.
        //
        // See also https://github.com/WebAssembly/spec/issues/1439
        let flags = reader.read_var_u32()?;
        if (flags & !0b0110_0111) != 0 {
            return Err(Error::new(
                "invalid flags byte in element segment",
                reader.original_position() - 1,
            ));
        }
        let mode = flags & 0b111;
        let namespace = if flags & 0x20 != 0 {
            EntityNamespace::Transactional
        } else {
            EntityNamespace::Ordinary
        };
        let reference_namespace = flags & 0x40 != 0;
        let kind = if mode & 0b001 != 0 {
            if mode & 0b010 != 0 {
                ElementKind::Declared
            } else {
                ElementKind::Passive
            }
        } else {
            let table_index = if mode & 0b010 == 0 {
                None
            } else {
                Some(reader.read_var_u32()?)
            };
            let offset_expr = reader.read()?;
            ElementKind::Active {
                table_index,
                offset_expr,
            }
        };
        let exprs = mode & 0b100 != 0;
        let ty = if mode & 0b011 != 0 {
            if exprs {
                let ty_offset = reader.original_position();
                let ty: RefType = reader.read()?;
                if ty.is_transactional_ref() != reference_namespace {
                    return Err(Error::new(
                        "element reference namespace does not match its type",
                        ty_offset,
                    ));
                }
                Some(ty)
            } else {
                match reader.read()? {
                    ExternalKind::Func => None,
                    _ => {
                        return Err(Error::new(
                            "only the function external type is supported in elem segment",
                            reader.original_position() - 1,
                        ));
                    }
                }
            }
        } else {
            None
        };
        // FIXME(#188) ideally wouldn't have to do skips here
        let data = reader.skip(|reader| {
            let items_count = reader.read_var_u32()?;
            let mut allocs = OperatorsReaderAllocations::default();
            if exprs {
                for _ in 0..items_count {
                    let mut ops = OperatorsReader::new_with_allocs(
                        reader.clone(),
                        core::mem::take(&mut allocs),
                    );
                    ops.skip_const_expr()?;
                    *reader = ops.get_binary_reader();
                    allocs = ops.into_allocations();
                }
            } else {
                for _ in 0..items_count {
                    reader.read_var_u32()?;
                }
            }
            Ok(())
        })?;
        let items = if exprs {
            let ty = if let Some(ty) = ty {
                ty
            } else if reference_namespace {
                RefType::TFUNCREF
            } else {
                RefType::FUNCREF
            };
            ElementItems::Expressions(ty, SectionLimited::new(data)?)
        } else {
            assert!(ty.is_none());
            ElementItems::Functions(FunctionElementItems {
                reader: SectionLimited::new(data)?,
                namespace: if reference_namespace {
                    EntityNamespace::Transactional
                } else {
                    EntityNamespace::Ordinary
                },
            })
        };

        let elem_end = reader.original_position();
        let range = elem_start..elem_end;

        Ok(Element {
            namespace,
            kind,
            items,
            range,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{ElementItems, ElementKind, ElementSectionReader};
    use crate::BinaryReader;

    #[test]
    fn transactional_element_bits_preserve_all_low_modes() {
        let bytes = [
            4, 0x20, 0x41, 0, 0x0b, 0, 0x21, 0x00, 0, 0x22, 0x00, 0x41, 0, 0x0b, 0x00, 0, 0x23,
            0x00, 0,
        ];
        let reader = ElementSectionReader::new(BinaryReader::new(&bytes, 0)).unwrap();
        let elements = reader
            .into_iter()
            .collect::<crate::Result<alloc::vec::Vec<_>>>()
            .unwrap();
        assert!(
            elements
                .iter()
                .all(|element| element.namespace == crate::EntityNamespace::Transactional)
        );
        assert!(matches!(
            elements[0].kind,
            ElementKind::Active {
                table_index: None,
                ..
            }
        ));
        assert!(matches!(elements[1].kind, ElementKind::Passive));
        assert!(matches!(
            elements[2].kind,
            ElementKind::Active {
                table_index: Some(0),
                ..
            }
        ));
        assert!(matches!(elements[3].kind, ElementKind::Declared));
    }

    #[test]
    fn transactional_reference_bit_accepts_function_index_items() {
        for bytes in [
            &[1, 0x40, 0x41, 0, 0x0b, 0][..],
            &[1, 0x41, 0, 0][..],
            &[1, 0x42, 0, 0x41, 0, 0x0b, 0, 0][..],
            &[1, 0x43, 0, 0][..],
        ] {
            let reader = ElementSectionReader::new(BinaryReader::new(bytes, 0)).unwrap();
            let element = reader.into_iter().next().unwrap().unwrap();
            assert!(matches!(element.items, ElementItems::Functions(_)));
        }
    }

    #[test]
    fn transactional_expression_type_does_not_gain_a_permission() {
        let bytes = [1, 0x45, 0xf0, 0x7d, 0, 0];
        let reader = ElementSectionReader::new(BinaryReader::new(&bytes, 0)).unwrap();
        let element = reader.into_iter().next().unwrap().unwrap();
        let ElementItems::Expressions(ty, _) = element.items else {
            panic!("expected expression items");
        };
        assert!(ty.is_transactional_ref());
        assert_eq!(
            ty.transaction_permission(),
            crate::TransactionRefPermission::None
        );
    }

    #[test]
    fn transactional_expression_namespace_rejects_ordinary_explicit_type() {
        let bytes = [1, 0x45, 0x70, 0];
        let reader = ElementSectionReader::new(BinaryReader::new(&bytes, 0)).unwrap();
        let error = match reader.into_iter().next().unwrap() {
            Ok(_) => panic!("transactional reference namespace accepted funcref"),
            Err(error) => error,
        };
        assert_eq!(
            error.message(),
            "element reference namespace does not match its type"
        );
    }

    #[test]
    fn ordinary_expression_namespace_rejects_transactional_explicit_type() {
        let bytes = [1, 0x05, 0xf0, 0x7d, 0, 0];
        let reader = ElementSectionReader::new(BinaryReader::new(&bytes, 0)).unwrap();
        let error = match reader.into_iter().next().unwrap() {
            Ok(_) => panic!("ordinary reference namespace accepted tfuncref"),
            Err(error) => error,
        };
        assert_eq!(
            error.message(),
            "element reference namespace does not match its type"
        );
    }

    #[test]
    fn expression_element_flags_preserve_each_namespace_combination() {
        let mut bytes = vec![16];
        for mode in 4..=7 {
            for namespace_bits in [0, 0x20, 0x40, 0x60] {
                bytes.push(mode | namespace_bits);
                if mode == 4 || mode == 6 {
                    if mode == 6 {
                        bytes.push(0);
                    }
                    bytes.extend([0x41, 0, 0x0b]);
                }
                if mode != 4 {
                    if namespace_bits & 0x40 == 0 {
                        bytes.push(0x70);
                    } else {
                        bytes.extend([0xf0, 0x7d, 0x00]);
                    }
                }
                bytes.push(0);
            }
        }
        let elements = ElementSectionReader::new(BinaryReader::new(&bytes, 0))
            .unwrap()
            .into_iter()
            .collect::<crate::Result<alloc::vec::Vec<_>>>()
            .unwrap();
        for (i, element) in elements.into_iter().enumerate() {
            let namespace_bits = [0, 0x20, 0x40, 0x60][i % 4];
            assert_eq!(
                element.namespace,
                if namespace_bits & 0x20 == 0 {
                    crate::EntityNamespace::Ordinary
                } else {
                    crate::EntityNamespace::Transactional
                }
            );
            let ElementItems::Expressions(ty, _) = element.items else {
                unreachable!()
            };
            assert_eq!(ty.is_transactional_ref(), namespace_bits & 0x40 != 0);
            assert_eq!(
                ty.transaction_permission(),
                crate::TransactionRefPermission::None
            );
        }
    }
}
