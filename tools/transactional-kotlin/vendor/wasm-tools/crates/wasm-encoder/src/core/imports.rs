use crate::{
    CORE_FUNCTION_EXACT_SORT, CORE_FUNCTION_SORT, CORE_GLOBAL_SORT, CORE_MEMORY_SORT,
    CORE_TABLE_SORT, CORE_TAG_SORT, Encode, GlobalType, MemoryType, Section, SectionId, TableType,
    TagType, encode_section,
};
use alloc::borrow::Cow;
use alloc::vec::Vec;

/// The type of an entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityType {
    /// A function type.
    ///
    /// The value is an index into the types section.
    Function(u32),
    /// A table type.
    Table(TableType),
    /// A transactional table type.
    TTable(TableType),
    /// A memory type.
    Memory(MemoryType),
    /// A transactional memory type.
    TMemory(MemoryType),
    /// A global type.
    Global(GlobalType),
    /// A transactional global type.
    TGlobal(GlobalType),
    /// A tag type.
    ///
    /// This variant is used with the exception handling proposal.
    Tag(TagType),
    /// A function exact type.
    ///
    /// The value is an index into the types section.
    FunctionExact(u32),
}

impl Encode for EntityType {
    fn encode(&self, sink: &mut Vec<u8>) {
        match self {
            Self::Function(f) => {
                sink.push(CORE_FUNCTION_SORT);
                f.encode(sink);
            }
            Self::FunctionExact(f) => {
                sink.push(CORE_FUNCTION_EXACT_SORT);
                f.encode(sink);
            }
            Self::Table(t) => {
                sink.push(match t.namespace {
                    crate::EntityNamespace::Ordinary => CORE_TABLE_SORT,
                    crate::EntityNamespace::Transactional => 0x41,
                });
                t.encode(sink);
            }
            Self::TTable(t) => {
                sink.push(0x41);
                let mut t = *t;
                t.namespace = crate::EntityNamespace::Transactional;
                t.encode(sink);
            }
            Self::Memory(t) => {
                sink.push(match t.namespace {
                    crate::EntityNamespace::Ordinary => CORE_MEMORY_SORT,
                    crate::EntityNamespace::Transactional => 0x42,
                });
                t.encode(sink);
            }
            Self::TMemory(t) => {
                sink.push(0x42);
                let mut t = *t;
                t.namespace = crate::EntityNamespace::Transactional;
                t.encode(sink);
            }
            Self::Global(t) => {
                sink.push(match t.namespace {
                    crate::EntityNamespace::Ordinary => CORE_GLOBAL_SORT,
                    crate::EntityNamespace::Transactional => {
                        if t.persistent {
                            0x53
                        } else {
                            0x43
                        }
                    }
                });
                t.encode(sink);
            }
            Self::TGlobal(t) => {
                sink.push(if t.persistent { 0x53 } else { 0x43 });
                let mut t = *t;
                t.namespace = crate::EntityNamespace::Transactional;
                t.encode(sink);
            }
            Self::Tag(t) => {
                sink.push(CORE_TAG_SORT);
                t.encode(sink);
            }
        }
    }
}

impl From<TableType> for EntityType {
    fn from(t: TableType) -> Self {
        match t.namespace {
            crate::EntityNamespace::Ordinary => Self::Table(t),
            crate::EntityNamespace::Transactional => Self::TTable(t),
        }
    }
}

impl From<MemoryType> for EntityType {
    fn from(t: MemoryType) -> Self {
        match t.namespace {
            crate::EntityNamespace::Ordinary => Self::Memory(t),
            crate::EntityNamespace::Transactional => Self::TMemory(t),
        }
    }
}

impl From<GlobalType> for EntityType {
    fn from(t: GlobalType) -> Self {
        match t.namespace {
            crate::EntityNamespace::Ordinary => Self::Global(t),
            crate::EntityNamespace::Transactional => Self::TGlobal(t),
        }
    }
}

impl From<TagType> for EntityType {
    fn from(t: TagType) -> Self {
        Self::Tag(t)
    }
}

/// An import item to be used with [`Imports::Single`].
#[derive(Clone, Debug)]
pub struct Import<'a> {
    /// The import's module name.
    pub module: &'a str,
    /// The import's item name.
    pub name: &'a str,
    /// The import's time.
    pub ty: EntityType,
}

/// An import item to be used with [`Imports::Compact1`].
#[derive(Clone, Debug)]
pub struct ImportCompact<'a> {
    /// The import's item name.
    pub name: &'a str,
    /// The import's type.
    pub ty: EntityType,
}

