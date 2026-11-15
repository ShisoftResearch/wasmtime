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
    BinaryReader, ConstExpr, EntityNamespace, FromReader, Result, SectionLimited, TableType,
};

/// A reader for the table section of a WebAssembly module.
pub type TableSectionReader<'a> = SectionLimited<'a, Table<'a>>;

/// Type information about a table defined in the table section of a WebAssembly
/// module.
#[derive(Clone, Debug)]
pub struct Table<'a> {
    /// The type of this table, including its element type and its limits.
    pub ty: TableType,
    /// The initialization expression for the table.
    pub init: TableInit<'a>,
}

/// Different modes of initializing a table.
#[derive(Clone, Debug)]
pub enum TableInit<'a> {
    /// The table is initialized to all null elements.
    RefNull,
    /// Each element in the table is initialized with the specified constant
    /// expression.
    Expr(ConstExpr<'a>),
}

impl<'a> FromReader<'a> for Table<'a> {
    fn from_reader(reader: &mut BinaryReader<'a>) -> Result<Self> {
        let has_init_expr = if reader.peek()? == 0x40 {
            reader.read_u8()?;
            true
        } else {
            false
        };

        if has_init_expr && reader.read_u8()? != 0x00 {
            bail!(reader.original_position() - 1, "invalid table encoding");
        }

        let ty = reader.read::<TableType>()?;
        let init = if has_init_expr {
            TableInit::Expr(reader.read()?)
        } else {
            TableInit::RefNull
        };
        Ok(Table { ty, init })
    }
}

impl<'a> FromReader<'a> for TableType {
    fn from_reader(reader: &mut BinaryReader<'a>) -> Result<Self> {
        let element_type = reader.read()?;
        let pos = reader.original_position();
        let flags = reader.read_u8()?;
        if (flags & !0b0100_0111) != 0 {
            bail!(pos, "invalid table resizable limits flags");
        }
        let has_max = (flags & 0b001) != 0;
        let shared = (flags & 0b010) != 0;
        let table64 = (flags & 0b100) != 0;
        let namespace = if flags & 0x40 != 0 {
            EntityNamespace::Transactional
        } else {
            EntityNamespace::Ordinary
        };

        Ok(TableType {
            element_type,
            namespace,
            table64,
            initial: if reader.memory64() {
                reader.read_var_u64()?
            } else {
                reader.read_var_u32()?.into()
            },
            maximum: if !has_max {
                None
            } else if reader.memory64() {
                Some(reader.read_var_u64()?)
            } else {
                Some(reader.read_var_u32()?.into())
            },
            shared,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::TableSectionReader;
    use crate::{BinaryReader, RefType};

    #[test]
    fn transactional_table_limit_bit_is_independent_of_reference_type() {
        let bytes = [
            4, 0x70, 0x00, 0x00, 0xf0, 0x7d, 0x01, 0x00, 0x00, 0x70, 0x40, 0x00, 0xf0, 0x7d, 0x01,
            0x41, 0x00, 0x00,
        ];
        let reader = TableSectionReader::new(BinaryReader::new(&bytes, 0)).unwrap();
        let tables = reader
            .into_iter()
            .collect::<crate::Result<alloc::vec::Vec<_>>>()
            .unwrap();

        assert_eq!(tables[0].ty.namespace, crate::EntityNamespace::Ordinary);
        assert_eq!(tables[0].ty.element_type, RefType::FUNCREF);
        assert_eq!(tables[1].ty.namespace, crate::EntityNamespace::Ordinary);
        assert_eq!(
            tables[1].ty.element_type.transaction_permission(),
            crate::TransactionRefPermission::Read
        );
        assert_eq!(
            tables[2].ty.namespace,
            crate::EntityNamespace::Transactional
        );
        assert_eq!(tables[2].ty.element_type, RefType::FUNCREF);
        assert_eq!(
            tables[3].ty.namespace,
            crate::EntityNamespace::Transactional
        );
        assert_eq!(tables[3].ty.maximum, Some(0));
    }

    #[test]
    fn transactional_reference_table_encoding_requires_a_minimum() {
        let complete = [1, 0xf0, 0x7d, 0x00, 0x00, 0x00];
        let reader = TableSectionReader::new(BinaryReader::new(&complete, 0)).unwrap();
        let table = reader.into_iter().next().unwrap().unwrap();
        assert_eq!(table.ty.initial, 0);
        assert_eq!(
            table.ty.element_type.transaction_permission(),
            crate::TransactionRefPermission::None
        );

        let truncated = [1, 0xf0, 0x7d, 0x00, 0x00];
        let reader = TableSectionReader::new(BinaryReader::new(&truncated, 0)).unwrap();
        assert!(reader.into_iter().next().unwrap().is_err());
    }
}