/// A single entry in the import section of a WebAssembly module, possibly containing multiple imports.
#[derive(Clone, Debug)]
pub enum Imports<'a> {
    /// A single import item.
    Single(Import<'a>),
    /// A group of imports with a common module name.
    Compact1 {
        /// The common module name.
        module: &'a str,
        /// The individual import items (name/type).
        items: Cow<'a, [ImportCompact<'a>]>,
    },
    /// A group of imports with a common module name and type.
    Compact2 {
        /// The common module name.
        module: &'a str,
        /// The common import type.
        ty: EntityType,
        /// The individual import item names.
        names: Cow<'a, [&'a str]>,
    },
}

/// An encoder for the import section of WebAssembly modules.
///
/// # Example
///
/// ```rust
/// use wasm_encoder::{EntityNamespace, MemoryType, Module, ImportSection};
///
/// let mut imports = ImportSection::new();
/// imports.import(
///     "env",
///     "memory",
///     MemoryType {
///         namespace: EntityNamespace::Ordinary,
///         minimum: 1,
///         maximum: None,
///         memory64: false,
///         shared: false,
///         page_size_log2: None,
///     }
/// );
///
/// let mut module = Module::new();
/// module.section(&imports);
///
/// let bytes = module.finish();
/// ```
#[derive(Clone, Debug, Default)]
pub struct ImportSection {
    bytes: Vec<u8>,
    num_added: u32,
}

impl ImportSection {
    /// Create a new import section encoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// The number of imports in the section.
    pub fn len(&self) -> u32 {
        self.num_added
    }

    /// Determines if the section is empty.
    pub fn is_empty(&self) -> bool {
        self.num_added == 0
    }

    /// Define imports in the import section.
    pub fn imports<'a>(&mut self, imports: Imports<'a>) -> &mut Self {
        match imports {
            Imports::Single(import) => {
                import.module.encode(&mut self.bytes);
                import.name.encode(&mut self.bytes);
                import.ty.encode(&mut self.bytes);
            }
            Imports::Compact1 { module, items } => {
                module.encode(&mut self.bytes);
                self.bytes.push(0x00); // empty name
                self.bytes.push(0x7F);
                items.len().encode(&mut self.bytes);
                for item in items.iter() {
                    item.name.encode(&mut self.bytes);
                    item.ty.encode(&mut self.bytes);
                }
            }
            Imports::Compact2 { module, ty, names } => {
                module.encode(&mut self.bytes);
                self.bytes.push(0x00); // empty name
                self.bytes.push(0x7E);
                ty.encode(&mut self.bytes);
                names.len().encode(&mut self.bytes);
                for item in names.iter() {
                    item.encode(&mut self.bytes);
                }
            }
        }
        self.num_added += 1;
        self
    }

    /// Define an import in the import section.
    pub fn import(&mut self, module: &str, name: &str, ty: impl Into<EntityType>) -> &mut Self {
        self.imports(Imports::Single(Import {
            module,
            name,
            ty: ty.into(),
        }))
    }
}

impl Encode for ImportSection {
    fn encode(&self, sink: &mut Vec<u8>) {
        encode_section(sink, self.num_added, &self.bytes);
    }
}

impl Section for ImportSection {
    fn id(&self) -> u8 {
        SectionId::Import.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EntityNamespace, RefType};

    #[test]
    fn transactional_import_kinds_encode_distinct_bytes() {
        let table = TableType {
            element_type: RefType::FUNCREF,
            namespace: EntityNamespace::Transactional,
            table64: false,
            minimum: 0,
            maximum: None,
            shared: false,
        };
        let mut bytes = Vec::new();
        EntityType::TTable(table).encode(&mut bytes);
        assert_eq!(bytes, [0x41, 0x70, 0x40, 0]);
        let mut reader = wasmparser::BinaryReader::new(&bytes, 0);
        assert!(matches!(
            reader.read::<wasmparser::TypeRef>().unwrap(),
            wasmparser::TypeRef::TTable(_)
        ));
    }

    #[test]
    fn transactional_type_conversions_choose_transactional_kinds() {
        let memory = MemoryType {
            namespace: EntityNamespace::Transactional,
            minimum: 0,
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        };
        let global = GlobalType {
            namespace: EntityNamespace::Transactional,
            val_type: crate::ValType::I32,
            mutable: false,
            shared: false,
            persistent: false,
        };
        let mut bytes = Vec::new();
        EntityType::from(memory).encode(&mut bytes);
        assert_eq!(bytes, [0x42, 0x40, 0]);
        let mut reader = wasmparser::BinaryReader::new(&bytes, 0);
        assert!(matches!(
            reader.read::<wasmparser::TypeRef>().unwrap(),
            wasmparser::TypeRef::TMemory(_)
        ));

        bytes.clear();
        EntityType::from(global).encode(&mut bytes);
        assert_eq!(bytes, [0x43, 0x7f, 0x40]);
        let mut reader = wasmparser::BinaryReader::new(&bytes, 0);
        assert!(matches!(
            reader.read::<wasmparser::TypeRef>().unwrap(),
            wasmparser::TypeRef::TGlobal(_)
        ));
    }
}
