use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as StdError;
use std::fmt;
use wasm_encoder::reencode::{Error as ReencodeError, Reencode};
use wasm_encoder::{
    CodeSection, ConstExpr, Function, GlobalType as EncoderGlobalType, HeapType as EncoderHeapType,
    ImportSection, Instruction, Module, RawSection, RefType as EncoderRefType,
    TransactionRefPermission as EncoderTransactionRefPermission, ValType as EncoderValType,
};
use wasmparser::{
    AbstractHeapType, BinaryReader, BlockType, CodeSectionReader, CompositeInnerType, DataKind,
    ExternalKind, HeapType, KnownCustom, Name, Operator, Parser, Payload, StorageType, TypeRef,
    ValType as ParserValType, Validator,
};

use super::metadata::{
    KotlinCopyableType, KotlinField, KotlinFieldKind, KotlinGcWasmCapture, KotlinPersistentKind,
    KotlinPersistentType, KotlinSidecar, validate_kotlin_sidecar,
};

const OBSOLETE_TRANSACTION_OBJECTS_CUSTOM_SECTION: &str = "shisoft.transaction.objects";
const KOTLIN_ROOT_GET_IMPORT_MODULE: &str = "twasm.root.get";
const KOTLIN_ROOT_SET_IMPORT_MODULE: &str = "twasm.root.set";
const KOTLIN_RUNTIME_STRUCT_FIELDS: &[&str] = &["vtable", "itable", "rtti", "_hashCode"];
const KOTLIN_INLINE_ROOT_MARKER: &str = "twasm root marker was not lowered:";
const KOTLIN_INLINE_SET_ROOT_MARKER: &str = "twasm setRoot marker was not lowered:";
const KOTLIN_TRANSACTION_IMPORT_MODULE: &str = "twasm.transaction";

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransactionMarker {
    Begin,
    End,
    EndResult,
    Abort,
    /// The code of the last failed transaction block in this function.
    AbortCode,
}

fn transaction_markers(input: &[u8]) -> Result<BTreeMap<u32, TransactionMarker>> {
    let signatures = function_signatures_by_index(input)?;
    let mut markers = BTreeMap::new();
    let mut function_index = 0u32;
    for payload in Parser::new(0).parse_all(input) {
        if let Payload::ImportSection(section) = payload? {
            for import in section.into_imports() {
                let import = import?;
                if matches!(import.ty, TypeRef::Func(_) | TypeRef::FuncExact(_)) {
                    if import.module == KOTLIN_TRANSACTION_IMPORT_MODULE {
                        let marker = match import.name {
                            "begin" => TransactionMarker::Begin,
                            "end" => TransactionMarker::End,
                            "end_result" => TransactionMarker::EndResult,
                            "abort" => TransactionMarker::Abort,
                            "abort_code" => TransactionMarker::AbortCode,
                            name => bail!("unknown Kotlin transaction marker {name}"),
                        };
                        let signature = signatures
                            .get(&function_index)
                            .context("missing transaction marker signature")?;
                        let params = if marker == TransactionMarker::Abort {
                            &[ParserValType::I32][..]
                        } else {
                            &[][..]
                        };
                        let results = if matches!(
                            marker,
                            TransactionMarker::EndResult | TransactionMarker::AbortCode
                        ) {
                            &[ParserValType::I32][..]
                        } else {
                            &[][..]
                        };
                        ensure!(
                            signature.params == params && signature.results == results,
                            "invalid Kotlin transaction marker signature for {}",
                            import.name
                        );
                        markers.insert(function_index, marker);
                    }
                    function_index += 1;
                } else {
                    ensure!(
                        import.module != KOTLIN_TRANSACTION_IMPORT_MODULE,
                        "Kotlin transaction markers must be functions"
                    );
                }
            }
        }
    }
    Ok(markers)
}

fn inline_transaction_functions(
    input: &[u8],
    markers: &BTreeMap<u32, TransactionMarker>,
    imported: u32,
) -> Result<BTreeSet<u32>> {
    let mut functions = BTreeSet::new();
    let mut function_index = imported;
    for payload in Parser::new(0).parse_all(input) {
        if let Payload::CodeSectionEntry(body) = payload? {
            let mut reader = body.get_operators_reader()?;
            while !reader.eof() {
                if let Operator::Call {
                    function_index: called,
                } = reader.read()?
                {
                    if markers.get(&called) == Some(&TransactionMarker::Begin) {
                        functions.insert(function_index);
                    }
                }
            }
            function_index += 1;
        }
    }
    Ok(functions)
}

/// `(struct, field, sign extension)` of every field read outside the
/// transaction blocks of functions that hold them.
fn fields_read_between_transaction_blocks(
    input: &[u8],
    imported_function_count: u32,
    markers: &BTreeMap<u32, TransactionMarker>,
    inline_transaction_functions: &BTreeSet<u32>,
) -> Result<BTreeSet<(u32, u32, Option<bool>)>> {
    let mut reads = BTreeSet::new();
    let mut function_index = imported_function_count;
    for payload in Parser::new(0).parse_all(input) {
        let Payload::CodeSectionEntry(body) = payload? else {
            continue;
        };
        let this = function_index;
        function_index += 1;
        if !inline_transaction_functions.contains(&this) {
            continue;
        }
        let mut depth = 0u32;
        for op in body.get_operators_reader()? {
            match op? {
                Operator::Call { function_index } => match markers.get(&function_index) {
                    Some(TransactionMarker::Begin) => depth += 1,
                    Some(TransactionMarker::End | TransactionMarker::EndResult) => {
                        depth = depth.saturating_sub(1)
                    }
                    _ => {}
                },
                Operator::StructGet {
                    struct_type_index,
                    field_index,
                } if depth == 0 => {
                    reads.insert((struct_type_index, field_index, None));
                }
                Operator::StructGetS {
                    struct_type_index,
                    field_index,
                } if depth == 0 => {
                    reads.insert((struct_type_index, field_index, Some(true)));
                }
                Operator::StructGetU {
                    struct_type_index,
                    field_index,
                } if depth == 0 => {
                    reads.insert((struct_type_index, field_index, Some(false)));
                }
                _ => {}
            }
        }
    }
    Ok(reads)
}

fn transaction_abort_forwarders(
    input: &[u8],
    markers: &BTreeMap<u32, TransactionMarker>,
    imported: u32,
) -> Result<BTreeSet<u32>> {
    let signatures = function_signatures_by_index(input)?;
    let mut functions = BTreeSet::new();
    let mut function_index = imported;
    for payload in Parser::new(0).parse_all(input) {
        if let Payload::CodeSectionEntry(body) = payload? {
            let mut operators = body
                .get_operators_reader()?
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;
            operators.retain(|op| !matches!(op, Operator::Nop | Operator::Return));
            if let [
                Operator::LocalGet { local_index: 0 },
                Operator::Call {
                    function_index: called,
                },
                Operator::End,
            ] = operators.as_slice()
                && markers.get(called) == Some(&TransactionMarker::Abort)
                && signatures.get(&function_index).is_some_and(|signature| {
                    signature.params == [ParserValType::I32] && signature.results.is_empty()
                })
            {
                functions.insert(function_index);
            }
            function_index += 1;
        }
    }
    Ok(functions)
}

#[derive(Debug, Default, Serialize)]
pub struct KotlinRewriteReport {
    pub transaction_functions: Vec<String>,
    pub persistent_types: usize,
    pub roots: usize,
    pub rewritten_tfuncs: usize,
    pub rewritten_object_ops: usize,
}

#[derive(Default)]
struct PersistentTypeIndices {
    structs: BTreeSet<u32>,
    arrays: BTreeSet<u32>,
}

#[derive(Default)]
struct GcTypeInfo {
    persistent: PersistentTypeIndices,
    explicit_persistent: PersistentTypeIndices,
    copyable: PersistentTypeIndices,
    module_type_indices: BTreeMap<String, u32>,
    copyable_type_indices: BTreeMap<String, u32>,
    denied_type_indices: BTreeSet<u32>,
    sidecar_type_indices: BTreeMap<String, u32>,
    struct_field_counts: BTreeMap<u32, usize>,
    struct_field_names: BTreeMap<(u32, String), BTreeSet<u32>>,
    struct_field_storage: BTreeMap<(u32, u32), StorageType>,
    array_element_storage: BTreeMap<u32, StorageType>,
    struct_fields: BTreeMap<(u32, u32), ParserValType>,
    array_elements: BTreeMap<u32, ParserValType>,
    globals: BTreeMap<u32, ParserValType>,
    function_types: BTreeMap<u32, FunctionSignature>,
    explicit_persistent_struct_fields: BTreeMap<(u32, u32), KotlinField>,
    explicit_persistent_array_elements: BTreeMap<u32, KotlinField>,
    copyable_struct_fields: BTreeMap<(u32, u32), KotlinField>,
    copyable_array_elements: BTreeMap<u32, KotlinField>,
}

impl GcTypeInfo {
    fn is_transaction_struct(&self, index: u32) -> bool {
        self.persistent.structs.contains(&index) || self.copyable.structs.contains(&index)
    }

    fn is_transaction_array(&self, index: u32) -> bool {
        self.persistent.arrays.contains(&index) || self.copyable.arrays.contains(&index)
    }
}

#[derive(Default)]
struct RequiredTemps {
    needs_i32: bool,
    values: BTreeSet<ParserValType>,
    bulk_arrays: BTreeSet<u32>,
}

#[derive(Default)]
struct TempLocals {
    i32: Option<u32>,
    values: BTreeMap<ParserValType, u32>,
    bulk_indices: Option<[u32; 3]>,
    bulk_arrays: BTreeMap<u32, [u32; 2]>,
}

#[derive(Clone)]
struct RootGlobal {
    persistent: bool,
    name: String,
    type_index: u32,
    global_index: u32,
}

struct RootLowering {
    globals: Vec<RootGlobal>,
    unit_getter_func: Option<u32>,
    get_imports: BTreeMap<u32, RootGlobal>,
    set_imports: BTreeMap<u32, RootGlobal>,
    property_getters: BTreeMap<u32, RootGlobal>,
    property_setters: BTreeMap<u32, RootGlobal>,
    initialized_imports: BTreeMap<u32, RootGlobal>,
}

#[derive(Clone)]
struct FunctionSignature {
    params: Vec<ParserValType>,
    results: Vec<ParserValType>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RefProvenance {
    NonRef,
    NullRef,
    OrdinaryRef,
    PersistentRef,
    TxnRefAllowed,
    TxnLocalCopyable,
    UnknownRef,
}

impl RefProvenance {
    fn can_enter_persistent_value(self) -> bool {
        matches!(
            self,
            Self::NullRef | Self::PersistentRef | Self::TxnRefAllowed | Self::TxnLocalCopyable
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StackValue {
    type_index: Option<u32>,
    provenance: RefProvenance,
    param_source: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProvenanceControlKind {
    Block,
    Loop,
    If,
}

struct ProvenanceControlFrame {
    kind: ProvenanceControlKind,
    entry_locals: Vec<StackValue>,
    then_locals: Option<Vec<StackValue>>,
    entry_stack: Vec<StackValue>,
    result_type: Option<ParserValType>,
    then_result: Option<StackValue>,
    unreachable: bool,
}

enum BoundaryValidation<'a> {
    Enforce,
    Infer {
        required_params: &'a mut BTreeSet<u32>,
    },
}

impl StackValue {
    fn non_ref() -> Self {
        Self {
            type_index: None,
            provenance: RefProvenance::NonRef,
            param_source: None,
        }
    }

    fn ref_value(type_index: Option<u32>, provenance: RefProvenance) -> Self {
        Self {
            type_index,
            provenance,
            param_source: None,
        }
    }

    fn with_param_source(mut self, param_index: u32) -> Self {
        if self.provenance != RefProvenance::NonRef {
            self.param_source = Some(param_index);
        }
        self
    }
}

struct KotlinIndexRemapper {
    function_index_map: Vec<Option<u32>>,
    transaction_type_indices: BTreeMap<u32, u32>,
    transaction_function_indices: BTreeSet<u32>,
    persistent_type_indices: BTreeSet<u32>,
    next_type_index: u32,
    all_gc_transactional: bool,
    ordinary_function_type_indices: BTreeMap<u32, u32>,
    transactional_data_indices: BTreeMap<u32, u32>,
    boxed_scalar_accessors: BTreeMap<(u32, u32, Option<bool>), BoxedScalarAccessor>,
    boxed_scalar_constructors: BTreeMap<u32, BoxedScalarConstructor>,
}

#[derive(Clone)]
struct BoxedScalarConstructor {
    type_index: u32,
    function_index: u32,
    params: Vec<ParserValType>,
}

#[derive(Clone, Copy)]
struct BoxedScalarAccessor {
    type_index: u32,
    function_index: u32,
    result: ParserValType,
}

#[derive(Debug)]
struct KotlinRemapError(String);

impl fmt::Display for KotlinRemapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl StdError for KotlinRemapError {}

impl KotlinIndexRemapper {
    fn new(
        function_index_map: Vec<Option<u32>>,
        transaction_type_indices: BTreeMap<u32, u32>,
        transaction_function_indices: BTreeSet<u32>,
        persistent_type_indices: BTreeSet<u32>,
        all_gc_transactional: bool,
    ) -> Self {
        Self {
            function_index_map,
            transaction_type_indices,
            transaction_function_indices,
            persistent_type_indices,
            next_type_index: 0,
            all_gc_transactional,
            ordinary_function_type_indices: BTreeMap::new(),
            transactional_data_indices: BTreeMap::new(),
            boxed_scalar_accessors: BTreeMap::new(),
            boxed_scalar_constructors: BTreeMap::new(),
        }
    }

    fn remap_function_index(&self, function_index: u32) -> Result<u32> {
        self.function_index_map
            .get(function_index as usize)
            .copied()
            .flatten()
            .with_context(|| format!("function index {function_index} was removed during rewrite"))
    }

    fn remap_function_index_for_reencode(
        &self,
        function_index: u32,
    ) -> std::result::Result<u32, ReencodeError<KotlinRemapError>> {
        self.function_index_map
            .get(function_index as usize)
            .copied()
            .flatten()
            .ok_or_else(|| {
                ReencodeError::UserError(KotlinRemapError(format!(
                    "function index {function_index} was removed during rewrite"
                )))
            })
    }

    fn transaction_type_index(&self, source: u32) -> Result<u32> {
        self.transaction_type_indices
            .get(&source)
            .copied()
            .with_context(|| format!("missing native Kotlin transaction type for type {source}"))
    }

    fn is_transaction_function(&self, function: u32) -> bool {
        self.transaction_function_indices.contains(&function)
    }

    fn function_index_removed(&self, function_index: u32) -> bool {
        self.function_index_map
            .get(function_index as usize)
            .is_some_and(Option::is_none)
    }
}

impl Reencode for KotlinIndexRemapper {
    type Error = KotlinRemapError;

    fn parse_element(
        &mut self,
        elements: &mut wasm_encoder::ElementSection,
        element: wasmparser::Element<'_>,
    ) -> std::result::Result<(), ReencodeError<Self::Error>> {
        if self.all_gc_transactional && matches!(element.kind, wasmparser::ElementKind::Declared) {
            if let wasmparser::ElementItems::Functions(functions) = &element.items {
                let functions = functions
                    .clone()
                    .into_iter()
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                if functions
                    .iter()
                    .all(|index| self.is_transaction_function(*index))
                {
                    let functions = functions
                        .into_iter()
                        .map(|index| self.function_index(index))
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    elements.segment(wasm_encoder::ElementSegment {
                        namespace: wasm_encoder::EntityNamespace::Transactional,
                        mode: wasm_encoder::ElementMode::Declared,
                        elements: wasm_encoder::Elements::TransactionFunctions(functions.into()),
                    });
                    return Ok(());
                }
            }
        }
        wasm_encoder::reencode::utils::parse_element(self, elements, element)
    }

    fn block_type(
        &mut self,
        ty: BlockType,
    ) -> std::result::Result<wasm_encoder::BlockType, ReencodeError<Self::Error>> {
        if let BlockType::FuncType(index) = ty {
            return Ok(wasm_encoder::BlockType::FunctionType(
                self.ordinary_function_type_indices
                    .get(&index)
                    .copied()
                    .unwrap_or(index),
            ));
        }
        wasm_encoder::reencode::utils::block_type(self, ty)
    }

    fn tag_type(
        &mut self,
        ty: wasmparser::TagType,
    ) -> std::result::Result<wasm_encoder::TagType, ReencodeError<Self::Error>> {
        let mut encoded = wasm_encoder::reencode::utils::tag_type(self, ty)?;
        encoded.func_type_idx = self
            .ordinary_function_type_indices
            .get(&ty.func_type_idx)
            .copied()
            .unwrap_or(encoded.func_type_idx);
        Ok(encoded)
    }

    fn entity_type(
        &mut self,
        ty: TypeRef,
    ) -> std::result::Result<wasm_encoder::EntityType, ReencodeError<Self::Error>> {
        match ty {
            TypeRef::Func(index) => Ok(wasm_encoder::EntityType::Function(
                self.ordinary_function_type_indices
                    .get(&index)
                    .copied()
                    .unwrap_or(index),
            )),
            TypeRef::FuncExact(index) => Ok(wasm_encoder::EntityType::FunctionExact(
                self.ordinary_function_type_indices
                    .get(&index)
                    .copied()
                    .unwrap_or(index),
            )),
            _ => wasm_encoder::reencode::utils::entity_type(self, ty),
        }
    }

    fn instruction<'a>(
        &mut self,
        operator: Operator<'a>,
    ) -> std::result::Result<Instruction<'a>, ReencodeError<Self::Error>> {
        match operator {
            Operator::StructNew { struct_type_index }
                if self.persistent_type_indices.contains(&struct_type_index) =>
            {
                return Ok(Instruction::TStructNew(struct_type_index));
            }
            Operator::StructNewDefault { struct_type_index }
                if self.persistent_type_indices.contains(&struct_type_index) =>
            {
                return Ok(Instruction::TStructNewDefault(struct_type_index));
            }
            Operator::ArrayNew { array_type_index }
                if self.persistent_type_indices.contains(&array_type_index) =>
            {
                return Ok(Instruction::TArrayNew(array_type_index));
            }
            Operator::ArrayNewDefault { array_type_index }
                if self.persistent_type_indices.contains(&array_type_index) =>
            {
                return Ok(Instruction::TArrayNewDefault(array_type_index));
            }
            Operator::ArrayNewFixed {
                array_type_index,
                array_size,
            } if self.persistent_type_indices.contains(&array_type_index) => {
                return Ok(Instruction::TArrayNewFixed {
                    array_type_index,
                    array_size,
                });
            }
            Operator::ArrayNewData {
                array_type_index,
                array_data_index,
            } if self.persistent_type_indices.contains(&array_type_index) => {
                return Ok(Instruction::TArrayNewData {
                    array_type_index,
                    array_data_index: *self
                        .transactional_data_indices
                        .get(&array_data_index)
                        .ok_or_else(|| {
                            ReencodeError::UserError(KotlinRemapError(format!(
                                "missing native Kotlin data segment {array_data_index}"
                            )))
                        })?,
                });
            }
            Operator::RefFunc { function_index }
                if self.all_gc_transactional && self.is_transaction_function(function_index) =>
            {
                return Ok(Instruction::TRefFunc(self.function_index(function_index)?));
            }
            Operator::CallRef { type_index }
                if self.all_gc_transactional
                    && self.transaction_type_indices.contains_key(&type_index) =>
            {
                return Ok(Instruction::TCallRef(
                    self.transaction_type_indices[&type_index],
                ));
            }
            Operator::ReturnCallRef { type_index }
                if self.all_gc_transactional
                    && self.transaction_type_indices.contains_key(&type_index) =>
            {
                return Ok(Instruction::ReturnTCallRef(
                    self.transaction_type_indices[&type_index],
                ));
            }
            _ => {}
        }
        let heap = match operator {
            Operator::RefNull { hty }
            | Operator::RefCastNonNull { hty }
            | Operator::RefCastNullable { hty }
            | Operator::RefTestNonNull { hty }
            | Operator::RefTestNullable { hty } => hty,
            _ => return wasm_encoder::reencode::utils::instruction(self, operator),
        };
        if !self.all_gc_transactional
            && !heap_type_index(heap)
                .is_some_and(|index| self.persistent_type_indices.contains(&index))
        {
            return wasm_encoder::reencode::utils::instruction(self, operator);
        }
        let encoded = self.heap_type(heap)?;
        Ok(match operator {
            Operator::RefNull { .. } => Instruction::TRefNull(encoded),
            Operator::RefCastNonNull { .. } => Instruction::TRefCastNonNull(encoded),
            Operator::RefCastNullable { .. } => Instruction::TRefCastNullable(encoded),
            Operator::RefTestNonNull { .. } => Instruction::TRefTestNonNull(encoded),
            Operator::RefTestNullable { .. } => Instruction::TRefTestNullable(encoded),
            _ => unreachable!(),
        })
    }

    fn parse_custom_name_subsection(
        &mut self,
        names: &mut wasm_encoder::NameSection,
        section: Name<'_>,
    ) -> std::result::Result<(), ReencodeError<Self::Error>> {
        let locals = matches!(section, Name::Local(_));
        match section {
            Name::Function(map) => {
                let mut remapped = wasm_encoder::NameMap::new();
                for naming in map {
                    let naming = naming?;
                    if !self.function_index_removed(naming.index) {
                        remapped.append(self.function_index(naming.index)?, naming.name);
                    }
                }
                names.functions(&remapped);
            }
            Name::Local(map) | Name::Label(map) => {
                let mut remapped = wasm_encoder::IndirectNameMap::new();
                for naming in map {
                    let naming = naming?;
                    if !self.function_index_removed(naming.index) {
                        let entries = wasm_encoder::reencode::utils::name_map(
                            naming.names,
                            Ok::<_, ReencodeError<Self::Error>>,
                        )?;
                        remapped.append(self.function_index(naming.index)?, &entries);
                    }
                }
                if locals {
                    names.locals(&remapped);
                } else {
                    names.labels(&remapped);
                }
            }
            other => {
                wasm_encoder::reencode::utils::parse_custom_name_subsection(self, names, other)?
            }
        }
        Ok(())
    }

    fn function_index(
        &mut self,
        function_index: u32,
    ) -> std::result::Result<u32, ReencodeError<Self::Error>> {
        self.remap_function_index_for_reencode(function_index)
    }

    fn ref_type(
        &mut self,
        ref_type: wasmparser::RefType,
    ) -> std::result::Result<wasm_encoder::RefType, ReencodeError<Self::Error>> {
        let mut encoded = wasm_encoder::reencode::utils::ref_type(self, ref_type)?;
        if (self.all_gc_transactional
            && !matches!(
                ref_type.heap_type(),
                HeapType::Abstract {
                    ty: AbstractHeapType::Exn
                        | AbstractHeapType::NoExn
                        | AbstractHeapType::Cont
                        | AbstractHeapType::NoCont,
                    ..
                }
            ))
            || matches!(
                ref_type.heap_type(),
                wasmparser::HeapType::Concrete(index) | wasmparser::HeapType::Exact(index)
                    if index.as_module_index().is_some_and(|index| self.persistent_type_indices.contains(&index))
            )
        {
            encoded.transactional = true;
        }
        Ok(encoded)
    }

    fn heap_type(
        &mut self,
        heap: HeapType,
    ) -> std::result::Result<EncoderHeapType, ReencodeError<Self::Error>> {
        if self.all_gc_transactional {
            match heap {
                HeapType::Concrete(index)
                    if index.as_module_index().is_some_and(|index| {
                        self.transaction_type_indices.contains_key(&index)
                    }) =>
                {
                    return Ok(EncoderHeapType::Concrete(
                        self.transaction_type_indices[&index.as_module_index().unwrap()],
                    ));
                }
                HeapType::Abstract { shared, ty } => {
                    let encoded = match ty {
                        AbstractHeapType::Any => wasm_encoder::AbstractHeapType::TAny,
                        AbstractHeapType::Eq => wasm_encoder::AbstractHeapType::TEq,
                        AbstractHeapType::Struct => wasm_encoder::AbstractHeapType::TStruct,
                        AbstractHeapType::Array => wasm_encoder::AbstractHeapType::TArray,
                        AbstractHeapType::I31 => wasm_encoder::AbstractHeapType::TI31,
                        AbstractHeapType::None => wasm_encoder::AbstractHeapType::TNone,
                        AbstractHeapType::Func => wasm_encoder::AbstractHeapType::TFunc,
                        AbstractHeapType::NoFunc => wasm_encoder::AbstractHeapType::TNoFunc,
                        AbstractHeapType::Extern => wasm_encoder::AbstractHeapType::TExtern,
                        AbstractHeapType::NoExtern => wasm_encoder::AbstractHeapType::TNoExtern,
                        _ => return wasm_encoder::reencode::utils::heap_type(self, heap),
                    };
                    return Ok(EncoderHeapType::Abstract {
                        shared,
                        ty: encoded,
                    });
                }
                _ => {}
            }
        }
        wasm_encoder::reencode::utils::heap_type(self, heap)
    }

    fn sub_type(
        &mut self,
        sub_type: wasmparser::SubType,
    ) -> std::result::Result<wasm_encoder::SubType, ReencodeError<Self::Error>> {
        let index = self.next_type_index;
        self.next_type_index = self.next_type_index.checked_add(1).ok_or_else(|| {
            ReencodeError::UserError(KotlinRemapError("Kotlin type index overflow".into()))
        })?;
        let mut encoded = wasm_encoder::reencode::utils::sub_type(self, sub_type)?;
        if self.all_gc_transactional && self.transaction_type_indices.contains_key(&index) {
            if let wasm_encoder::CompositeInnerType::Func(ty) = &encoded.composite_type.inner {
                encoded.composite_type.inner = wasm_encoder::CompositeInnerType::Func(
                    wasm_encoder::FuncType::new_with_transaction(
                        ty.params().iter().copied(),
                        ty.results().iter().copied(),
                        true,
                    ),
                );
            }
        }
        if self.persistent_type_indices.contains(&index) {
            encoded.composite_type.inner = match encoded.composite_type.inner {
                wasm_encoder::CompositeInnerType::Struct(ty) => {
                    wasm_encoder::CompositeInnerType::TStruct(ty)
                }
                wasm_encoder::CompositeInnerType::Array(ty) => {
                    wasm_encoder::CompositeInnerType::TArray(ty)
                }
                other => other,
            };
        }
        let transactional_field = |field: &wasm_encoder::FieldType| {
            matches!(field.element_type,
                wasm_encoder::StorageType::Val(wasm_encoder::ValType::Ref(reference))
                    if reference.transactional)
        };
        let mixed = match &encoded.composite_type.inner {
            wasm_encoder::CompositeInnerType::Struct(ty) => {
                ty.fields.iter().any(transactional_field)
            }
            wasm_encoder::CompositeInnerType::Array(ty) => transactional_field(&ty.0),
            _ => false,
        };
        if mixed {
            return Err(ReencodeError::UserError(KotlinRemapError(format!(
                "ordinary GC type index {index} would contain a transactional reference; capture the containing type too"
            ))));
        }
        Ok(encoded)
    }
}

impl RootLowering {
    fn marker_import_indices(&self) -> BTreeSet<u32> {
        self.get_imports
            .keys()
            .chain(self.set_imports.keys())
            .chain(self.initialized_imports.keys())
            .copied()
            .collect()
    }
}

fn root_lowering(
    input: &[u8],
    sidecar: &KotlinSidecar,
    gc_type_info: &GcTypeInfo,
) -> Result<RootLowering> {
    let first_root_global = transactional_global_count(input)?;
    let mut globals = Vec::new();

    let roots = sidecar
        .roots
        .iter()
        .map(|root| (&root.name, &root.r#type, true))
        .chain(
            sidecar
                .globals
                .iter()
                .map(|global| (&global.name, &global.r#type, global.persistent)),
        );
    for (ordinal, (name, root_type, persistent)) in roots.enumerate() {
        let type_index = *gc_type_info
            .sidecar_type_indices
            .get(root_type)
            .with_context(|| format!("Kotlin root {} has unmapped type {}", name, root_type))?;
        let ordinal = u32::try_from(ordinal).context("Kotlin root ordinal overflow")?;
        let global_index = first_root_global
            .checked_add(ordinal)
            .context("Kotlin root global index overflow")?;
        globals.push(RootGlobal {
            persistent,
            name: name.clone(),
            type_index,
            global_index,
        });
    }

    // Current inline setRoot lowering reconstructs Kotlin Unit through this
    // exact frontend helper name. Replace this with an explicit SDK intrinsic
    // once the Kotlin transaction frontend is stable.
    let unit_getter_func = function_index_by_exact_name(input, "kotlin.Unit_getInstance")?;
    let unit_getter_result = unit_getter_func
        .map(|function_index| {
            function_signature(input, function_index).and_then(|signature| {
                let signature = signature.with_context(|| {
                    format!("missing Kotlin Unit getter function index {function_index}")
                })?;
                ensure!(
                    signature.params.is_empty(),
                    "kotlin.Unit_getInstance must not have parameters"
                );
                ensure!(
                    signature.results.len() == 1,
                    "kotlin.Unit_getInstance must return one value"
                );
                Ok(signature.results[0])
            })
        })
        .transpose()?;
    let (get_imports, set_imports) =
        explicit_root_marker_imports(input, &globals, unit_getter_result)?;

    let exports = exported_function_names(input)?;
    let mut property_getters = BTreeMap::new();
    let mut property_setters = BTreeMap::new();
    let mut initialized_imports = BTreeMap::new();
    let imported_count = imported_function_count(input)?;
    for (ordinal, binding) in sidecar.globals.iter().enumerate() {
        let root = &globals[sidecar.roots.len() + ordinal];
        for (name, getter) in [(&binding.getter, true), (&binding.setter, false)] {
            let index = if let Some(index) = exports.get(name) {
                *index
            } else {
                let matches = function_indices_by_name(input, |candidate| {
                    candidate == name || candidate.ends_with(&format!(".{name}"))
                })?;
                ensure!(
                    matches.len() == 1,
                    "missing or ambiguous TxnPersistent accessor {name}"
                );
                *matches.first().context("missing TxnPersistent accessor")?
            };
            ensure!(
                index >= imported_count,
                "TxnPersistent accessor must be a defined function: {name}"
            );
            let signature = function_signature(input, index)?
                .context("missing TxnPersistent accessor signature")?;
            let reference = if getter {
                ensure!(
                    signature.params.is_empty() && signature.results.len() == 1,
                    "invalid TxnPersistent getter signature {name}"
                );
                signature.results[0]
            } else {
                ensure!(
                    signature.params.len() == 1 && signature.results.is_empty(),
                    "invalid TxnPersistent setter signature {name}"
                );
                signature.params[0]
            };
            ensure!(
                matches!(reference, ParserValType::Ref(reference) if reference.heap_type() == HeapType::Concrete(wasmparser::UnpackedIndex::Module(root.type_index))),
                "TxnPersistent accessor type mismatch {name}"
            );
            if getter {
                ensure!(
                    property_getters.insert(index, root.clone()).is_none(),
                    "TxnPersistent getter is shared by multiple bindings: {name}"
                );
            } else {
                ensure!(
                    property_setters.insert(index, root.clone()).is_none(),
                    "TxnPersistent setter is shared by multiple bindings: {name}"
                );
            }
        }
    }
    let mut import_index = 0;
    for payload in Parser::new(0).parse_all(input) {
        if let Payload::ImportSection(section) = payload? {
            for import in section.into_imports() {
                let import = import?;
                if let TypeRef::Func(_) = import.ty {
                    if import.module == "twasm.global.initialized" {
                        let ordinal = sidecar
                            .globals
                            .iter()
                            .position(|binding| binding.initialized == import.name)
                            .with_context(|| {
                                format!(
                                    "unknown TxnPersistent initialization guard {}",
                                    import.name
                                )
                            })?;
                        let signature = function_signature(input, import_index)?
                            .context("missing TxnPersistent guard signature")?;
                        ensure!(
                            signature.params.is_empty()
                                && signature.results == [ParserValType::I32],
                            "invalid TxnPersistent guard signature"
                        );
                        initialized_imports
                            .insert(import_index, globals[sidecar.roots.len() + ordinal].clone());
                    }
                    import_index += 1;
                }
            }
        }
    }
    ensure!(
        initialized_imports.len() == sidecar.globals.len(),
        "missing TxnPersistent initialization guards"
    );

    Ok(RootLowering {
        globals,
        unit_getter_func,
        get_imports,
        set_imports,
        property_getters,
        property_setters,
        initialized_imports,
    })
}

fn append_root_globals(globals: &mut wasm_encoder::GlobalSection, root_lowering: &RootLowering) {
    for root in &root_lowering.globals {
        globals.global(
            EncoderGlobalType {
                val_type: EncoderValType::Ref(EncoderRefType {
                    nullable: true,
                    heap_type: EncoderHeapType::Concrete(root.type_index),
                    transactional: true,
                    transaction_permission: EncoderTransactionRefPermission::None,
                }),
                namespace: wasm_encoder::EntityNamespace::Transactional,
                mutable: true,
                shared: false,
                persistent: root.persistent,
            },
            &ConstExpr::extended([Instruction::TRefNull(EncoderHeapType::Concrete(
                root.type_index,
            ))]),
        );
    }
}

fn emit_root_global_section_if_needed(
    module: &mut Module,
    root_lowering: &RootLowering,
    emitted_global_section: &mut bool,
) {
    if *emitted_global_section || root_lowering.globals.is_empty() {
        return;
    }

    let mut globals = wasm_encoder::GlobalSection::new();
    append_root_globals(&mut globals, root_lowering);
    module.section(&globals);
    *emitted_global_section = true;
}

pub fn rewrite_kotlin_module(
    input: &[u8],
    sidecar: &KotlinSidecar,
) -> Result<(Vec<u8>, KotlinRewriteReport)> {
    validate_kotlin_sidecar(sidecar)?;
    reject_obsolete_transaction_metadata(input)?;

    let transaction_function_indices = transaction_function_indices(input, sidecar)?;
    let imported_function_count = imported_function_count(input)?;
    let transaction_markers = transaction_markers(input)?;
    let inline_transaction_functions =
        inline_transaction_functions(input, &transaction_markers, imported_function_count)?;
    ensure!(
        transaction_function_indices.is_disjoint(&inline_transaction_functions),
        "Kotlin functions containing transaction blocks must not also be @TxnFunc"
    );
    let marker_literals = KotlinMarkerLiterals::new(input)?;
    let transaction_call_closure_function_indices = transaction_call_closure_function_indices(
        input,
        &transaction_function_indices,
        imported_function_count,
    )?;
    let ordinary_shared_function_indices = ordinary_shared_function_indices(input)?;
    let transaction_call_closure_function_indices = transaction_call_closure_function_indices
        .into_iter()
        .filter(|index| {
            transaction_function_indices.contains(index)
                || !ordinary_shared_function_indices.contains(index)
        })
        .collect::<BTreeSet<_>>();
    let persistent_accessor_function_indices =
        persistent_accessor_function_indices(input, sidecar)?;
    let mut object_rewrite_function_indices = transaction_call_closure_function_indices.clone();
    object_rewrite_function_indices.extend(persistent_accessor_function_indices.iter().copied());
    let txref_get_function_indices = txref_get_function_indices(input)?;
    let constructor_function_indices = kotlin_constructor_function_indices(input)?;
    object_rewrite_function_indices.extend(txref_get_function_indices.iter().copied());
    let mut gc_type_info = gc_type_info(input, sidecar)?;
    let root_lowering = root_lowering(input, sidecar, &gc_type_info)?;
    let mut stripped_marker_imports = root_lowering.marker_import_indices();
    stripped_marker_imports.extend(transaction_markers.keys().copied());
    let type_signatures = function_type_signatures(input)?;
    let func_type_params = function_type_params(input)?;
    let function_signatures = function_signatures_by_index(input)?;
    let defined_function_types = defined_function_type_indices(input)?;
    let root_marker_function_indices = root_marker_function_indices(
        input,
        &root_lowering,
        imported_function_count,
        &func_type_params,
        &defined_function_types,
        &marker_literals,
    )?;
    let root_publisher_function_indices = root_marker_function_indices
        .iter()
        .filter_map(|(index, uses)| (uses.set && !uses.get).then_some(*index))
        .collect::<BTreeSet<_>>();
    for index in &root_publisher_function_indices {
        object_rewrite_function_indices.remove(index);
    }
    let mut persistent_type_indices = gc_type_info
        .persistent
        .structs
        .iter()
        .chain(gc_type_info.persistent.arrays.iter())
        .chain(gc_type_info.copyable.structs.iter())
        .chain(gc_type_info.copyable.arrays.iter())
        .copied()
        .collect::<BTreeSet<_>>();
    let persistent_operation_functions = persistent_operation_function_indices(
        input,
        imported_function_count,
        &persistent_type_indices,
    )?;
    object_rewrite_function_indices.extend(persistent_operation_functions.iter().copied());
    let mut native_transaction_functions = transaction_call_closure_function_indices.clone();
    native_transaction_functions.extend(transaction_abort_forwarders(
        input,
        &transaction_markers,
        imported_function_count,
    )?);
    native_transaction_functions.extend(persistent_accessor_function_indices.iter().copied());
    native_transaction_functions.extend(root_marker_function_indices.keys().copied());
    native_transaction_functions.extend(persistent_operation_functions);
    native_transaction_functions.extend(txref_get_function_indices.iter().copied());
    native_transaction_functions.extend(root_lowering.property_getters.keys().copied());
    native_transaction_functions.extend(root_lowering.property_setters.keys().copied());

    let function_types = imported_function_type_indices(input)?
        .into_iter()
        .chain(defined_function_types.iter().copied())
        .collect::<Vec<_>>();
    (native_transaction_functions, persistent_type_indices) = native_kotlin_closure(
        input,
        imported_function_count,
        native_transaction_functions,
        persistent_type_indices,
        &function_types,
        &type_signatures,
        &inline_transaction_functions,
    )?;
    for index in &persistent_type_indices {
        if gc_type_info.struct_field_counts.contains_key(index) {
            gc_type_info.copyable.structs.insert(*index);
        }
        if gc_type_info.array_elements.contains_key(index) {
            gc_type_info.copyable.arrays.insert(*index);
        }
    }
    object_rewrite_function_indices.extend(native_transaction_functions.iter().copied());
    let mut transaction_source_types = BTreeSet::new();
    for (function_index, type_index) in function_types.iter().copied().enumerate() {
        let Some(signature) = type_signatures.get(&type_index) else {
            continue;
        };
        if signature
            .params
            .iter()
            .chain(signature.results.iter())
            .any(|ty| val_type_references_any(*ty, &persistent_type_indices))
        {
            native_transaction_functions
                .insert(u32::try_from(function_index).context("Kotlin function index overflow")?);
        }
    }
    native_transaction_functions.retain(|index| {
        !inline_transaction_functions.contains(index)
            && !transaction_markers.contains_key(index)
            && (sidecar.gc_wasm.capture != KotlinGcWasmCapture::AllModuleGcTypes
                || *index >= imported_function_count
                || transaction_function_indices.contains(index))
    });
    for function_index in &native_transaction_functions {
        let type_index = function_types
            .get(*function_index as usize)
            .copied()
            .with_context(|| {
                format!("native Kotlin transaction function {function_index} has no type")
            })?;
        transaction_source_types.insert(type_index);
    }
    let first_transaction_type = module_type_count(input)?;
    let all_gc_transactional = sidecar.gc_wasm.capture == KotlinGcWasmCapture::AllModuleGcTypes;
    if all_gc_transactional {
        for (index, signature) in &type_signatures {
            if signature
                .params
                .iter()
                .chain(&signature.results)
                .any(|ty| val_type_references_any(*ty, &persistent_type_indices))
            {
                transaction_source_types.insert(*index);
            }
        }
    }
    let transaction_type_indices = transaction_source_types
        .into_iter()
        .enumerate()
        .map(|(ordinal, source)| {
            let ordinal = u32::try_from(ordinal).context("Kotlin transaction type overflow")?;
            let target = if all_gc_transactional {
                source
            } else {
                first_transaction_type
                    .checked_add(ordinal)
                    .context("Kotlin transaction type overflow")?
            };
            Ok((source, target))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let mut index_remapper = KotlinIndexRemapper::new(
        function_index_map(input, &stripped_marker_imports)?,
        transaction_type_indices,
        native_transaction_functions,
        persistent_type_indices,
        all_gc_transactional,
    );
    if all_gc_transactional {
        index_remapper.ordinary_function_type_indices = index_remapper
            .transaction_type_indices
            .keys()
            .copied()
            .enumerate()
            .map(|(ordinal, source)| {
                Ok((
                    source,
                    first_transaction_type
                        .checked_add(u32::try_from(ordinal)?)
                        .context("Kotlin ordinary type overflow")?,
                ))
            })
            .collect::<Result<_>>()?;
    }
    if all_gc_transactional
        && transaction_markers
            .values()
            .any(|marker| *marker == TransactionMarker::EndResult)
    {
        let first_accessor_type = first_transaction_type
            .checked_add(u32::try_from(
                index_remapper.ordinary_function_type_indices.len(),
            )?)
            .context("Kotlin accessor type overflow")?;
        let first_accessor_function =
            u32::try_from(index_remapper.function_index_map.iter().flatten().count())?;
        let mut scalar_structs = BTreeSet::new();
        for name in [
            "kotlin.Boolean",
            "kotlin.Byte",
            "kotlin.Short",
            "kotlin.Char",
            "kotlin.Int",
            "kotlin.Long",
            "kotlin.Float",
            "kotlin.Double",
        ] {
            let Some(struct_type) = gc_type_info.module_type_indices.get(name).copied() else {
                continue;
            };
            let Some(fields) = gc_type_info
                .struct_field_names
                .get(&(struct_type, "value".into()))
            else {
                continue;
            };
            ensure!(
                fields.len() == 1,
                "ambiguous Kotlin boxed scalar value field for {name}"
            );
            let field = *fields
                .first()
                .context("missing Kotlin boxed scalar field")?;
            let Some(storage) = gc_type_info
                .struct_field_storage
                .get(&(struct_type, field))
                .copied()
            else {
                continue;
            };
            let result = storage.unpack();
            if !matches!(
                result,
                ParserValType::I32 | ParserValType::I64 | ParserValType::F32 | ParserValType::F64
            ) {
                continue;
            }
            scalar_structs.insert(struct_type);
            let extensions = if matches!(storage, StorageType::I8 | StorageType::I16) {
                &[Some(true), Some(false)][..]
            } else {
                &[None][..]
            };
            for extension in extensions {
                let ordinal = u32::try_from(index_remapper.boxed_scalar_accessors.len())?;
                index_remapper.boxed_scalar_accessors.insert(
                    (struct_type, field, *extension),
                    BoxedScalarAccessor {
                        type_index: first_accessor_type
                            .checked_add(ordinal)
                            .context("Kotlin accessor type overflow")?,
                        function_index: first_accessor_function
                            .checked_add(ordinal)
                            .context("Kotlin accessor function overflow")?,
                        result,
                    },
                );
            }
        }
        // A function holding transaction blocks is ordinary code between them.
        // An optimizing compiler inlines field getters there, such as reading
        // `TransactionAbortedException.code` in a catch handler, and a native
        // field read is only valid inside a transaction. Route each such read
        // through an accessor transaction function, as the boxed scalars above
        // are, which is what calling the getter would have done.
        for (struct_type, field, extension) in fields_read_between_transaction_blocks(
            input,
            imported_function_count,
            &transaction_markers,
            &inline_transaction_functions,
        )? {
            if !gc_type_info.is_transaction_struct(struct_type)
                || index_remapper.boxed_scalar_accessors.contains_key(&(
                    struct_type,
                    field,
                    extension,
                ))
            {
                continue;
            }
            let storage = gc_type_info
                .struct_field_storage
                .get(&(struct_type, field))
                .copied()
                .context("missing Kotlin field storage for an accessor")?;
            let ordinal = u32::try_from(index_remapper.boxed_scalar_accessors.len())?;
            index_remapper.boxed_scalar_accessors.insert(
                (struct_type, field, extension),
                BoxedScalarAccessor {
                    type_index: first_accessor_type
                        .checked_add(ordinal)
                        .context("Kotlin accessor type overflow")?,
                    function_index: first_accessor_function
                        .checked_add(ordinal)
                        .context("Kotlin accessor function overflow")?,
                    result: storage.unpack(),
                },
            );
        }
        for struct_type in scalar_structs {
            let ordinal = u32::try_from(
                index_remapper.boxed_scalar_accessors.len()
                    + index_remapper.boxed_scalar_constructors.len(),
            )?;
            let fields = *gc_type_info
                .struct_field_counts
                .get(&struct_type)
                .context("missing Kotlin boxed scalar field count")?;
            let params = (0..u32::try_from(fields)?)
                .map(|field| {
                    gc_type_info
                        .struct_fields
                        .get(&(struct_type, field))
                        .copied()
                        .context("missing Kotlin boxed scalar field type")
                })
                .collect::<Result<Vec<_>>>()?;
            index_remapper.boxed_scalar_constructors.insert(
                struct_type,
                BoxedScalarConstructor {
                    type_index: first_accessor_type
                        .checked_add(ordinal)
                        .context("Kotlin constructor type overflow")?,
                    function_index: first_accessor_function
                        .checked_add(ordinal)
                        .context("Kotlin constructor function overflow")?,
                    params,
                },
            );
        }
    }
    let mut ordinary_data = Vec::new();
    let mut existing_transactional_data = 0u32;
    let mut native_array_data = BTreeSet::new();
    let mut dropped_data = BTreeSet::new();
    for payload in Parser::new(0).parse_all(input) {
        match payload? {
            Payload::CodeSectionEntry(body) => {
                for op in body.get_operators_reader()? {
                    match op? {
                        Operator::DataDrop { data_index } => {
                            dropped_data.insert(data_index);
                        }
                        Operator::ArrayNewData {
                            array_type_index,
                            array_data_index,
                        }
                        | Operator::ArrayInitData {
                            array_type_index,
                            array_data_index,
                        } if index_remapper
                            .persistent_type_indices
                            .contains(&array_type_index) =>
                        {
                            native_array_data.insert(array_data_index);
                        }
                        _ => {}
                    }
                }
            }
            Payload::DataSection(section) => {
                for data in section {
                    let data = data?;
                    if data.namespace == wasmparser::EntityNamespace::Ordinary {
                        ordinary_data.push(data);
                    } else {
                        existing_transactional_data += 1;
                    }
                }
            }
            _ => {}
        }
    }
    for (ordinal, source) in native_array_data.into_iter().enumerate() {
        ensure!(
            !dropped_data.contains(&source),
            "Kotlin native array data cannot share a dropped ordinary data segment"
        );
        let data = ordinary_data
            .get(source as usize)
            .context("missing Kotlin array data segment")?;
        ensure!(
            matches!(data.kind, DataKind::Passive),
            "Kotlin native arrays require passive data segments"
        );
        index_remapper.transactional_data_indices.insert(
            source,
            existing_transactional_data
                .checked_add(u32::try_from(ordinal)?)
                .context("Kotlin transactional data overflow")?,
        );
    }
    let txref_param_requirements = infer_txref_param_requirements(
        input,
        imported_function_count,
        &defined_function_types,
        &func_type_params,
        &object_rewrite_function_indices,
        &function_signatures,
        &gc_type_info,
        &root_lowering,
        &txref_get_function_indices,
        &constructor_function_indices,
        &marker_literals,
    )?;
    let mut report = KotlinRewriteReport {
        transaction_functions: sidecar.transaction_functions.clone(),
        persistent_types: gc_type_info.persistent.structs.len()
            + gc_type_info.persistent.arrays.len(),
        roots: sidecar.roots.len() + sidecar.globals.len(),
        rewritten_tfuncs: transaction_function_indices.len()
            + index_remapper.boxed_scalar_accessors.len()
            + index_remapper.boxed_scalar_constructors.len(),
        rewritten_object_ops: 0,
    };

    let mut module = Module::new();
    let mut next_defined_func = 0u32;
    let mut emitted_global_section = false;
    let empty_param_requirements = BTreeSet::new();

    for payload in Parser::new(0).parse_all(input) {
        let payload = payload.context("failed to parse Kotlin rewrite wasm payload")?;
        match payload {
            Payload::Version {
                encoding: wasmparser::Encoding::Module,
                ..
            } => {}
            Payload::Version { .. } => bail!("unsupported non-core wasm module"),
            Payload::TypeSection(section) => {
                let mut types = wasm_encoder::TypeSection::new();
                index_remapper.parse_type_section(&mut types, section)?;
                let appended_types = if all_gc_transactional {
                    index_remapper.ordinary_function_type_indices.clone()
                } else {
                    index_remapper.transaction_type_indices.clone()
                };
                for (source, target) in appended_types {
                    debug_assert_eq!(index_remapper.next_type_index, target);
                    let signature = type_signatures.get(&source).cloned().with_context(|| {
                        format!("native Kotlin transaction type {source} is not a function")
                    })?;
                    let params = signature
                        .params
                        .into_iter()
                        .map(|ty| index_remapper.val_type(ty))
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    let results = signature
                        .results
                        .into_iter()
                        .map(|ty| index_remapper.val_type(ty))
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    types
                        .ty()
                        .func_type(&wasm_encoder::FuncType::new_with_transaction(
                            params,
                            results,
                            !all_gc_transactional,
                        ));
                    index_remapper.next_type_index += 1;
                }
                let mut accessors = index_remapper
                    .boxed_scalar_accessors
                    .iter()
                    .map(|(key, accessor)| (*key, *accessor))
                    .collect::<Vec<_>>();
                accessors.sort_by_key(|(_, accessor)| accessor.type_index);
                for ((struct_type, _, _), accessor) in accessors {
                    debug_assert_eq!(index_remapper.next_type_index, accessor.type_index);
                    types
                        .ty()
                        .func_type(&wasm_encoder::FuncType::new_with_transaction(
                            [EncoderValType::Ref(EncoderRefType {
                                nullable: true,
                                heap_type: EncoderHeapType::Concrete(struct_type),
                                transactional: true,
                                transaction_permission: EncoderTransactionRefPermission::None,
                            })],
                            [index_remapper.val_type(accessor.result)?],
                            true,
                        ));
                    index_remapper.next_type_index += 1;
                }
                let constructors = index_remapper
                    .boxed_scalar_constructors
                    .iter()
                    .map(|(index, constructor)| (*index, constructor.clone()))
                    .collect::<Vec<_>>();
                for (struct_type, constructor) in constructors {
                    debug_assert_eq!(index_remapper.next_type_index, constructor.type_index);
                    let params = constructor
                        .params
                        .into_iter()
                        .map(|param| index_remapper.val_type(param))
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    types
                        .ty()
                        .func_type(&wasm_encoder::FuncType::new_with_transaction(
                            params,
                            [EncoderValType::Ref(EncoderRefType {
                                nullable: false,
                                heap_type: EncoderHeapType::Concrete(struct_type),
                                transactional: true,
                                transaction_permission: EncoderTransactionRefPermission::None,
                            })],
                            true,
                        ));
                    index_remapper.next_type_index += 1;
                }
                module.section(&types);
            }
            Payload::ImportSection(section) => {
                let mut imports = ImportSection::new();
                rewrite_kotlin_import_section(&mut index_remapper, &mut imports, section)?;
                if !imports.is_empty() {
                    module.section(&imports);
                }
            }
            Payload::FunctionSection(section) => {
                let mut functions = wasm_encoder::FunctionSection::new();
                for (defined, type_index) in section.into_iter().enumerate() {
                    let type_index = type_index?;
                    let old_function_index = imported_function_count
                        + u32::try_from(defined).context("Kotlin function index overflow")?;
                    let type_index = if index_remapper.is_transaction_function(old_function_index) {
                        index_remapper.transaction_type_index(type_index)?
                    } else {
                        index_remapper
                            .ordinary_function_type_indices
                            .get(&type_index)
                            .copied()
                            .unwrap_or(index_remapper.type_index(type_index)?)
                    };
                    functions.function(type_index);
                }
                let mut accessors = index_remapper
                    .boxed_scalar_accessors
                    .values()
                    .collect::<Vec<_>>();
                accessors.sort_by_key(|accessor| accessor.function_index);
                for accessor in accessors {
                    functions.function(accessor.type_index);
                }
                for constructor in index_remapper.boxed_scalar_constructors.values() {
                    functions.function(constructor.type_index);
                }
                module.section(&functions);
            }
            Payload::TableSection(section) => {
                let mut tables = wasm_encoder::TableSection::new();
                index_remapper.parse_table_section(&mut tables, section)?;
                module.section(&tables);
            }
            Payload::MemorySection(section) => {
                let mut memories = wasm_encoder::MemorySection::new();
                index_remapper.parse_memory_section(&mut memories, section)?;
                module.section(&memories);
            }
            Payload::TagSection(section) => {
                let mut tags = wasm_encoder::TagSection::new();
                index_remapper.parse_tag_section(&mut tags, section)?;
                module.section(&tags);
            }
            Payload::GlobalSection(section) => {
                let mut globals = wasm_encoder::GlobalSection::new();
                index_remapper.parse_global_section(&mut globals, section)?;
                append_root_globals(&mut globals, &root_lowering);
                module.section(&globals);
                emitted_global_section = true;
            }
            Payload::ExportSection(section) => {
                emit_root_global_section_if_needed(
                    &mut module,
                    &root_lowering,
                    &mut emitted_global_section,
                );
                let mut exports = wasm_encoder::ExportSection::new();
                index_remapper.parse_export_section(&mut exports, section)?;
                module.section(&exports);
            }
            Payload::StartSection { func, .. } => {
                emit_root_global_section_if_needed(
                    &mut module,
                    &root_lowering,
                    &mut emitted_global_section,
                );
                module.section(&wasm_encoder::StartSection {
                    function_index: index_remapper.start_section(func)?,
                });
            }
            Payload::ElementSection(section) => {
                emit_root_global_section_if_needed(
                    &mut module,
                    &root_lowering,
                    &mut emitted_global_section,
                );
                let mut elements = wasm_encoder::ElementSection::new();
                index_remapper.parse_element_section(&mut elements, section)?;
                module.section(&elements);
            }
            Payload::DataCountSection { count, .. } => {
                emit_root_global_section_if_needed(
                    &mut module,
                    &root_lowering,
                    &mut emitted_global_section,
                );
                module.section(&wasm_encoder::DataCountSection {
                    count: index_remapper
                        .data_count(count)?
                        .checked_add(u32::try_from(
                            index_remapper.transactional_data_indices.len(),
                        )?)
                        .context("Kotlin data count overflow")?,
                });
            }
            Payload::DataSection(section) => {
                emit_root_global_section_if_needed(
                    &mut module,
                    &root_lowering,
                    &mut emitted_global_section,
                );
                let mut data = wasm_encoder::DataSection::new();
                index_remapper.parse_data_section(&mut data, section)?;
                for source in index_remapper.transactional_data_indices.keys() {
                    data.segment(wasm_encoder::DataSegment {
                        namespace: wasm_encoder::EntityNamespace::Transactional,
                        mode: wasm_encoder::DataSegmentMode::Passive,
                        data: ordinary_data[*source as usize].data.iter().copied(),
                    });
                }
                module.section(&data);
            }
            Payload::CodeSectionStart { range, .. } => {
                emit_root_global_section_if_needed(
                    &mut module,
                    &root_lowering,
                    &mut emitted_global_section,
                );
                let body_bytes = input
                    .get(usize::try_from(range.start)?..usize::try_from(range.end)?)
                    .context("invalid Kotlin rewrite code section range")?;
                let reader = BinaryReader::new(body_bytes, range.start);
                let section = CodeSectionReader::new(reader)?;
                let mut code = CodeSection::new();

                for body in section {
                    let body = body?;
                    let function_index = imported_function_count + next_defined_func;
                    let type_index = *defined_function_types
                        .get(next_defined_func as usize)
                        .context("missing Kotlin rewrite function type index")?;
                    let params = func_type_params
                        .get(&type_index)
                        .cloned()
                        .context("missing Kotlin rewrite function type parameters")?;
                    let function = if let Some(root) =
                        root_lowering.property_getters.get(&function_index)
                    {
                        let mut function = Function::new([]);
                        function.instruction(&Instruction::TGlobalGet {
                            global_index: root.global_index,
                        });
                        if matches!(function_signatures[&function_index].results[0], ParserValType::Ref(reference) if !reference.is_nullable())
                        {
                            function.instruction(&Instruction::TRefAsNonNull);
                        }
                        function.instruction(&Instruction::End);
                        function
                    } else if let Some(root) = root_lowering.property_setters.get(&function_index) {
                        let mut function = Function::new([]);
                        function.instruction(&Instruction::LocalGet(0));
                        function.instruction(&Instruction::TGlobalSet {
                            global_index: root.global_index,
                        });
                        function.instruction(&Instruction::End);
                        function
                    } else {
                        rewrite_function_body(
                            &body,
                            index_remapper.is_transaction_function(function_index),
                            object_rewrite_function_indices.contains(&function_index),
                            &gc_type_info,
                            &root_lowering,
                            &transaction_markers,
                            &mut index_remapper,
                            &params,
                            &function_signatures,
                            &txref_get_function_indices,
                            &constructor_function_indices,
                            txref_param_requirements
                                .get(&function_index)
                                .unwrap_or(&empty_param_requirements),
                            &txref_param_requirements,
                            &marker_literals,
                            &mut report,
                        )
                        .map_err(|error| {
                            anyhow::anyhow!("Kotlin function {function_index}: {error:#}")
                        })?
                    };
                    code.function(&function);
                    next_defined_func += 1;
                }

                let mut accessors = index_remapper
                    .boxed_scalar_accessors
                    .iter()
                    .collect::<Vec<_>>();
                accessors.sort_by_key(|(_, accessor)| accessor.function_index);
                for ((struct_type_index, field_index, extension), _) in accessors {
                    let mut function = Function::new([]);
                    function.instruction(&Instruction::LocalGet(0));
                    function.instruction(&Instruction::TRefCastRead);
                    let instruction = match extension {
                        None => Instruction::TStructGet {
                            struct_type_index: *struct_type_index,
                            field_index: *field_index,
                        },
                        Some(true) => Instruction::TStructGetS {
                            struct_type_index: *struct_type_index,
                            field_index: *field_index,
                        },
                        Some(false) => Instruction::TStructGetU {
                            struct_type_index: *struct_type_index,
                            field_index: *field_index,
                        },
                    };
                    function.instruction(&instruction);
                    function.instruction(&Instruction::End);
                    code.function(&function);
                }
                for (struct_type, constructor) in &index_remapper.boxed_scalar_constructors {
                    let mut function = Function::new([]);
                    for param in 0..u32::try_from(constructor.params.len())? {
                        function.instruction(&Instruction::LocalGet(param));
                    }
                    function.instruction(&Instruction::TStructNew(*struct_type));
                    function.instruction(&Instruction::End);
                    code.function(&function);
                }
                module.section(&code);
            }
            Payload::CodeSectionEntry(_) => {}
            Payload::CustomSection(section) => {
                index_remapper.parse_custom_section(&mut module, section)?;
            }
            Payload::End(_) => {}
            other => {
                let (id, range) = other
                    .as_section()
                    .context("unsupported non-section Kotlin rewrite payload")?;
                let contents = input
                    .get(usize::try_from(range.start)?..usize::try_from(range.end)?)
                    .context("invalid Kotlin rewrite section range")?;
                module.section(&RawSection { id, data: contents });
            }
        }
    }

    let output = module.finish();
    Validator::new().validate_all(&output).map_err(|error| {
        let names = name_section_function_names(&output).unwrap_or_default();
        let mut function_index = imported_function_type_indices(&output)
            .map(|types| types.len() as u32)
            .unwrap_or_default();
        for payload in Parser::new(0).parse_all(&output) {
            if let Ok(Payload::CodeSectionEntry(body)) = payload {
                if body.range().contains(&error.offset()) {
                    let name = names.iter().find(|(_, index)| *index == function_index);
                    return anyhow::anyhow!(
                        "native Kotlin rewrite cannot encode a mixed transactional body in function {function_index} ({}): {error}",
                        name.map(|(name, _)| name.as_str()).unwrap_or("unnamed")
                    );
                }
                function_index += 1;
            }
        }
        anyhow::anyhow!("native Kotlin rewrite cannot encode a mixed transactional body: {error}")
    })?;
    Ok((output, report))
}

fn rewrite_function_body(
    body: &wasmparser::FunctionBody<'_>,
    transaction_function: bool,
    rewrite_object_ops: bool,
    gc_type_info: &GcTypeInfo,
    root_lowering: &RootLowering,
    transaction_markers: &BTreeMap<u32, TransactionMarker>,
    index_remapper: &mut KotlinIndexRemapper,
    params: &[ParserValType],
    function_signatures: &BTreeMap<u32, FunctionSignature>,
    txref_get_function_indices: &BTreeSet<u32>,
    constructor_function_indices: &BTreeSet<u32>,
    current_param_requirements: &BTreeSet<u32>,
    txref_param_requirements: &BTreeMap<u32, BTreeSet<u32>>,
    marker_literals: &KotlinMarkerLiterals,
    report: &mut KotlinRewriteReport,
) -> Result<Function> {
    let local_types = local_types(body, params)?;
    let required_temps = required_temps(body, rewrite_object_ops, gc_type_info)?;
    let (mut local_decls, temp_locals) =
        local_decls_with_temps(index_remapper, body, &local_types, required_temps)?;
    let has_transaction = body.get_operators_reader()?.into_iter().any(|op| matches!(op, Ok(Operator::Call { function_index }) if transaction_markers.get(&function_index) == Some(&TransactionMarker::Begin)));
    let mut snapshots = Vec::new();
    // An i32 status (1 committed, 0 failed) and the failure's code.
    let (transaction_status, transaction_abort_code) = if has_transaction {
        let local = params.len() as u32 + local_decls.iter().map(|(count, _)| *count).sum::<u32>();
        local_decls.push((2, EncoderValType::I32));
        (Some(local), Some(local + 1))
    } else {
        (None, None)
    };
    if has_transaction {
        let first_snapshot =
            params.len() as u32 + local_decls.iter().map(|(count, _)| *count).sum::<u32>();
        for (ordinal, ty) in local_types.iter().enumerate() {
            let mut encoded = index_remapper.val_type(*ty)?;
            if let EncoderValType::Ref(reference) = &mut encoded {
                reference.nullable = true;
            }
            local_decls.push((1, encoded));
            snapshots.push((ordinal as u32, first_snapshot + ordinal as u32, *ty));
        }
    }
    let mut function = Function::new(local_decls);
    let mut value_stack = Vec::new();
    let mut local_values = initial_local_values(
        &local_types,
        params.len(),
        gc_type_info,
        current_param_requirements,
        false,
    );
    let mut control_frames = Vec::new();
    let mut reader = body.get_operators_reader()?;
    let mut operators = Vec::new();

    while !reader.eof() {
        operators.push(reader.read()?);
    }

    let mut index = 0usize;
    let mut control_depth = 0usize;
    let mut transaction_depth = None;
    let mut transaction_entry_values = None;
    let mut initialized_locals: BTreeSet<u32> = local_types
        .iter()
        .enumerate()
        .filter(|(ordinal, ty)| {
            *ordinal < params.len()
                || !matches!(ty, ParserValType::Ref(reference) if !reference.is_nullable())
        })
        .map(|(ordinal, _)| ordinal as u32)
        .collect();
    let mut initialization_frames = Vec::new();
    let mut transaction_snapshots = Vec::new();
    let mut transaction_entry_initialization = None;
    while index < operators.len() {
        if let Operator::Call { function_index } = operators[index] {
            if let Some(marker) = transaction_markers.get(&function_index) {
                match marker {
                    TransactionMarker::Begin => {
                        ensure!(
                            transaction_depth.is_none(),
                            "nested Kotlin transaction blocks are not supported yet"
                        );
                        ensure!(
                            value_stack.is_empty(),
                            "Kotlin transaction begin requires an empty operand stack"
                        );
                        transaction_snapshots = snapshots
                            .iter()
                            .copied()
                            .filter(|(local, _, _)| initialized_locals.contains(local))
                            .collect();
                        for (local, snapshot, _) in &transaction_snapshots {
                            function.instruction(&Instruction::LocalGet(*local));
                            function.instruction(&Instruction::LocalSet(*snapshot));
                        }
                        function.instruction(&Instruction::I32Const(1));
                        function.instruction(&Instruction::LocalSet(
                            transaction_status
                                .context("missing Kotlin transaction status local")?,
                        ));
                        function.instruction(&Instruction::TBlock(wasm_encoder::BlockType::Empty));
                        transaction_depth = Some(control_depth);
                        transaction_entry_values = Some(local_values.clone());
                        transaction_entry_initialization = Some(initialized_locals.clone());
                    }
                    TransactionMarker::End | TransactionMarker::EndResult => {
                        ensure!(
                            transaction_depth == Some(control_depth),
                            "unmatched Kotlin transaction end or unbalanced control flow"
                        );
                        ensure!(
                            value_stack.is_empty(),
                            "Kotlin transaction end requires an empty operand stack"
                        );
                        function.instruction(&Instruction::Else);
                        function.instruction(&Instruction::LocalSet(
                            transaction_abort_code
                                .context("missing Kotlin transaction abort code local")?,
                        ));
                        function.instruction(&Instruction::I32Const(0));
                        function.instruction(&Instruction::LocalSet(
                            transaction_status
                                .context("missing Kotlin transaction status local")?,
                        ));
                        for (local, snapshot, ty) in &transaction_snapshots {
                            function.instruction(&Instruction::LocalGet(*snapshot));
                            if matches!(ty, ParserValType::Ref(reference) if !reference.is_nullable())
                            {
                                if matches!(index_remapper.val_type(*ty)?, EncoderValType::Ref(reference) if reference.transactional)
                                {
                                    function.instruction(&Instruction::TRefAsNonNull);
                                } else {
                                    function.instruction(&Instruction::RefAsNonNull);
                                }
                            }
                            function.instruction(&Instruction::LocalSet(*local));
                        }
                        function.instruction(&Instruction::End);
                        local_values = merge_local_values(
                            transaction_entry_values
                                .take()
                                .as_ref()
                                .context("missing Kotlin transaction entry values")?,
                            &local_values,
                            &local_types,
                            gc_type_info,
                        );
                        transaction_depth = None;
                        initialized_locals = transaction_entry_initialization
                            .take()
                            .context("missing Kotlin transaction entry initialization")?;
                        if *marker == TransactionMarker::EndResult {
                            function.instruction(&Instruction::LocalGet(
                                transaction_status
                                    .context("missing Kotlin transaction status local")?,
                            ));
                            value_stack.push(StackValue::non_ref());
                        }
                    }
                    TransactionMarker::Abort => {
                        ensure!(
                            transaction_depth.is_some() || transaction_function,
                            "Kotlin transaction abort requires a transaction block"
                        );
                        value_stack.pop();
                        function.instruction(&Instruction::TFail);
                    }
                    TransactionMarker::AbortCode => {
                        ensure!(
                            transaction_depth.is_none(),
                            "Kotlin abort code is only readable after a transaction block ends"
                        );
                        function
                            .instruction(&Instruction::LocalGet(transaction_abort_code.context(
                            "Kotlin abort code requires a transaction block in the same function",
                        )?));
                        value_stack.push(StackValue::non_ref());
                    }
                }
                index += 1;
                continue;
            }
        }
        if let Some(depth) = transaction_depth {
            let internal_depth = control_depth - depth;
            match &operators[index] {
                Operator::Br { relative_depth }
                | Operator::BrIf { relative_depth }
                | Operator::BrOnNull { relative_depth }
                | Operator::BrOnNonNull { relative_depth }
                | Operator::BrOnCast { relative_depth, .. }
                | Operator::BrOnCastFail { relative_depth, .. } => {
                    ensure!(
                        (*relative_depth as usize) < internal_depth,
                        "Kotlin branch cannot bypass transaction end"
                    );
                }
                Operator::BrTable { targets } => {
                    ensure!(
                        (targets.default() as usize) < internal_depth,
                        "Kotlin branch cannot bypass transaction end"
                    );
                    for target in targets.targets() {
                        ensure!(
                            (target? as usize) < internal_depth,
                            "Kotlin branch cannot bypass transaction end"
                        );
                    }
                }
                Operator::Return
                | Operator::ReturnCall { .. }
                | Operator::ReturnCallIndirect { .. }
                | Operator::ReturnCallRef { .. } => {
                    bail!("Kotlin return cannot bypass transaction end")
                }
                Operator::TryTable { .. }
                | Operator::Try { .. }
                | Operator::ThrowRef
                | Operator::Rethrow { .. }
                | Operator::Delegate { .. } => bail!(
                    "exception handling inside Kotlin transaction blocks is not supported yet"
                ),
                _ => {}
            }
        }
        let transaction_context = transaction_function || transaction_depth.is_some();
        if let Operator::Call { function_index } = operators[index]
            && let Some(root) = root_lowering.initialized_imports.get(&function_index)
        {
            ensure!(
                transaction_context,
                "TxnPersistent initialization guard requires a transaction"
            );
            function.instruction(&Instruction::TGlobalGet {
                global_index: root.global_index,
            });
            function.instruction(&Instruction::TRefIsNull);
            function.instruction(&Instruction::I32Eqz);
            value_stack.push(StackValue::non_ref());
            index += 1;
            continue;
        }
        if let Some(marker) =
            match_inline_set_root_marker(&operators, index, &local_types, marker_literals)?
        {
            if let Some(root) = root_for_marker_type(root_lowering, marker.type_index)? {
                let value = local_values
                    .get(marker.value_local as usize)
                    .copied()
                    .unwrap_or_else(StackValue::non_ref);
                let mut validation = BoundaryValidation::Enforce;
                validate_root_value_boundary(root, value, gc_type_info, &mut validation)?;
                let unit_getter_index = root_lowering
                    .unit_getter_func
                    .context("Kotlin setRoot marker lowering requires kotlin.Unit_getInstance")?;
                let unit_getter = index_remapper.remap_function_index(unit_getter_index)?;
                function.instruction(&Instruction::LocalGet(marker.value_local));
                function.instruction(&Instruction::TGlobalSet {
                    global_index: root.global_index,
                });
                if index_remapper.is_transaction_function(unit_getter_index) {
                    function.instruction(&Instruction::TCall(unit_getter));
                } else {
                    function.instruction(&Instruction::Call(unit_getter));
                }
                value_stack.push(StackValue::non_ref());
                index = marker.next_index;
                continue;
            }
        }

        if let Some(marker) = match_inline_get_root_marker(&operators, index, marker_literals)?
            && let Some(root) = root_for_marker_type(root_lowering, marker.type_index)?
        {
            function.instruction(&Instruction::TGlobalGet {
                global_index: root.global_index,
            });
            value_stack.push(StackValue::ref_value(
                Some(root.type_index),
                RefProvenance::PersistentRef,
            ));
            index = marker.next_index;
            continue;
        }

        match operators[index] {
            Operator::Block { .. }
            | Operator::Loop { .. }
            | Operator::If { .. }
            | Operator::TryTable { .. } => {
                initialization_frames.push(initialized_locals.clone());
                control_depth += 1;
            }
            Operator::End => {
                ensure!(
                    transaction_depth.is_none_or(|depth| control_depth > depth),
                    "unterminated Kotlin transaction block"
                );
                control_depth = control_depth.saturating_sub(1);
                if let Some(entry) = initialization_frames.pop() {
                    initialized_locals = entry;
                }
            }
            Operator::Else => {
                ensure!(
                    transaction_depth.is_none_or(|depth| control_depth > depth),
                    "Kotlin else cannot bypass transaction end"
                );
                if let Some(entry) = initialization_frames.last() {
                    initialized_locals = entry.clone();
                }
            }
            Operator::LocalSet { local_index } | Operator::LocalTee { local_index } => {
                initialized_locals.insert(local_index);
            }
            _ => {}
        }
        let op = operators[index].clone();
        let transactional_equality = matches!(op, Operator::RefEq)
            && value_stack.iter().rev().take(2).any(|value| {
                value.type_index.is_some_and(|index| {
                    gc_type_info.is_transaction_struct(index)
                        || gc_type_info.is_transaction_array(index)
                })
            });
        if let Operator::Call { function_index } = op {
            if let Some(root) = root_lowering.get_imports.get(&function_index) {
                function.instruction(&Instruction::TGlobalGet {
                    global_index: root.global_index,
                });
                value_stack.push(StackValue::ref_value(
                    Some(root.type_index),
                    RefProvenance::PersistentRef,
                ));
                index += 1;
                continue;
            }
            if let Some(root) = root_lowering.set_imports.get(&function_index) {
                let value = value_stack.pop().unwrap_or_else(StackValue::non_ref);
                let mut validation = BoundaryValidation::Enforce;
                validate_root_value_boundary(root, value, gc_type_info, &mut validation)?;
                if let Some(type_index) = value.type_index
                    && type_index != root.type_index
                {
                    bail!(
                        "Kotlin setRoot marker for root {} consumed type index {type_index}, expected {}",
                        root.name,
                        root.type_index
                    );
                }
                let unit_getter_index = root_lowering
                    .unit_getter_func
                    .context("Kotlin setRoot marker lowering requires kotlin.Unit_getInstance")?;
                let unit_getter = index_remapper.remap_function_index(unit_getter_index)?;
                function.instruction(&Instruction::TGlobalSet {
                    global_index: root.global_index,
                });
                if index_remapper.is_transaction_function(unit_getter_index) {
                    function.instruction(&Instruction::TCall(unit_getter));
                } else {
                    function.instruction(&Instruction::Call(unit_getter));
                }
                value_stack.push(StackValue::non_ref());
                index += 1;
                continue;
            }
            if txref_get_function_indices.contains(&function_index) {
                update_stack_for_call(
                    function_signatures.get(&function_index),
                    gc_type_info,
                    &mut value_stack,
                    RefProvenance::TxnRefAllowed,
                    None,
                    constructor_function_indices,
                );
                if index_remapper.is_transaction_function(function_index) {
                    function.instruction(&Instruction::TCall(
                        index_remapper.remap_function_index(function_index)?,
                    ));
                } else {
                    function.instruction(
                        &index_remapper.instruction(Operator::Call { function_index })?,
                    );
                }
                index += 1;
                continue;
            }
        }
        let is_array_len = matches!(op, Operator::ArrayLen);
        let array_len_operand = if is_array_len {
            value_stack.pop().and_then(|value| value.type_index)
        } else {
            if rewrite_object_ops {
                let mut validation = BoundaryValidation::Enforce;
                validate_call_param_requirements(
                    &op,
                    gc_type_info,
                    &value_stack,
                    function_signatures,
                    txref_param_requirements,
                    &mut validation,
                )?;
                validate_persistent_boundaries_for_operator(
                    &op,
                    gc_type_info,
                    &value_stack,
                    &mut validation,
                )?;
            }
            update_value_stack_for_operator(
                &op,
                &local_types,
                &mut local_values,
                &mut control_frames,
                function_signatures,
                constructor_function_indices,
                gc_type_info,
                &mut value_stack,
            );
            None
        };
        match op {
            Operator::StructNew { struct_type_index }
                if !transaction_context
                    && index_remapper
                        .boxed_scalar_constructors
                        .contains_key(&struct_type_index) =>
            {
                function.instruction(&Instruction::TCall(
                    index_remapper.boxed_scalar_constructors[&struct_type_index].function_index,
                ));
                report.rewritten_object_ops += 1;
            }
            Operator::RefEq if transactional_equality || index_remapper.all_gc_transactional => {
                function.instruction(&Instruction::TRefEq);
            }
            Operator::Throw { .. } if transaction_depth.is_some() => {
                bail!("native Kotlin rewrite cannot encode transactional operator throw");
            }
            Operator::Call { function_index }
                if index_remapper.is_transaction_function(function_index) =>
            {
                function.instruction(&Instruction::TCall(
                    index_remapper.remap_function_index(function_index)?,
                ));
            }
            Operator::ReturnCall { function_index }
                if index_remapper.is_transaction_function(function_index) =>
            {
                function.instruction(&Instruction::ReturnTCall(
                    index_remapper.remap_function_index(function_index)?,
                ));
            }
            Operator::RefNull { hty }
                if (transaction_context || has_transaction)
                    && (matches!(
                        hty,
                        HeapType::Abstract {
                            ty: AbstractHeapType::None,
                            ..
                        }
                    ) || heap_type_index(hty).is_some_and(|index| {
                        index_remapper.persistent_type_indices.contains(&index)
                    })) =>
            {
                let heap_type = if matches!(
                    hty,
                    HeapType::Abstract {
                        ty: AbstractHeapType::None,
                        ..
                    }
                ) {
                    EncoderHeapType::Abstract {
                        shared: false,
                        ty: wasm_encoder::AbstractHeapType::TNone,
                    }
                } else {
                    index_remapper.heap_type(hty)?
                };
                function.instruction(&Instruction::TRefNull(heap_type));
            }
            Operator::StructNew { struct_type_index }
                if transaction_context && gc_type_info.is_transaction_struct(struct_type_index) =>
            {
                function.instruction(&Instruction::TStructNew(struct_type_index));
                report.rewritten_object_ops += 1;
            }
            Operator::StructNewDefault { struct_type_index }
                if transaction_context && gc_type_info.is_transaction_struct(struct_type_index) =>
            {
                function.instruction(&Instruction::TStructNewDefault(struct_type_index));
                report.rewritten_object_ops += 1;
            }
            Operator::ArrayNew { array_type_index }
                if transaction_context && gc_type_info.is_transaction_array(array_type_index) =>
            {
                function.instruction(&Instruction::TArrayNew(array_type_index));
                report.rewritten_object_ops += 1;
            }
            Operator::ArrayNewDefault { array_type_index }
                if transaction_context && gc_type_info.is_transaction_array(array_type_index) =>
            {
                function.instruction(&Instruction::TArrayNewDefault(array_type_index));
                report.rewritten_object_ops += 1;
            }
            Operator::ArrayNewFixed {
                array_type_index,
                array_size,
            } if transaction_context && gc_type_info.is_transaction_array(array_type_index) => {
                function.instruction(&Instruction::TArrayNewFixed {
                    array_type_index,
                    array_size,
                });
                report.rewritten_object_ops += 1;
            }
            Operator::StructGet {
                struct_type_index,
                field_index,
            } if rewrite_object_ops && gc_type_info.is_transaction_struct(struct_type_index) => {
                if !transaction_context
                    && let Some(accessor) = index_remapper.boxed_scalar_accessors.get(&(
                        struct_type_index,
                        field_index,
                        None,
                    ))
                {
                    function.instruction(&Instruction::TCall(accessor.function_index));
                } else {
                    function.instruction(&Instruction::TRefCastRead);
                    function.instruction(&Instruction::TStructGet {
                        struct_type_index,
                        field_index,
                    });
                }
                report.rewritten_object_ops += 1;
            }
            Operator::StructGetS {
                struct_type_index,
                field_index,
            } if rewrite_object_ops && gc_type_info.is_transaction_struct(struct_type_index) => {
                if !transaction_context
                    && let Some(accessor) = index_remapper.boxed_scalar_accessors.get(&(
                        struct_type_index,
                        field_index,
                        Some(true),
                    ))
                {
                    function.instruction(&Instruction::TCall(accessor.function_index));
                } else {
                    function.instruction(&Instruction::TRefCastRead);
                    function.instruction(&Instruction::TStructGetS {
                        struct_type_index,
                        field_index,
                    });
                }
                report.rewritten_object_ops += 1;
            }
            Operator::StructGetU {
                struct_type_index,
                field_index,
            } if rewrite_object_ops && gc_type_info.is_transaction_struct(struct_type_index) => {
                if !transaction_context
                    && let Some(accessor) = index_remapper.boxed_scalar_accessors.get(&(
                        struct_type_index,
                        field_index,
                        Some(false),
                    ))
                {
                    function.instruction(&Instruction::TCall(accessor.function_index));
                } else {
                    function.instruction(&Instruction::TRefCastRead);
                    function.instruction(&Instruction::TStructGetU {
                        struct_type_index,
                        field_index,
                    });
                }
                report.rewritten_object_ops += 1;
            }
            Operator::StructSet {
                struct_type_index,
                field_index,
            } if rewrite_object_ops && gc_type_info.is_transaction_struct(struct_type_index) => {
                let field_ty = *gc_type_info
                    .struct_fields
                    .get(&(struct_type_index, field_index))
                    .context("missing Kotlin rewrite struct field type")?;
                let value_temp = temp_locals
                    .values
                    .get(&field_ty)
                    .copied()
                    .context("missing Kotlin rewrite struct field temp local")?;
                function.instruction(&Instruction::LocalSet(value_temp));
                function.instruction(&Instruction::TRefCastWrite);
                function.instruction(&Instruction::LocalGet(value_temp));
                function.instruction(&Instruction::TStructSet {
                    struct_type_index,
                    field_index,
                });
                report.rewritten_object_ops += 1;
            }
            Operator::ArrayGet { array_type_index }
                if rewrite_object_ops && gc_type_info.is_transaction_array(array_type_index) =>
            {
                emit_array_read_prefix(&mut function, &temp_locals)?;
                function.instruction(&Instruction::TArrayGet(array_type_index));
                report.rewritten_object_ops += 1;
            }
            Operator::ArrayGetS { array_type_index }
                if rewrite_object_ops && gc_type_info.is_transaction_array(array_type_index) =>
            {
                emit_array_read_prefix(&mut function, &temp_locals)?;
                function.instruction(&Instruction::TArrayGetS(array_type_index));
                report.rewritten_object_ops += 1;
            }
            Operator::ArrayGetU { array_type_index }
                if rewrite_object_ops && gc_type_info.is_transaction_array(array_type_index) =>
            {
                emit_array_read_prefix(&mut function, &temp_locals)?;
                function.instruction(&Instruction::TArrayGetU(array_type_index));
                report.rewritten_object_ops += 1;
            }
            Operator::ArraySet { array_type_index }
                if rewrite_object_ops && gc_type_info.is_transaction_array(array_type_index) =>
            {
                let element_ty = *gc_type_info
                    .array_elements
                    .get(&array_type_index)
                    .context("missing Kotlin rewrite array element type")?;
                let value_temp = temp_locals
                    .values
                    .get(&element_ty)
                    .copied()
                    .context("missing Kotlin rewrite array element temp local")?;
                let index_temp = temp_locals
                    .i32
                    .context("missing Kotlin rewrite array index temp local")?;
                function.instruction(&Instruction::LocalSet(value_temp));
                function.instruction(&Instruction::LocalSet(index_temp));
                function.instruction(&Instruction::TRefCastWrite);
                function.instruction(&Instruction::LocalGet(index_temp));
                function.instruction(&Instruction::LocalGet(value_temp));
                function.instruction(&Instruction::TArraySet(array_type_index));
                report.rewritten_object_ops += 1;
            }
            Operator::ArrayCopy {
                array_type_index_dst,
                array_type_index_src,
            } if gc_type_info.is_transaction_array(array_type_index_dst)
                && gc_type_info.is_transaction_array(array_type_index_src) =>
            {
                let indices = temp_locals
                    .bulk_indices
                    .context("missing Kotlin bulk indices")?;
                let destination = temp_locals.bulk_arrays[&array_type_index_dst][0];
                let source = temp_locals.bulk_arrays[&array_type_index_src][1];
                function.instruction(&Instruction::LocalSet(indices[2]));
                function.instruction(&Instruction::LocalSet(indices[1]));
                function.instruction(&Instruction::LocalSet(source));
                function.instruction(&Instruction::LocalSet(indices[0]));
                function.instruction(&Instruction::LocalSet(destination));
                function.instruction(&Instruction::LocalGet(destination));
                function.instruction(&Instruction::TRefCastWrite);
                function.instruction(&Instruction::LocalGet(indices[0]));
                function.instruction(&Instruction::LocalGet(source));
                function.instruction(&Instruction::TRefCastRead);
                function.instruction(&Instruction::LocalGet(indices[1]));
                function.instruction(&Instruction::LocalGet(indices[2]));
                function.instruction(&Instruction::TArrayCopy {
                    array_type_index_dst,
                    array_type_index_src,
                });
                report.rewritten_object_ops += 1;
            }
            Operator::ArrayFill { array_type_index }
                if gc_type_info.is_transaction_array(array_type_index) =>
            {
                let indices = temp_locals
                    .bulk_indices
                    .context("missing Kotlin bulk indices")?;
                let value = temp_locals.values[&gc_type_info.array_elements[&array_type_index]];
                function.instruction(&Instruction::LocalSet(indices[2]));
                function.instruction(&Instruction::LocalSet(value));
                function.instruction(&Instruction::LocalSet(indices[0]));
                function.instruction(&Instruction::TRefCastWrite);
                function.instruction(&Instruction::LocalGet(indices[0]));
                function.instruction(&Instruction::LocalGet(value));
                function.instruction(&Instruction::LocalGet(indices[2]));
                function.instruction(&Instruction::TArrayFill(array_type_index));
                report.rewritten_object_ops += 1;
            }
            Operator::ArrayInitData {
                array_type_index,
                array_data_index,
            } if gc_type_info.is_transaction_array(array_type_index) => {
                let indices = temp_locals
                    .bulk_indices
                    .context("missing Kotlin bulk indices")?;
                function.instruction(&Instruction::LocalSet(indices[2]));
                function.instruction(&Instruction::LocalSet(indices[1]));
                function.instruction(&Instruction::LocalSet(indices[0]));
                function.instruction(&Instruction::TRefCastWrite);
                function.instruction(&Instruction::LocalGet(indices[0]));
                function.instruction(&Instruction::LocalGet(indices[1]));
                function.instruction(&Instruction::LocalGet(indices[2]));
                function.instruction(&Instruction::TArrayInitData {
                    array_type_index,
                    array_data_index: *index_remapper
                        .transactional_data_indices
                        .get(&array_data_index)
                        .context("missing native Kotlin array initialization data")?,
                });
                report.rewritten_object_ops += 1;
            }
            Operator::ArrayLen
                if rewrite_object_ops
                    && array_len_operand.is_some_and(|type_index| {
                        gc_type_info.is_transaction_array(type_index)
                    }) =>
            {
                function.instruction(&Instruction::TArrayLen);
                report.rewritten_object_ops += 1;
                value_stack.push(StackValue::non_ref());
            }
            _ => {
                function.instruction(&index_remapper.instruction(op)?);
                if is_array_len {
                    value_stack.push(StackValue::non_ref());
                }
            }
        }
        index += 1;
    }

    ensure!(
        transaction_depth.is_none(),
        "unterminated Kotlin transaction block"
    );
    Ok(function)
}

fn local_types(
    body: &wasmparser::FunctionBody<'_>,
    params: &[ParserValType],
) -> Result<Vec<ParserValType>> {
    let mut locals = params.to_vec();
    for local in body.get_locals_reader()? {
        let (count, ty) = local.context("failed to parse Kotlin rewrite local")?;
        for _ in 0..count {
            locals.push(ty);
        }
    }
    Ok(locals)
}

fn initial_local_values(
    local_types: &[ParserValType],
    param_count: usize,
    gc_type_info: &GcTypeInfo,
    required_params: &BTreeSet<u32>,
    track_param_sources: bool,
) -> Vec<StackValue> {
    local_types
        .iter()
        .copied()
        .enumerate()
        .map(|(index, ty)| {
            let mut value = stack_value_for_type(ty, gc_type_info);
            if index < param_count {
                let param_index = u32::try_from(index).unwrap_or(u32::MAX);
                if required_params.contains(&param_index)
                    && value.provenance != RefProvenance::NonRef
                {
                    value.provenance = RefProvenance::TxnRefAllowed;
                }
                if track_param_sources {
                    value = value.with_param_source(param_index);
                }
            }
            value
        })
        .collect()
}

fn required_temps(
    body: &wasmparser::FunctionBody<'_>,
    rewrite_object_ops: bool,
    gc_type_info: &GcTypeInfo,
) -> Result<RequiredTemps> {
    let mut temps = RequiredTemps::default();
    if !rewrite_object_ops {
        return Ok(temps);
    }

    let mut reader = body.get_operators_reader()?;
    while !reader.eof() {
        match reader.read()? {
            Operator::ArrayCopy {
                array_type_index_dst,
                array_type_index_src,
            } if gc_type_info.is_transaction_array(array_type_index_dst)
                && gc_type_info.is_transaction_array(array_type_index_src) =>
            {
                temps
                    .bulk_arrays
                    .extend([array_type_index_dst, array_type_index_src]);
            }
            Operator::ArrayFill { array_type_index }
                if gc_type_info.is_transaction_array(array_type_index) =>
            {
                temps.bulk_arrays.insert(array_type_index);
                temps
                    .values
                    .insert(gc_type_info.array_elements[&array_type_index]);
            }
            Operator::ArrayInitData {
                array_type_index, ..
            } if gc_type_info.is_transaction_array(array_type_index) => {
                temps.bulk_arrays.insert(array_type_index);
            }
            Operator::StructSet {
                struct_type_index,
                field_index,
            } if gc_type_info.is_transaction_struct(struct_type_index) => {
                temps.values.insert(
                    *gc_type_info
                        .struct_fields
                        .get(&(struct_type_index, field_index))
                        .context("missing Kotlin rewrite struct field type")?,
                );
            }
            Operator::ArrayGet { array_type_index }
            | Operator::ArrayGetS { array_type_index }
            | Operator::ArrayGetU { array_type_index }
                if gc_type_info.is_transaction_array(array_type_index) =>
            {
                temps.needs_i32 = true;
            }
            Operator::ArraySet { array_type_index }
                if gc_type_info.is_transaction_array(array_type_index) =>
            {
                temps.needs_i32 = true;
                temps.values.insert(
                    *gc_type_info
                        .array_elements
                        .get(&array_type_index)
                        .context("missing Kotlin rewrite array element type")?,
                );
            }
            _ => {}
        }
    }

    Ok(temps)
}

fn local_decls_with_temps(
    reencoder: &mut KotlinIndexRemapper,
    body: &wasmparser::FunctionBody<'_>,
    local_types: &[ParserValType],
    required_temps: RequiredTemps,
) -> Result<(Vec<(u32, EncoderValType)>, TempLocals)> {
    let mut local_decls = Vec::new();
    for local in body.get_locals_reader()? {
        let (count, ty) = local.context("failed to parse Kotlin rewrite local")?;
        local_decls.push((count, reencoder.val_type(ty)?));
    }

    let mut next_local = local_types.len() as u32;
    let mut temps = TempLocals::default();
    if !required_temps.bulk_arrays.is_empty() {
        temps.bulk_indices = Some([next_local, next_local + 1, next_local + 2]);
        local_decls.push((3, EncoderValType::I32));
        next_local += 3;
        for index in required_temps.bulk_arrays {
            temps
                .bulk_arrays
                .insert(index, [next_local, next_local + 1]);
            local_decls.push((
                2,
                EncoderValType::Ref(EncoderRefType {
                    nullable: true,
                    heap_type: EncoderHeapType::Concrete(index),
                    transactional: true,
                    transaction_permission: EncoderTransactionRefPermission::None,
                }),
            ));
            next_local += 2;
        }
    }

    if required_temps.needs_i32 {
        temps.i32 = Some(next_local);
        next_local += 1;
        local_decls.push((1, EncoderValType::I32));
    }

    for ty in required_temps.values {
        temps.values.insert(ty, next_local);
        next_local += 1;
        local_decls.push((1, reencoder.val_type(ty)?));
    }

    Ok((local_decls, temps))
}

fn emit_array_read_prefix(function: &mut Function, temp_locals: &TempLocals) -> Result<()> {
    let index_temp = temp_locals
        .i32
        .context("missing Kotlin rewrite array index temp local")?;
    function.instruction(&Instruction::LocalSet(index_temp));
    function.instruction(&Instruction::TRefCastRead);
    function.instruction(&Instruction::LocalGet(index_temp));
    Ok(())
}

struct SetRootMarker {
    next_index: usize,
    type_index: u32,
    value_local: u32,
}

struct GetRootMarker {
    next_index: usize,
    type_index: u32,
}

struct KotlinMarkerLiterals {
    root: BTreeSet<i32>,
    set_root: BTreeSet<i32>,
}

impl KotlinMarkerLiterals {
    fn new(input: &[u8]) -> Result<Self> {
        let mut root = BTreeSet::from([659]);
        let mut set_root = BTreeSet::from([658]);

        for (index, literal) in kotlin_latin1_string_pool(input)? {
            if literal.starts_with(KOTLIN_INLINE_ROOT_MARKER) {
                root.insert(index);
            }
            if literal.starts_with(KOTLIN_INLINE_SET_ROOT_MARKER) {
                set_root.insert(index);
            }
        }

        Ok(Self { root, set_root })
    }
}

fn kotlin_latin1_string_pool(input: &[u8]) -> Result<Vec<(i32, String)>> {
    let mut data_segments = Vec::new();
    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin string-pool payload")? {
            Payload::DataSection(section) => {
                for data in section {
                    let data = data.context("failed to parse Kotlin data segment")?;
                    if matches!(data.kind, DataKind::Passive) {
                        data_segments.push(data.data.to_vec());
                    }
                }
            }
            _ => {}
        }
    }

    if data_segments.len() < 2 {
        return Ok(Vec::new());
    }

    let strings = &data_segments[0];
    let address_and_lengths = &data_segments[1];
    let mut literals = Vec::new();
    for (index, slot) in address_and_lengths.chunks_exact(8).enumerate() {
        let encoded = u64::from_le_bytes(slot.try_into().unwrap());
        let start = (encoded & 0xffff_ffff) as usize;
        let len = (encoded >> 32) as usize;
        let Some(end) = start.checked_add(len) else {
            continue;
        };
        let Some(bytes) = strings.get(start..end) else {
            continue;
        };
        let literal = bytes
            .iter()
            .map(|byte| char::from(*byte))
            .collect::<String>();
        let Ok(index) = i32::try_from(index) else {
            break;
        };
        literals.push((index, literal));
    }

    Ok(literals)
}

// This recognizes the current Kotlin SDK inline root/setRoot throw-marker
// shape. Replace it with explicit SDK imports or compiler-emitted intrinsics
// once the Kotlin frontend contract is stabilized.
fn match_inline_set_root_marker(
    operators: &[Operator<'_>],
    index: usize,
    local_types: &[ParserValType],
    marker_literals: &KotlinMarkerLiterals,
) -> Result<Option<SetRootMarker>> {
    if !matches!(
        operators.get(index),
        Some(Operator::Block {
            blockty: BlockType::Type(_)
        })
    ) {
        return Ok(None);
    }
    let Some(end) = matching_block_end(operators, index) else {
        return Ok(None);
    };
    let body = &operators[index + 1..end];
    if !body_contains_i32_const_in(body, &marker_literals.set_root)
        || !body_ends_with_throw_unreachable(body)
    {
        return Ok(None);
    }

    let marker = body.windows(3).find_map(|window| match window {
        [
            Operator::LocalGet {
                local_index: source,
            },
            Operator::LocalSet {
                local_index: target,
            },
            Operator::I32Const { value },
        ] => {
            if !marker_literals.set_root.contains(value) {
                return None;
            }
            let source_type = local_type_index(local_types, *source)?;
            (local_type_index(local_types, *target) == Some(source_type)).then_some(SetRootMarker {
                next_index: end + 1,
                type_index: source_type,
                value_local: *source,
            })
        }
        _ => None,
    });

    Ok(marker)
}

fn match_inline_get_root_marker(
    operators: &[Operator<'_>],
    index: usize,
    marker_literals: &KotlinMarkerLiterals,
) -> Result<Option<GetRootMarker>> {
    let type_index = match operators.get(index) {
        Some(Operator::Block {
            blockty: BlockType::Type(ty),
        }) => module_ref_type_index(*ty),
        _ => None,
    };
    let Some(type_index) = type_index else {
        return Ok(None);
    };
    let Some(end) = matching_block_end(operators, index) else {
        return Ok(None);
    };
    let body = &operators[index + 1..end];
    if body_contains_i32_const_in(body, &marker_literals.root)
        && body_ends_with_throw_unreachable(body)
    {
        Ok(Some(GetRootMarker {
            next_index: end + 1,
            type_index,
        }))
    } else {
        Ok(None)
    }
}

fn root_for_marker_type<'a>(
    root_lowering: &'a RootLowering,
    type_index: u32,
) -> Result<Option<&'a RootGlobal>> {
    // Inline Kotlin root markers currently expose the root result/value type
    // but not a stable decoded root-name operand. Distinct root types can be
    // resolved; same-type roots fail loudly below.
    let matches = root_lowering
        .globals
        .iter()
        .filter(|root| root.type_index == type_index)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => Ok(None),
        [root] => Ok(Some(*root)),
        _ => {
            let names = matches
                .iter()
                .map(|root| root.name.as_str())
                .collect::<Vec<_>>();
            bail!(
                "ambiguous Kotlin root marker for type index {type_index}: roots {names:?}; use distinct root types or add explicit root marker imports"
            )
        }
    }
}

fn body_contains_i32_const_in(operators: &[Operator<'_>], values: &BTreeSet<i32>) -> bool {
    operators
        .iter()
        .any(|op| matches!(op, Operator::I32Const { value } if values.contains(value)))
}

fn body_ends_with_throw_unreachable(operators: &[Operator<'_>]) -> bool {
    operators.windows(3).any(|window| {
        matches!(
            window,
            [Operator::Throw { .. }, Operator::End, Operator::Unreachable]
        )
    })
}

fn matching_block_end(operators: &[Operator<'_>], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, op) in operators.iter().enumerate().skip(start + 1) {
        match op {
            Operator::Block { .. }
            | Operator::Loop { .. }
            | Operator::If { .. }
            | Operator::TryTable { .. }
            | Operator::Try { .. } => depth += 1,
            Operator::End => {
                if depth == 0 {
                    return Some(offset);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

fn validate_persistent_boundaries_for_operator(
    op: &Operator<'_>,
    gc_type_info: &GcTypeInfo,
    value_stack: &[StackValue],
    validation: &mut BoundaryValidation<'_>,
) -> Result<()> {
    match op {
        Operator::StructNew { struct_type_index } => validate_struct_constructor_boundary(
            *struct_type_index,
            gc_type_info,
            value_stack,
            validation,
        ),
        Operator::StructSet {
            struct_type_index,
            field_index,
        } => validate_struct_field_value_boundary(
            *struct_type_index,
            *field_index,
            value_stack
                .last()
                .copied()
                .unwrap_or_else(StackValue::non_ref),
            gc_type_info,
            validation,
        ),
        Operator::ArrayNew { array_type_index } => {
            let value = value_stack
                .iter()
                .rev()
                .nth(1)
                .copied()
                .unwrap_or_else(StackValue::non_ref);
            validate_array_element_value_boundary(
                *array_type_index,
                value,
                gc_type_info,
                validation,
            )
        }
        Operator::ArrayNewFixed {
            array_type_index,
            array_size,
        } => {
            if !array_requires_source_boundary(*array_type_index, gc_type_info) {
                return Ok(());
            }
            let array_size =
                usize::try_from(*array_size).context("Kotlin rewrite array size overflow")?;
            for value in value_stack.iter().rev().take(array_size).copied() {
                validate_array_element_value_boundary(
                    *array_type_index,
                    value,
                    gc_type_info,
                    validation,
                )?;
            }
            Ok(())
        }
        Operator::ArraySet { array_type_index } => {
            let value = value_stack
                .last()
                .copied()
                .unwrap_or_else(StackValue::non_ref);
            validate_array_element_value_boundary(
                *array_type_index,
                value,
                gc_type_info,
                validation,
            )
        }
        Operator::ArrayFill { array_type_index } => {
            let value = value_stack
                .iter()
                .rev()
                .nth(1)
                .copied()
                .unwrap_or_else(StackValue::non_ref);
            validate_array_element_value_boundary(
                *array_type_index,
                value,
                gc_type_info,
                validation,
            )
        }
        _ => Ok(()),
    }
}

fn validate_call_param_requirements(
    op: &Operator<'_>,
    gc_type_info: &GcTypeInfo,
    value_stack: &[StackValue],
    function_signatures: &BTreeMap<u32, FunctionSignature>,
    txref_param_requirements: &BTreeMap<u32, BTreeSet<u32>>,
    validation: &mut BoundaryValidation<'_>,
) -> Result<()> {
    let function_index = match op {
        Operator::Call { function_index } | Operator::ReturnCall { function_index } => {
            *function_index
        }
        _ => return Ok(()),
    };
    let Some(required_params) = txref_param_requirements.get(&function_index) else {
        return Ok(());
    };
    if required_params.is_empty() {
        return Ok(());
    }
    let signature = function_signatures
        .get(&function_index)
        .with_context(|| format!("missing Kotlin rewrite function signature {function_index}"))?;
    let arg_start = value_stack
        .len()
        .checked_sub(signature.params.len())
        .with_context(|| format!("Kotlin rewrite call stack underflow for function {function_index}: {} values for {} parameters", value_stack.len(), signature.params.len()))?;
    for param_index in required_params {
        let param_index =
            usize::try_from(*param_index).context("Kotlin rewrite parameter index overflow")?;
        let value = value_stack
            .get(arg_start + param_index)
            .copied()
            .unwrap_or_else(StackValue::non_ref);
        let expected_type_index = signature
            .params
            .get(param_index)
            .copied()
            .and_then(module_ref_type_index);
        validate_ref_value_boundary(
            &format!("call to function {function_index} parameter {param_index}"),
            value,
            expected_type_index,
            gc_type_info,
            validation,
        )?;
    }
    Ok(())
}

fn update_value_stack_for_operator(
    op: &Operator<'_>,
    local_types: &[ParserValType],
    local_values: &mut Vec<StackValue>,
    control_frames: &mut Vec<ProvenanceControlFrame>,
    function_signatures: &BTreeMap<u32, FunctionSignature>,
    constructor_function_indices: &BTreeSet<u32>,
    gc_type_info: &GcTypeInfo,
    value_stack: &mut Vec<StackValue>,
) {
    match op {
        Operator::Block { .. }
        | Operator::Loop { .. }
        | Operator::If { .. }
        | Operator::TryTable { .. } => {
            let blockty = match op {
                Operator::Block { blockty }
                | Operator::Loop { blockty }
                | Operator::If { blockty } => blockty,
                Operator::TryTable { try_table } => &try_table.ty,
                _ => unreachable!(),
            };
            let kind = match op {
                Operator::If { .. } => {
                    value_stack.pop();
                    ProvenanceControlKind::If
                }
                Operator::Loop { .. } => ProvenanceControlKind::Loop,
                _ => ProvenanceControlKind::Block,
            };
            control_frames.push(ProvenanceControlFrame {
                kind,
                entry_locals: local_values.clone(),
                then_locals: None,
                entry_stack: value_stack.clone(),
                result_type: match blockty {
                    BlockType::Type(ty) => Some(*ty),
                    _ => None,
                },
                then_result: None,
                unreachable: false,
            });
        }
        Operator::Else => {
            if let Some(frame) = control_frames.last_mut()
                && frame.kind == ProvenanceControlKind::If
            {
                frame.then_locals = Some(local_values.clone());
                if !frame.unreachable && frame.result_type.is_some() {
                    frame.then_result = value_stack.last().copied();
                }
                *value_stack = frame.entry_stack.clone();
                frame.unreachable = false;
                *local_values = frame.entry_locals.clone();
            } else {
                value_stack.clear();
                invalidate_ref_locals(local_values, local_types, gc_type_info);
            }
        }
        Operator::End => {
            if let Some(frame) = control_frames.pop() {
                let result = frame.result_type.map(|ty| {
                    let fallback = stack_value_for_type(ty, gc_type_info);
                    let current = if frame.unreachable {
                        frame.then_result.unwrap_or(fallback)
                    } else {
                        value_stack.last().copied().unwrap_or(fallback)
                    };
                    match frame.then_result {
                        Some(then) if !frame.unreachable => {
                            merge_stack_value(then, current, fallback)
                        }
                        _ => current,
                    }
                });
                *value_stack = frame.entry_stack;
                value_stack.extend(result);
                if frame.kind == ProvenanceControlKind::If {
                    let current_locals = local_values.clone();
                    *local_values = merge_local_values(
                        frame.then_locals.as_ref().unwrap_or(&frame.entry_locals),
                        &current_locals,
                        local_types,
                        gc_type_info,
                    );
                }
            } else {
                value_stack.clear();
            }
        }
        Operator::LocalGet { local_index } => {
            let value = local_values
                .get(*local_index as usize)
                .copied()
                .unwrap_or_else(StackValue::non_ref);
            value_stack.push(value);
        }
        Operator::Drop => {
            value_stack.pop();
        }
        Operator::LocalSet { local_index } => {
            let value = value_stack.pop().unwrap_or_else(StackValue::non_ref);
            ensure_local_value_capacity(local_values, local_types, *local_index, gc_type_info);
            if let Some(local) = local_values.get_mut(*local_index as usize) {
                *local = value;
            }
        }
        Operator::LocalTee { local_index } => {
            let value = value_stack
                .last()
                .copied()
                .unwrap_or_else(StackValue::non_ref);
            ensure_local_value_capacity(local_values, local_types, *local_index, gc_type_info);
            if let Some(local) = local_values.get_mut(*local_index as usize) {
                *local = value;
            }
        }
        Operator::GlobalGet { global_index } => {
            let value = gc_type_info
                .globals
                .get(global_index)
                .copied()
                .map(|ty| stack_value_for_type(ty, gc_type_info))
                .unwrap_or_else(|| StackValue::ref_value(None, RefProvenance::UnknownRef));
            value_stack.push(value);
        }
        Operator::GlobalSet { .. } => {
            value_stack.pop();
        }
        Operator::I32Const { .. }
        | Operator::I64Const { .. }
        | Operator::F32Const { .. }
        | Operator::F64Const { .. }
        | Operator::V128Const { .. } => {
            value_stack.push(StackValue::non_ref());
        }
        Operator::StructGet { .. } | Operator::StructGetS { .. } | Operator::StructGetU { .. } => {
            let (struct_type_index, field_index) = match op {
                Operator::StructGet {
                    struct_type_index,
                    field_index,
                }
                | Operator::StructGetS {
                    struct_type_index,
                    field_index,
                }
                | Operator::StructGetU {
                    struct_type_index,
                    field_index,
                } => (*struct_type_index, *field_index),
                _ => unreachable!(),
            };
            let receiver = value_stack.pop().unwrap_or_else(StackValue::non_ref);
            let field_ty = gc_type_info
                .struct_fields
                .get(&(struct_type_index, field_index))
                .copied();
            value_stack.push(stack_value_for_read_field(field_ty, receiver, gc_type_info));
        }
        Operator::StructSet { .. } => {
            pop_n(value_stack, 2);
        }
        Operator::StructNew { struct_type_index } => {
            let count = gc_type_info
                .struct_field_counts
                .get(struct_type_index)
                .copied()
                .unwrap_or(0);
            pop_n(value_stack, count);
            value_stack.push(stack_value_for_constructor(
                *struct_type_index,
                gc_type_info,
            ));
        }
        Operator::StructNewDefault { struct_type_index } => {
            value_stack.push(stack_value_for_constructor(
                *struct_type_index,
                gc_type_info,
            ));
        }
        Operator::ArrayGet { .. } | Operator::ArrayGetS { .. } | Operator::ArrayGetU { .. } => {
            let array_type_index = match op {
                Operator::ArrayGet { array_type_index }
                | Operator::ArrayGetS { array_type_index }
                | Operator::ArrayGetU { array_type_index } => *array_type_index,
                _ => unreachable!(),
            };
            let _index = value_stack.pop();
            let receiver = value_stack.pop().unwrap_or_else(StackValue::non_ref);
            let element_ty = gc_type_info.array_elements.get(&array_type_index).copied();
            value_stack.push(stack_value_for_read_field(
                element_ty,
                receiver,
                gc_type_info,
            ));
        }
        Operator::ArraySet { .. } => {
            pop_n(value_stack, 3);
        }
        Operator::ArrayNew { array_type_index } => {
            pop_n(value_stack, 2);
            value_stack.push(stack_value_for_constructor(*array_type_index, gc_type_info));
        }
        Operator::ArrayNewDefault { array_type_index } => {
            value_stack.pop();
            value_stack.push(stack_value_for_constructor(*array_type_index, gc_type_info));
        }
        Operator::ArrayNewFixed {
            array_type_index,
            array_size,
        } => {
            pop_n(
                value_stack,
                usize::try_from(*array_size).unwrap_or(usize::MAX),
            );
            value_stack.push(stack_value_for_constructor(*array_type_index, gc_type_info));
        }
        Operator::ArrayNewData {
            array_type_index, ..
        }
        | Operator::ArrayNewElem {
            array_type_index, ..
        } => {
            pop_n(value_stack, 2);
            value_stack.push(stack_value_for_constructor(*array_type_index, gc_type_info));
        }
        Operator::ArrayFill { .. } => {
            pop_n(value_stack, 4);
        }
        Operator::RefNull { hty } => {
            value_stack.push(StackValue::ref_value(
                heap_type_index(*hty),
                RefProvenance::NullRef,
            ));
        }
        Operator::RefAsNonNull => {}
        Operator::RefCastNonNull { hty } | Operator::RefCastNullable { hty } => {
            if let Some(value) = value_stack.last_mut() {
                value.type_index = heap_type_index(*hty);
            }
        }
        Operator::Nop => {}
        Operator::I32Add
        | Operator::I32Sub
        | Operator::I32Mul
        | Operator::I32DivS
        | Operator::I32DivU
        | Operator::I32RemS
        | Operator::I32RemU
        | Operator::I32And
        | Operator::I32Or
        | Operator::I32Xor
        | Operator::I32Shl
        | Operator::I32ShrS
        | Operator::I32ShrU
        | Operator::I32Rotl
        | Operator::I32Rotr
        | Operator::I64Sub
        | Operator::I64Add
        | Operator::I64Mul
        | Operator::I64DivS
        | Operator::I64DivU
        | Operator::I64RemS
        | Operator::I64RemU
        | Operator::I64And
        | Operator::I64Or
        | Operator::I64Xor
        | Operator::I64Shl
        | Operator::I64ShrS
        | Operator::I64ShrU
        | Operator::I64Rotl
        | Operator::I64Rotr
        | Operator::I64Eq
        | Operator::I64Ne
        | Operator::I64LtS
        | Operator::I64LtU
        | Operator::I64GtS
        | Operator::I64GtU
        | Operator::I64LeS
        | Operator::I64LeU
        | Operator::I64GeS
        | Operator::I64GeU
        | Operator::I32Eq
        | Operator::I32Ne
        | Operator::I32LtS
        | Operator::I32LtU
        | Operator::I32GtS
        | Operator::I32GtU
        | Operator::I32LeS
        | Operator::I32LeU
        | Operator::I32GeS
        | Operator::I32GeU
        | Operator::F32Add
        | Operator::F32Sub
        | Operator::F32Mul
        | Operator::F32Div
        | Operator::F32Min
        | Operator::F32Max
        | Operator::F32Copysign
        | Operator::F32Eq
        | Operator::F32Ne
        | Operator::F32Lt
        | Operator::F32Gt
        | Operator::F32Le
        | Operator::F32Ge
        | Operator::F64Add
        | Operator::F64Sub
        | Operator::F64Mul
        | Operator::F64Div
        | Operator::F64Min
        | Operator::F64Max
        | Operator::F64Copysign
        | Operator::F64Eq
        | Operator::F64Ne
        | Operator::F64Lt
        | Operator::F64Gt
        | Operator::F64Le
        | Operator::F64Ge
        | Operator::RefEq => {
            pop_n(value_stack, 2);
            value_stack.push(StackValue::non_ref());
        }
        Operator::RefIsNull
        | Operator::RefTestNonNull { .. }
        | Operator::RefTestNullable { .. }
        | Operator::I32Eqz
        | Operator::I64Eqz
        | Operator::I32Clz
        | Operator::I32Ctz
        | Operator::I32Popcnt
        | Operator::I64Clz
        | Operator::I64Ctz
        | Operator::I64Popcnt
        | Operator::F32Abs
        | Operator::F32Neg
        | Operator::F32Ceil
        | Operator::F32Floor
        | Operator::F32Trunc
        | Operator::F32Nearest
        | Operator::F32Sqrt
        | Operator::F64Abs
        | Operator::F64Neg
        | Operator::F64Ceil
        | Operator::F64Floor
        | Operator::F64Trunc
        | Operator::F64Nearest
        | Operator::F64Sqrt
        | Operator::I32WrapI64
        | Operator::I32TruncF32S
        | Operator::I32TruncF32U
        | Operator::I32TruncF64S
        | Operator::I32TruncF64U
        | Operator::I64ExtendI32S
        | Operator::I64ExtendI32U
        | Operator::I64TruncF32S
        | Operator::I64TruncF32U
        | Operator::I64TruncF64S
        | Operator::I64TruncF64U
        | Operator::F32ConvertI32S
        | Operator::F32ConvertI32U
        | Operator::F32ConvertI64S
        | Operator::F32ConvertI64U
        | Operator::F32DemoteF64
        | Operator::F64ConvertI32S
        | Operator::F64ConvertI32U
        | Operator::F64ConvertI64S
        | Operator::F64ConvertI64U
        | Operator::F64PromoteF32
        | Operator::I32ReinterpretF32
        | Operator::I64ReinterpretF64
        | Operator::F32ReinterpretI32
        | Operator::F64ReinterpretI64
        | Operator::I32Extend8S
        | Operator::I32Extend16S
        | Operator::I64Extend8S
        | Operator::I64Extend16S
        | Operator::I64Extend32S
        | Operator::I32TruncSatF32S
        | Operator::I32TruncSatF32U
        | Operator::I32TruncSatF64S
        | Operator::I32TruncSatF64U
        | Operator::I64TruncSatF32S
        | Operator::I64TruncSatF32U
        | Operator::I64TruncSatF64S
        | Operator::I64TruncSatF64U => {
            value_stack.pop();
            value_stack.push(StackValue::non_ref());
        }
        Operator::Call { function_index } => {
            update_stack_for_call(
                function_signatures.get(function_index),
                gc_type_info,
                value_stack,
                RefProvenance::UnknownRef,
                Some(*function_index),
                constructor_function_indices,
            );
        }
        Operator::CallRef { type_index } | Operator::CallIndirect { type_index, .. } => {
            value_stack.pop();
            update_stack_for_call(
                gc_type_info.function_types.get(type_index),
                gc_type_info,
                value_stack,
                RefProvenance::UnknownRef,
                None,
                constructor_function_indices,
            );
        }
        Operator::Br { .. } | Operator::BrIf { .. } | Operator::BrTable { .. } => {
            invalidate_ref_locals(local_values, local_types, gc_type_info);
            value_stack.clear();
        }
        Operator::Return
        | Operator::ReturnCall { .. }
        | Operator::ReturnCallIndirect { .. }
        | Operator::Unreachable
        | Operator::Throw { .. }
        | Operator::Rethrow { .. }
        | Operator::ThrowRef => {
            value_stack.clear();
            if let Some(frame) = control_frames.last_mut() {
                frame.unreachable = true;
            }
        }
        _ => {
            value_stack.clear();
        }
    }
}

fn pop_n<T>(stack: &mut Vec<T>, count: usize) {
    for _ in 0..count {
        stack.pop();
    }
}

fn ensure_local_value_capacity(
    local_values: &mut Vec<StackValue>,
    local_types: &[ParserValType],
    local_index: u32,
    gc_type_info: &GcTypeInfo,
) {
    while local_values.len() <= local_index as usize {
        let value = local_types
            .get(local_values.len())
            .copied()
            .map(|ty| stack_value_for_type(ty, gc_type_info))
            .unwrap_or_else(StackValue::non_ref);
        local_values.push(value);
    }
}

fn merge_local_values(
    left: &[StackValue],
    right: &[StackValue],
    local_types: &[ParserValType],
    gc_type_info: &GcTypeInfo,
) -> Vec<StackValue> {
    let len = left.len().max(right.len()).max(local_types.len());
    (0..len)
        .map(|index| {
            let fallback = local_types
                .get(index)
                .copied()
                .map(|ty| stack_value_for_type(ty, gc_type_info))
                .unwrap_or_else(StackValue::non_ref);
            let left = left.get(index).copied().unwrap_or(fallback);
            let right = right.get(index).copied().unwrap_or(fallback);
            merge_stack_value(left, right, fallback)
        })
        .collect()
}

fn merge_stack_value(left: StackValue, right: StackValue, fallback: StackValue) -> StackValue {
    if left == right {
        return left;
    }
    if fallback.provenance == RefProvenance::NonRef {
        return StackValue::non_ref();
    }
    StackValue::ref_value(
        fallback.type_index.or(left.type_index).or(right.type_index),
        RefProvenance::UnknownRef,
    )
}

fn invalidate_ref_locals(
    local_values: &mut [StackValue],
    local_types: &[ParserValType],
    gc_type_info: &GcTypeInfo,
) {
    for (index, local) in local_values.iter_mut().enumerate() {
        let fallback = local_types
            .get(index)
            .copied()
            .map(|ty| stack_value_for_type(ty, gc_type_info))
            .unwrap_or_else(StackValue::non_ref);
        if fallback.provenance != RefProvenance::NonRef || local.provenance != RefProvenance::NonRef
        {
            *local = StackValue::ref_value(
                fallback.type_index.or(local.type_index),
                RefProvenance::UnknownRef,
            );
        }
    }
}

fn update_stack_for_call(
    signature: Option<&FunctionSignature>,
    gc_type_info: &GcTypeInfo,
    value_stack: &mut Vec<StackValue>,
    ref_result_provenance: RefProvenance,
    function_index: Option<u32>,
    constructor_function_indices: &BTreeSet<u32>,
) {
    let Some(signature) = signature else {
        value_stack.clear();
        return;
    };
    let args = value_stack
        .len()
        .checked_sub(signature.params.len())
        .map(|start| value_stack[start..].to_vec())
        .unwrap_or_default();
    pop_n(value_stack, signature.params.len());
    for result in &signature.results {
        let mut value = stack_value_for_type(*result, gc_type_info);
        if value.provenance != RefProvenance::NonRef {
            value.provenance = ref_result_provenance;
            if function_index.is_some_and(|index| constructor_function_indices.contains(&index)) {
                if let Some(type_index) = value.type_index {
                    if let Some((receiver_index, _)) = signature
                        .params
                        .iter()
                        .enumerate()
                        .find(|(_, param)| module_ref_type_index(**param) == Some(type_index))
                    {
                        if let Some(receiver) = args.get(receiver_index) {
                            if matches!(
                                receiver.provenance,
                                RefProvenance::PersistentRef
                                    | RefProvenance::TxnRefAllowed
                                    | RefProvenance::TxnLocalCopyable
                            ) {
                                value.provenance = receiver.provenance;
                            } else if receiver.provenance == RefProvenance::NullRef
                                && is_declared_copyable_constructor_type(gc_type_info, type_index)
                            {
                                value.provenance = RefProvenance::TxnLocalCopyable;
                            }
                        }
                    }
                }
            }
        }
        value_stack.push(value);
    }
}

fn validate_root_value_boundary(
    root: &RootGlobal,
    value: StackValue,
    gc_type_info: &GcTypeInfo,
    validation: &mut BoundaryValidation<'_>,
) -> Result<()> {
    validate_ref_value_boundary(
        &format!("persistent root {}", root.name),
        value,
        Some(root.type_index),
        gc_type_info,
        validation,
    )
}

fn validate_struct_constructor_boundary(
    struct_type_index: u32,
    gc_type_info: &GcTypeInfo,
    value_stack: &[StackValue],
    validation: &mut BoundaryValidation<'_>,
) -> Result<()> {
    if !struct_requires_source_boundary(struct_type_index, gc_type_info) {
        return Ok(());
    }
    let fields = sidecar_struct_fields_for_boundary(struct_type_index, gc_type_info);
    if fields.is_empty() {
        return Ok(());
    }
    let count = *gc_type_info
        .struct_field_counts
        .get(&struct_type_index)
        .context("missing Kotlin rewrite struct field count")?;
    let values = value_stack.iter().rev().take(count).collect::<Vec<_>>();
    for (field_index, field) in fields {
        let offset = count
            .checked_sub(1 + field_index as usize)
            .context("Kotlin rewrite struct field index overflow")?;
        let value = values
            .get(offset)
            .copied()
            .copied()
            .unwrap_or_else(StackValue::non_ref);
        if field.kind == KotlinFieldKind::Ref {
            validate_ref_value_boundary(
                &field_boundary_context(struct_type_index, field_index, field, gc_type_info),
                value,
                expected_type_index_for_field(field, gc_type_info),
                gc_type_info,
                validation,
            )?;
        }
    }
    Ok(())
}

fn validate_struct_field_value_boundary(
    struct_type_index: u32,
    field_index: u32,
    value: StackValue,
    gc_type_info: &GcTypeInfo,
    validation: &mut BoundaryValidation<'_>,
) -> Result<()> {
    let Some(field) =
        sidecar_struct_field_for_boundary(struct_type_index, field_index, gc_type_info)
    else {
        return Ok(());
    };
    if field.kind != KotlinFieldKind::Ref {
        return Ok(());
    }
    validate_ref_value_boundary(
        &field_boundary_context(struct_type_index, field_index, field, gc_type_info),
        value,
        expected_type_index_for_field(field, gc_type_info),
        gc_type_info,
        validation,
    )
}

fn validate_array_element_value_boundary(
    array_type_index: u32,
    value: StackValue,
    gc_type_info: &GcTypeInfo,
    validation: &mut BoundaryValidation<'_>,
) -> Result<()> {
    let Some(element) = sidecar_array_element_for_boundary(array_type_index, gc_type_info) else {
        return Ok(());
    };
    if element.kind != KotlinFieldKind::Ref {
        return Ok(());
    }
    validate_ref_value_boundary(
        &format!(
            "persistent array {} element",
            type_name_for_index(array_type_index, gc_type_info)
                .unwrap_or_else(|| array_type_index.to_string())
        ),
        value,
        expected_type_index_for_field(element, gc_type_info),
        gc_type_info,
        validation,
    )
}

fn validate_ref_value_boundary(
    context: &str,
    value: StackValue,
    expected_type_index: Option<u32>,
    gc_type_info: &GcTypeInfo,
    validation: &mut BoundaryValidation<'_>,
) -> Result<()> {
    let inference = matches!(validation, BoundaryValidation::Infer { .. });
    if value.provenance == RefProvenance::NonRef {
        if inference {
            return Ok(());
        }
        if expected_type_index.is_some() {
            bail!("reference enters {context} without a supported concrete GC type");
        }
        return Ok(());
    }
    if value.provenance == RefProvenance::NullRef {
        return Ok(());
    }
    let Some(type_index) = value.type_index else {
        if inference {
            return Ok(());
        }
        bail!("reference enters {context} without a supported concrete GC type");
    };
    if !is_copyable_type(gc_type_info, type_index) {
        if inference {
            return Ok(());
        }
        bail!("{context} references non-copyable GC type index {type_index}");
    }
    if !value.provenance.can_enter_persistent_value()
        && let BoundaryValidation::Infer { required_params } = validation
        && let Some(param_index) = value.param_source
    {
        required_params.insert(param_index);
    }
    Ok(())
}

fn sidecar_struct_fields_for_boundary(
    struct_type_index: u32,
    gc_type_info: &GcTypeInfo,
) -> Vec<(u32, &KotlinField)> {
    gc_type_info
        .explicit_persistent_struct_fields
        .iter()
        .chain(gc_type_info.copyable_struct_fields.iter())
        .filter_map(|((type_index, field_index), field)| {
            (*type_index == struct_type_index).then_some((*field_index, field))
        })
        .collect()
}

fn sidecar_struct_field_for_boundary<'a>(
    struct_type_index: u32,
    field_index: u32,
    gc_type_info: &'a GcTypeInfo,
) -> Option<&'a KotlinField> {
    gc_type_info
        .explicit_persistent_struct_fields
        .get(&(struct_type_index, field_index))
        .or_else(|| {
            gc_type_info
                .copyable_struct_fields
                .get(&(struct_type_index, field_index))
        })
}

fn sidecar_array_element_for_boundary(
    array_type_index: u32,
    gc_type_info: &GcTypeInfo,
) -> Option<&KotlinField> {
    gc_type_info
        .explicit_persistent_array_elements
        .get(&array_type_index)
        .or_else(|| gc_type_info.copyable_array_elements.get(&array_type_index))
}

fn expected_type_index_for_field(field: &KotlinField, gc_type_info: &GcTypeInfo) -> Option<u32> {
    field
        .r#type
        .as_deref()
        .and_then(|name| gc_type_info.sidecar_type_indices.get(name).copied())
}

fn field_boundary_context(
    struct_type_index: u32,
    field_index: u32,
    field: &KotlinField,
    gc_type_info: &GcTypeInfo,
) -> String {
    let type_name = type_name_for_index(struct_type_index, gc_type_info)
        .unwrap_or_else(|| struct_type_index.to_string());
    let field_name = if field.name.is_empty() {
        field_index.to_string()
    } else {
        field.name.clone()
    };
    format!("persistent field {type_name}.{field_name}")
}

fn stack_value_for_read_field(
    ty: Option<ParserValType>,
    receiver: StackValue,
    gc_type_info: &GcTypeInfo,
) -> StackValue {
    let Some(ty) = ty else {
        return StackValue::non_ref();
    };
    let mut value = stack_value_for_type(ty, gc_type_info);
    if value.provenance != RefProvenance::NonRef {
        value.provenance = match receiver.provenance {
            RefProvenance::PersistentRef => RefProvenance::PersistentRef,
            RefProvenance::TxnRefAllowed => RefProvenance::TxnRefAllowed,
            RefProvenance::TxnLocalCopyable => RefProvenance::TxnLocalCopyable,
            _ => RefProvenance::OrdinaryRef,
        };
        value.param_source = receiver.param_source;
    }
    value
}

fn stack_value_for_constructor(type_index: u32, gc_type_info: &GcTypeInfo) -> StackValue {
    let provenance = if is_declared_copyable_constructor_type(gc_type_info, type_index) {
        RefProvenance::TxnLocalCopyable
    } else {
        RefProvenance::OrdinaryRef
    };
    StackValue::ref_value(Some(type_index), provenance)
}

fn stack_value_for_type(ty: ParserValType, gc_type_info: &GcTypeInfo) -> StackValue {
    let Some(type_index) = module_ref_type_index(ty) else {
        return StackValue::non_ref();
    };
    let provenance = if is_explicit_persistent_type(gc_type_info, type_index) {
        RefProvenance::PersistentRef
    } else {
        RefProvenance::OrdinaryRef
    };
    StackValue::ref_value(Some(type_index), provenance)
}

fn struct_requires_source_boundary(type_index: u32, gc_type_info: &GcTypeInfo) -> bool {
    gc_type_info
        .explicit_persistent
        .structs
        .contains(&type_index)
        || gc_type_info.copyable_type_indices.values().any(|index| {
            *index == type_index && gc_type_info.copyable.structs.contains(&type_index)
        })
}

fn array_requires_source_boundary(type_index: u32, gc_type_info: &GcTypeInfo) -> bool {
    gc_type_info
        .explicit_persistent
        .arrays
        .contains(&type_index)
        || gc_type_info
            .copyable_type_indices
            .values()
            .any(|index| *index == type_index && gc_type_info.copyable.arrays.contains(&type_index))
}

fn is_copyable_type(gc_type_info: &GcTypeInfo, type_index: u32) -> bool {
    gc_type_info.copyable.structs.contains(&type_index)
        || gc_type_info.copyable.arrays.contains(&type_index)
}

fn is_explicit_persistent_type(gc_type_info: &GcTypeInfo, type_index: u32) -> bool {
    gc_type_info
        .explicit_persistent
        .structs
        .contains(&type_index)
        || gc_type_info
            .explicit_persistent
            .arrays
            .contains(&type_index)
}

fn is_declared_copyable_constructor_type(gc_type_info: &GcTypeInfo, type_index: u32) -> bool {
    is_explicit_persistent_type(gc_type_info, type_index)
        || is_copyable_type(gc_type_info, type_index)
}

fn type_name_for_index(type_index: u32, gc_type_info: &GcTypeInfo) -> Option<String> {
    gc_type_info
        .sidecar_type_indices
        .iter()
        .find_map(|(name, index)| (*index == type_index).then_some(name.clone()))
}

fn module_ref_type_index(ty: ParserValType) -> Option<u32> {
    match ty {
        ParserValType::Ref(ref_type) => ref_type.type_index()?.unpack().as_module_index(),
        _ => None,
    }
}

fn local_type_index(local_types: &[ParserValType], local_index: u32) -> Option<u32> {
    local_types
        .get(local_index as usize)
        .copied()
        .and_then(module_ref_type_index)
}

fn heap_type_index(heap_type: wasmparser::HeapType) -> Option<u32> {
    match heap_type {
        wasmparser::HeapType::Concrete(index) | wasmparser::HeapType::Exact(index) => {
            index.as_module_index()
        }
        _ => None,
    }
}

fn reject_obsolete_transaction_metadata(input: &[u8]) -> Result<()> {
    for payload in Parser::new(0).parse_all(input) {
        if let Payload::CustomSection(section) =
            payload.context("failed to parse Kotlin rewrite custom sections")?
            && section.name() == OBSOLETE_TRANSACTION_OBJECTS_CUSTOM_SECTION
        {
            bail!("obsolete shisoft.transaction.objects metadata is not accepted");
        }
    }
    Ok(())
}

fn function_index_map(
    input: &[u8],
    stripped_function_imports: &BTreeSet<u32>,
) -> Result<Vec<Option<u32>>> {
    let mut function_index_map = Vec::new();
    let mut stripped_seen = BTreeSet::new();
    let mut next_new_function_index = 0u32;

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin rewrite function-index payload")? {
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import =
                        import.context("failed to parse Kotlin rewrite function import")?;
                    if !matches!(import.ty, TypeRef::Func(_) | TypeRef::FuncExact(_)) {
                        continue;
                    }

                    let old_function_index = u32::try_from(function_index_map.len())
                        .context("Kotlin rewrite function index overflow")?;
                    if stripped_function_imports.contains(&old_function_index) {
                        stripped_seen.insert(old_function_index);
                        function_index_map.push(None);
                    } else {
                        function_index_map.push(Some(next_new_function_index));
                        next_new_function_index = next_new_function_index
                            .checked_add(1)
                            .context("Kotlin rewrite function index overflow")?;
                    }
                }
            }
            Payload::FunctionSection(section) => {
                for type_index in section {
                    type_index.context("failed to parse Kotlin rewrite function type index")?;
                    function_index_map.push(Some(next_new_function_index));
                    next_new_function_index = next_new_function_index
                        .checked_add(1)
                        .context("Kotlin rewrite function index overflow")?;
                }
            }
            _ => {}
        }
    }

    ensure!(
        stripped_seen == *stripped_function_imports,
        "Kotlin marker import index set contained non-import function indices"
    );
    Ok(function_index_map)
}

fn rewrite_kotlin_import_section(
    index_remapper: &mut KotlinIndexRemapper,
    imports: &mut ImportSection,
    section: wasmparser::ImportSectionReader<'_>,
) -> Result<()> {
    let mut next_function_index = 0u32;

    for import in section.into_imports() {
        let import = import.context("failed to parse Kotlin rewrite import")?;
        if matches!(import.ty, TypeRef::Func(_) | TypeRef::FuncExact(_)) {
            let old_function_index = next_function_index;
            next_function_index = next_function_index
                .checked_add(1)
                .context("Kotlin rewrite function index overflow")?;
            if index_remapper.function_index_removed(old_function_index) {
                continue;
            }
            if index_remapper.is_transaction_function(old_function_index) {
                let source_type = match import.ty {
                    TypeRef::Func(type_index) | TypeRef::FuncExact(type_index) => type_index,
                    _ => unreachable!(),
                };
                let transaction_type = index_remapper.transaction_type_index(source_type)?;
                let entity = match import.ty {
                    TypeRef::FuncExact(_) => {
                        wasm_encoder::EntityType::FunctionExact(transaction_type)
                    }
                    _ => wasm_encoder::EntityType::Function(transaction_type),
                };
                imports.import(import.module, import.name, entity);
                continue;
            }
        }

        imports.import(
            import.module,
            import.name,
            index_remapper.entity_type(import.ty)?,
        );
    }

    Ok(())
}

fn explicit_root_marker_imports(
    input: &[u8],
    roots: &[RootGlobal],
    unit_getter_result: Option<ParserValType>,
) -> Result<(BTreeMap<u32, RootGlobal>, BTreeMap<u32, RootGlobal>)> {
    let signatures = function_type_signatures(input)?;
    let roots_by_name = roots
        .iter()
        .map(|root| (root.name.as_str(), root))
        .collect::<BTreeMap<_, _>>();
    let mut get_imports = BTreeMap::new();
    let mut set_imports = BTreeMap::new();
    let mut next_function_index = 0u32;

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin root marker import payload")? {
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import.context("failed to parse Kotlin root marker import")?;
                    let type_index = match import.ty {
                        TypeRef::Func(type_index) | TypeRef::FuncExact(type_index) => type_index,
                        _ => {
                            continue;
                        }
                    };
                    let function_index = next_function_index;
                    next_function_index = next_function_index
                        .checked_add(1)
                        .context("Kotlin root marker function index overflow")?;

                    let marker_kind = match import.module {
                        KOTLIN_ROOT_GET_IMPORT_MODULE => Some("get"),
                        KOTLIN_ROOT_SET_IMPORT_MODULE => Some("set"),
                        _ => None,
                    };
                    let Some(marker_kind) = marker_kind else {
                        continue;
                    };
                    let root = roots_by_name.get(import.name).with_context(|| {
                        format!(
                            "Kotlin root marker import {}.{} names unknown root",
                            import.module, import.name
                        )
                    })?;
                    let signature = signatures.get(&type_index).with_context(|| {
                        format!(
                            "Kotlin root marker import {}.{} uses unknown function type {type_index}",
                            import.module, import.name
                        )
                    })?;
                    match marker_kind {
                        "get" => {
                            ensure!(
                                signature.params.is_empty(),
                                "Kotlin root get marker {} must not have parameters",
                                import.name
                            );
                            ensure!(
                                signature.results.len() == 1,
                                "Kotlin root get marker {} must return one value",
                                import.name
                            );
                            ensure_marker_ref_type(
                                signature.results[0],
                                root,
                                "Kotlin root get marker",
                            )?;
                            if get_imports
                                .insert(function_index, (*root).clone())
                                .is_some()
                            {
                                bail!(
                                    "duplicate Kotlin root get marker function index {function_index}"
                                );
                            }
                        }
                        "set" => {
                            ensure!(
                                signature.params.len() == 1,
                                "Kotlin root set marker {} must have one parameter",
                                import.name
                            );
                            ensure!(
                                signature.results.len() == 1,
                                "Kotlin root set marker {} must return Kotlin Unit",
                                import.name
                            );
                            let unit_getter_result = unit_getter_result.with_context(|| {
                                format!(
                                    "Kotlin root set marker {} requires kotlin.Unit_getInstance",
                                    import.name
                                )
                            })?;
                            ensure!(
                                signature.results[0] == unit_getter_result,
                                "Kotlin root set marker {} must return kotlin.Unit_getInstance type",
                                import.name
                            );
                            ensure_marker_ref_type(
                                signature.params[0],
                                root,
                                "Kotlin root set marker",
                            )?;
                            if set_imports
                                .insert(function_index, (*root).clone())
                                .is_some()
                            {
                                bail!(
                                    "duplicate Kotlin root set marker function index {function_index}"
                                );
                            }
                        }
                        _ => unreachable!(),
                    }
                }
            }
            _ => {}
        }
    }

    Ok((get_imports, set_imports))
}

fn ensure_marker_ref_type(value_type: ParserValType, root: &RootGlobal, label: &str) -> Result<()> {
    let Some(type_index) = nullable_concrete_module_ref_type_index(value_type) else {
        bail!("{label} {} must use nullable concrete root ref", root.name);
    };
    ensure!(
        type_index == root.type_index,
        "{label} {} has type index {type_index}, expected {}",
        root.name,
        root.type_index
    );
    Ok(())
}

fn nullable_concrete_module_ref_type_index(ty: ParserValType) -> Option<u32> {
    let ParserValType::Ref(ref_type) = ty else {
        return None;
    };
    if !ref_type.is_nullable() || ref_type.is_exact_type_ref() {
        return None;
    }
    ref_type.type_index()?.unpack().as_module_index()
}

fn exported_function_names(input: &[u8]) -> Result<BTreeMap<String, u32>> {
    let mut exports = BTreeMap::new();

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin rewrite export payload")? {
            Payload::ExportSection(section) => {
                for export in section {
                    let export = export.context("failed to parse Kotlin rewrite export")?;
                    if matches!(export.kind, ExternalKind::Func | ExternalKind::FuncExact) {
                        exports.insert(export.name.to_string(), export.index);
                    }
                }
            }
            _ => {}
        }
    }

    Ok(exports)
}

fn transaction_function_indices(input: &[u8], sidecar: &KotlinSidecar) -> Result<BTreeSet<u32>> {
    let mut indices = BTreeSet::new();
    let exported_functions = exported_function_names(input)?;
    let function_name_entries = name_section_function_names(input)?;

    for name in &sidecar.transaction_functions {
        if let Some(index) = exported_functions.get(name) {
            indices.insert(*index);
            continue;
        }

        let matches = function_name_entries
            .iter()
            .filter_map(|(candidate, index)| (candidate == name).then_some(*index))
            .collect::<BTreeSet<_>>();
        match matches.len() {
            0 => bail!("transaction function {name} was not found"),
            1 => {
                indices.insert(*matches.iter().next().unwrap());
            }
            _ => bail!("ambiguous Kotlin rewrite function name {name}: {matches:?}"),
        };
    }

    Ok(indices)
}

fn transaction_call_closure_function_indices(
    input: &[u8],
    transaction_function_indices: &BTreeSet<u32>,
    imported_function_count: u32,
) -> Result<BTreeSet<u32>> {
    let call_edges = direct_local_call_edges(input, imported_function_count)?;
    function_call_closure(transaction_function_indices, &call_edges)
}

fn ordinary_shared_function_indices(input: &[u8]) -> Result<BTreeSet<u32>> {
    let mut indices = BTreeSet::new();
    let mut function_entries = exported_function_names(input)?
        .into_iter()
        .map(|(name, index)| (name, index))
        .collect::<Vec<_>>();
    function_entries.extend(name_section_function_names(input)?);

    for (name, index) in function_entries {
        if name.starts_with("kotlin.")
            || name.contains(".<init>")
            || name == "_initializeModule"
            || name == "_stringLiteralLatin1"
        {
            indices.insert(index);
        }
    }

    Ok(indices)
}

fn function_call_closure(
    seeds: &BTreeSet<u32>,
    call_edges: &BTreeMap<u32, BTreeSet<u32>>,
) -> Result<BTreeSet<u32>> {
    let mut closure = seeds.clone();
    let mut worklist = seeds.iter().copied().collect::<Vec<_>>();
    while let Some(function_index) = worklist.pop() {
        let Some(callees) = call_edges.get(&function_index) else {
            continue;
        };
        for callee in callees {
            if closure.insert(*callee) {
                worklist.push(*callee);
            }
        }
    }

    Ok(closure)
}

fn direct_local_call_edges(
    input: &[u8],
    imported_function_count: u32,
) -> Result<BTreeMap<u32, BTreeSet<u32>>> {
    let mut edges = BTreeMap::<u32, BTreeSet<u32>>::new();
    let mut next_defined_func = 0u32;

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin rewrite call graph payload")? {
            Payload::CodeSectionStart { range, .. } => {
                let body_bytes = input
                    .get(usize::try_from(range.start)?..usize::try_from(range.end)?)
                    .context("invalid Kotlin rewrite code section range")?;
                let reader = BinaryReader::new(body_bytes, range.start);
                let section = CodeSectionReader::new(reader)?;

                for body in section {
                    let body = body?;
                    let caller = imported_function_count
                        .checked_add(next_defined_func)
                        .context("Kotlin rewrite function index overflow")?;
                    let mut reader = body.get_operators_reader()?;
                    while !reader.eof() {
                        let function_index = match reader.read()? {
                            Operator::Call { function_index }
                            | Operator::ReturnCall { function_index } => function_index,
                            _ => continue,
                        };
                        if function_index >= imported_function_count {
                            edges.entry(caller).or_default().insert(function_index);
                        }
                    }
                    next_defined_func += 1;
                }
            }
            Payload::CodeSectionEntry(_) => {}
            _ => {}
        }
    }

    Ok(edges)
}

fn infer_txref_param_requirements(
    input: &[u8],
    imported_function_count: u32,
    defined_function_types: &[u32],
    func_type_params: &BTreeMap<u32, Vec<ParserValType>>,
    object_rewrite_function_indices: &BTreeSet<u32>,
    function_signatures: &BTreeMap<u32, FunctionSignature>,
    gc_type_info: &GcTypeInfo,
    root_lowering: &RootLowering,
    txref_get_function_indices: &BTreeSet<u32>,
    constructor_function_indices: &BTreeSet<u32>,
    marker_literals: &KotlinMarkerLiterals,
) -> Result<BTreeMap<u32, BTreeSet<u32>>> {
    let mut requirements = BTreeMap::<u32, BTreeSet<u32>>::new();

    loop {
        let mut changed = false;
        let mut next_defined_func = 0u32;

        for payload in Parser::new(0).parse_all(input) {
            match payload.context("failed to parse Kotlin TxRef requirement payload")? {
                Payload::CodeSectionStart { range, .. } => {
                    let body_bytes = input
                        .get(usize::try_from(range.start)?..usize::try_from(range.end)?)
                        .context("invalid Kotlin TxRef requirement code section range")?;
                    let reader = BinaryReader::new(body_bytes, range.start);
                    let section = CodeSectionReader::new(reader)?;

                    for body in section {
                        let body = body?;
                        let function_index = imported_function_count
                            .checked_add(next_defined_func)
                            .context("Kotlin TxRef requirement function index overflow")?;
                        if object_rewrite_function_indices.contains(&function_index)
                            || constructor_function_indices.contains(&function_index)
                        {
                            let type_index = *defined_function_types
                                .get(next_defined_func as usize)
                                .context("missing Kotlin TxRef requirement function type index")?;
                            let params = func_type_params
                                .get(&type_index)
                                .cloned()
                                .context("missing Kotlin TxRef requirement function parameters")?;
                            let current_requirements = requirements
                                .get(&function_index)
                                .cloned()
                                .unwrap_or_default();
                            let inferred = infer_function_body_txref_param_requirements(
                                &body,
                                &params,
                                &current_requirements,
                                &requirements,
                                function_signatures,
                                gc_type_info,
                                root_lowering,
                                txref_get_function_indices,
                                constructor_function_indices,
                                marker_literals,
                            )
                            .with_context(|| {
                                format!("Kotlin boundary inference function {function_index}")
                            })?;
                            let entry = requirements.entry(function_index).or_default();
                            for param_index in inferred {
                                changed |= entry.insert(param_index);
                            }
                        }
                        next_defined_func += 1;
                    }
                }
                Payload::CodeSectionEntry(_) => {}
                _ => {}
            }
        }

        if !changed {
            break;
        }
    }

    Ok(requirements)
}

fn infer_function_body_txref_param_requirements(
    body: &wasmparser::FunctionBody<'_>,
    params: &[ParserValType],
    current_param_requirements: &BTreeSet<u32>,
    txref_param_requirements: &BTreeMap<u32, BTreeSet<u32>>,
    function_signatures: &BTreeMap<u32, FunctionSignature>,
    gc_type_info: &GcTypeInfo,
    root_lowering: &RootLowering,
    txref_get_function_indices: &BTreeSet<u32>,
    constructor_function_indices: &BTreeSet<u32>,
    marker_literals: &KotlinMarkerLiterals,
) -> Result<BTreeSet<u32>> {
    let local_types = local_types(body, params)?;
    let mut local_values = initial_local_values(
        &local_types,
        params.len(),
        gc_type_info,
        current_param_requirements,
        true,
    );
    let mut control_frames = Vec::new();
    let mut value_stack = Vec::new();
    let mut inferred = BTreeSet::new();
    let mut reader = body.get_operators_reader()?;
    let mut operators = Vec::new();
    while !reader.eof() {
        operators.push(reader.read()?);
    }

    let mut index = 0usize;
    while index < operators.len() {
        if let Some(marker) =
            match_inline_set_root_marker(&operators, index, &local_types, marker_literals)?
        {
            if let Some(root) = root_for_marker_type(root_lowering, marker.type_index)? {
                let value = local_values
                    .get(marker.value_local as usize)
                    .copied()
                    .unwrap_or_else(StackValue::non_ref);
                let mut validation = BoundaryValidation::Infer {
                    required_params: &mut inferred,
                };
                validate_root_value_boundary(root, value, gc_type_info, &mut validation)?;
                index = marker.next_index;
                continue;
            }
        }

        if let Some(marker) = match_inline_get_root_marker(&operators, index, marker_literals)?
            && let Some(root) = root_for_marker_type(root_lowering, marker.type_index)?
        {
            value_stack.push(StackValue::ref_value(
                Some(root.type_index),
                RefProvenance::PersistentRef,
            ));
            index = marker.next_index;
            continue;
        }

        let op = operators[index].clone();
        if let Operator::Call { function_index } = op {
            if let Some(root) = root_lowering.get_imports.get(&function_index) {
                value_stack.push(StackValue::ref_value(
                    Some(root.type_index),
                    RefProvenance::PersistentRef,
                ));
                index += 1;
                continue;
            }
            if let Some(root) = root_lowering.set_imports.get(&function_index) {
                let value = value_stack.pop().unwrap_or_else(StackValue::non_ref);
                let mut validation = BoundaryValidation::Infer {
                    required_params: &mut inferred,
                };
                validate_root_value_boundary(root, value, gc_type_info, &mut validation)?;
                value_stack.push(StackValue::non_ref());
                index += 1;
                continue;
            }
            if txref_get_function_indices.contains(&function_index) {
                update_stack_for_call(
                    function_signatures.get(&function_index),
                    gc_type_info,
                    &mut value_stack,
                    RefProvenance::TxnRefAllowed,
                    None,
                    constructor_function_indices,
                );
                index += 1;
                continue;
            }
        }

        let is_array_len = matches!(op, Operator::ArrayLen);
        if is_array_len {
            value_stack.pop();
        } else {
            let mut validation = BoundaryValidation::Infer {
                required_params: &mut inferred,
            };
            validate_call_param_requirements(
                &op,
                gc_type_info,
                &value_stack,
                function_signatures,
                txref_param_requirements,
                &mut validation,
            )?;
            validate_persistent_boundaries_for_operator(
                &op,
                gc_type_info,
                &value_stack,
                &mut validation,
            )?;
            update_value_stack_for_operator(
                &op,
                &local_types,
                &mut local_values,
                &mut control_frames,
                function_signatures,
                constructor_function_indices,
                gc_type_info,
                &mut value_stack,
            );
        }
        index += 1;
    }

    Ok(inferred)
}

fn persistent_accessor_function_indices(
    input: &[u8],
    sidecar: &KotlinSidecar,
) -> Result<BTreeSet<u32>> {
    let mut accessor_names = BTreeSet::new();
    for persistent_type in &sidecar.persistent_types {
        if persistent_type.kind != KotlinPersistentKind::Struct {
            continue;
        }
        for field in &persistent_type.fields {
            accessor_names.insert(format!("{}.<get-{}>", persistent_type.name, field.name));
            accessor_names.insert(format!("{}.<set-{}>", persistent_type.name, field.name));
        }
    }

    let mut function_entries = exported_function_names(input)?
        .into_iter()
        .map(|(name, index)| (name, index))
        .collect::<Vec<_>>();
    function_entries.extend(name_section_function_names(input)?);

    let mut indices = BTreeSet::new();
    for accessor_name in accessor_names {
        let matches = function_entries
            .iter()
            .filter_map(|(name, index)| (name == &accessor_name).then_some(*index))
            .collect::<BTreeSet<_>>();
        match matches.len() {
            0 => {}
            1 => {
                indices.insert(*matches.iter().next().unwrap());
            }
            _ => bail!("ambiguous Kotlin rewrite persistent accessor {accessor_name}: {matches:?}"),
        }
    }

    Ok(indices)
}

fn imported_function_count(input: &[u8]) -> Result<u32> {
    let len = imported_function_type_indices(input)?.len();
    u32::try_from(len).context("Kotlin rewrite imported function count overflow")
}

fn imported_function_type_indices(input: &[u8]) -> Result<Vec<u32>> {
    let mut type_indices = Vec::new();

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin rewrite import payload")? {
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import.context("failed to parse Kotlin rewrite import")?;
                    match import.ty {
                        TypeRef::Func(type_index) | TypeRef::FuncExact(type_index) => {
                            type_indices.push(type_index);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    Ok(type_indices)
}

fn function_signature(input: &[u8], function_index: u32) -> Result<Option<FunctionSignature>> {
    let signatures = function_type_signatures(input)?;
    let imported_function_types = imported_function_type_indices(input)?;
    let imported_function_count = u32::try_from(imported_function_types.len())
        .context("Kotlin rewrite imported function count overflow")?;
    let type_index = if let Some(type_index) = imported_function_types.get(function_index as usize)
    {
        *type_index
    } else {
        let defined_index = function_index
            .checked_sub(imported_function_count)
            .context("Kotlin rewrite function index underflow")?;
        let defined_function_types = defined_function_type_indices(input)?;
        let Some(type_index) = defined_function_types.get(defined_index as usize) else {
            return Ok(None);
        };
        *type_index
    };

    Ok(signatures.get(&type_index).cloned())
}

fn transactional_global_count(input: &[u8]) -> Result<u32> {
    let mut count = 0u32;
    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin transactional globals")? {
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    if matches!(
                        import.context("failed to parse Kotlin import")?.ty,
                        TypeRef::TGlobal(_)
                    ) {
                        count = count
                            .checked_add(1)
                            .context("Kotlin tglobal count overflow")?;
                    }
                }
            }
            Payload::GlobalSection(section) => {
                for global in section {
                    if global
                        .context("failed to parse Kotlin global")?
                        .ty
                        .namespace
                        == wasmparser::EntityNamespace::Transactional
                    {
                        count = count
                            .checked_add(1)
                            .context("Kotlin tglobal count overflow")?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(count)
}

fn function_index_by_exact_name(input: &[u8], expected: &str) -> Result<Option<u32>> {
    let matches = function_indices_by_name(input, |name| name == expected)?;
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(*matches.iter().next().unwrap())),
        _ => bail!("ambiguous Kotlin rewrite function name {expected}: {matches:?}"),
    }
}

fn txref_get_function_indices(input: &[u8]) -> Result<BTreeSet<u32>> {
    function_indices_by_name(input, |name| {
        name == "twasm.get"
            || name == "twasm.TxRef.get"
            || name.ends_with(".TxRef.get")
            || name.ends_with("TxRef.<get-value>")
            || (name.contains("TxRef") && name.ends_with(".get"))
    })
}

fn kotlin_constructor_function_indices(input: &[u8]) -> Result<BTreeSet<u32>> {
    function_indices_by_name(input, |name| name.contains(".<init>"))
}

fn function_indices_by_name(
    input: &[u8],
    mut predicate: impl FnMut(&str) -> bool,
) -> Result<BTreeSet<u32>> {
    let mut function_entries = exported_function_names(input)?
        .into_iter()
        .map(|(name, index)| (name, index))
        .collect::<Vec<_>>();
    function_entries.extend(name_section_function_names(input)?);

    Ok(function_entries
        .iter()
        .filter_map(|(name, index)| predicate(name).then_some(*index))
        .collect())
}

fn root_marker_function_indices(
    input: &[u8],
    root_lowering: &RootLowering,
    imported_function_count: u32,
    func_type_params: &BTreeMap<u32, Vec<ParserValType>>,
    defined_function_types: &[u32],
    marker_literals: &KotlinMarkerLiterals,
) -> Result<BTreeMap<u32, RootMarkerUses>> {
    let mut indices = BTreeMap::new();
    if root_lowering.globals.is_empty() {
        return Ok(indices);
    }
    let mut next_defined_func = 0u32;

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin rewrite root marker payload")? {
            Payload::CodeSectionStart { range, .. } => {
                let body_bytes = input
                    .get(usize::try_from(range.start)?..usize::try_from(range.end)?)
                    .context("invalid Kotlin rewrite code section range")?;
                let reader = BinaryReader::new(body_bytes, range.start);
                let section = CodeSectionReader::new(reader)?;

                for body in section {
                    let body = body?;
                    let function_index = imported_function_count + next_defined_func;
                    let type_index = *defined_function_types
                        .get(next_defined_func as usize)
                        .context("missing Kotlin rewrite function type index")?;
                    let params = func_type_params
                        .get(&type_index)
                        .cloned()
                        .context("missing Kotlin rewrite function type parameters")?;
                    let uses =
                        function_root_marker_uses(&body, &params, root_lowering, marker_literals)?;
                    if uses.any() {
                        indices.insert(function_index, uses);
                    }
                    next_defined_func += 1;
                }
            }
            Payload::CodeSectionEntry(_) => {}
            _ => {}
        }
    }

    Ok(indices)
}

#[derive(Clone, Copy, Default)]
struct RootMarkerUses {
    get: bool,
    set: bool,
}

impl RootMarkerUses {
    fn any(self) -> bool {
        self.get || self.set
    }
}

fn function_root_marker_uses(
    body: &wasmparser::FunctionBody<'_>,
    params: &[ParserValType],
    root_lowering: &RootLowering,
    marker_literals: &KotlinMarkerLiterals,
) -> Result<RootMarkerUses> {
    let local_types = local_types(body, params)?;
    let mut reader = body.get_operators_reader()?;
    let mut operators = Vec::new();
    while !reader.eof() {
        operators.push(reader.read()?);
    }

    let mut uses = RootMarkerUses::default();
    for index in 0..operators.len() {
        if let Some(Operator::Call { function_index }) = operators.get(index) {
            if root_lowering.get_imports.contains_key(function_index) {
                uses.get = true;
            }
            if root_lowering.set_imports.contains_key(function_index) {
                uses.set = true;
            }
        }
        if let Some(marker) =
            match_inline_set_root_marker(&operators, index, &local_types, marker_literals)?
        {
            if root_for_marker_type(root_lowering, marker.type_index)?.is_some() {
                uses.set = true;
            }
        }
        if let Some(marker) = match_inline_get_root_marker(&operators, index, marker_literals)?
            && root_for_marker_type(root_lowering, marker.type_index)?.is_some()
        {
            uses.get = true;
        }
    }
    Ok(uses)
}

fn function_type_params(input: &[u8]) -> Result<BTreeMap<u32, Vec<ParserValType>>> {
    Ok(function_type_signatures(input)?
        .into_iter()
        .map(|(type_index, signature)| (type_index, signature.params))
        .collect())
}

fn module_type_count(input: &[u8]) -> Result<u32> {
    let mut count = 0u32;
    for payload in Parser::new(0).parse_all(input) {
        if let Payload::TypeSection(section) =
            payload.context("failed to parse Kotlin rewrite type count")?
        {
            for group in section {
                let group = group.context("failed to parse Kotlin rewrite type group")?;
                let len = u32::try_from(group.types().len())
                    .context("Kotlin rewrite type count overflow")?;
                count = count
                    .checked_add(len)
                    .context("Kotlin rewrite type count overflow")?;
            }
        }
    }
    Ok(count)
}

fn val_type_references_any(ty: ParserValType, types: &BTreeSet<u32>) -> bool {
    let ParserValType::Ref(ty) = ty else {
        return false;
    };
    heap_type_index(ty.heap_type()).is_some_and(|index| types.contains(&index))
}

fn operator_gc_type(op: &Operator<'_>) -> Option<u32> {
    match *op {
        Operator::ArrayCopy {
            array_type_index_dst,
            ..
        } => Some(array_type_index_dst),
        Operator::StructNew { struct_type_index }
        | Operator::StructNewDefault { struct_type_index }
        | Operator::StructGet {
            struct_type_index, ..
        }
        | Operator::StructGetS {
            struct_type_index, ..
        }
        | Operator::StructGetU {
            struct_type_index, ..
        }
        | Operator::StructSet {
            struct_type_index, ..
        } => Some(struct_type_index),
        Operator::ArrayNew { array_type_index }
        | Operator::ArrayNewDefault { array_type_index }
        | Operator::ArrayNewFixed {
            array_type_index, ..
        }
        | Operator::ArrayNewData {
            array_type_index, ..
        }
        | Operator::ArrayNewElem {
            array_type_index, ..
        }
        | Operator::ArrayGet { array_type_index }
        | Operator::ArrayGetS { array_type_index }
        | Operator::ArrayGetU { array_type_index }
        | Operator::ArraySet { array_type_index }
        | Operator::ArrayFill { array_type_index }
        | Operator::ArrayInitData {
            array_type_index, ..
        }
        | Operator::ArrayInitElem {
            array_type_index, ..
        } => Some(array_type_index),
        Operator::RefNull { hty } => heap_type_index(hty),
        _ => None,
    }
}

fn native_kotlin_closure(
    input: &[u8],
    imported_function_count: u32,
    mut functions: BTreeSet<u32>,
    mut gc_types: BTreeSet<u32>,
    function_types: &[u32],
    type_signatures: &BTreeMap<u32, FunctionSignature>,
    inline_transaction_functions: &BTreeSet<u32>,
) -> Result<(BTreeSet<u32>, BTreeSet<u32>)> {
    // A transaction function can publish an ordinary WasmGC graph through an
    // ordinary-reference tglobal, in which case the runtime promotes the graph
    // at the transaction boundary. Only turn the function's GC operations into
    // native transaction-object operations when metadata already selected at
    // least one GC type for native persistence.
    let expand_gc_type_closure = !gc_types.is_empty();
    functions.retain(|index| !inline_transaction_functions.contains(index));
    loop {
        let old_function_len = functions.len();
        let old_type_len = gc_types.len();

        if expand_gc_type_closure {
            for function in functions.clone() {
                if let Some(signature) = function_types
                    .get(function as usize)
                    .and_then(|index| type_signatures.get(index))
                {
                    for ty in signature.params.iter().chain(signature.results.iter()) {
                        if let ParserValType::Ref(ty) = ty
                            && let Some(index) = heap_type_index(ty.heap_type())
                        {
                            gc_types.insert(index);
                        }
                    }
                }
            }
        }

        let mut next_defined = 0u32;
        for payload in Parser::new(0).parse_all(input) {
            let Payload::CodeSectionEntry(body) =
                payload.context("failed to parse native Kotlin closure")?
            else {
                continue;
            };
            let function = imported_function_count
                .checked_add(next_defined)
                .context("Kotlin function index overflow")?;
            next_defined = next_defined
                .checked_add(1)
                .context("Kotlin function index overflow")?;
            let mut reader = body.get_operators_reader()?;
            while !reader.eof() {
                let op = reader.read()?;
                if functions.contains(&function) {
                    match op {
                        Operator::Call { function_index }
                        | Operator::ReturnCall { function_index } => {
                            functions.insert(function_index);
                        }
                        _ => {}
                    }
                    if expand_gc_type_closure && let Some(index) = operator_gc_type(&op) {
                        gc_types.insert(index);
                    }
                }
                if expand_gc_type_closure
                    && operator_gc_type(&op).is_some_and(|index| gc_types.contains(&index))
                {
                    if !inline_transaction_functions.contains(&function) {
                        functions.insert(function);
                    }
                }
            }
        }

        for (function, type_index) in function_types.iter().copied().enumerate() {
            let Some(signature) = type_signatures.get(&type_index) else {
                continue;
            };
            if signature
                .params
                .iter()
                .chain(signature.results.iter())
                .any(|ty| val_type_references_any(*ty, &gc_types))
            {
                let function = u32::try_from(function).context("Kotlin function index overflow")?;
                if !inline_transaction_functions.contains(&function) {
                    functions.insert(function);
                }
            }
        }

        if functions.len() == old_function_len && gc_types.len() == old_type_len {
            return Ok((functions, gc_types));
        }
    }
}

fn persistent_operation_function_indices(
    input: &[u8],
    imported_function_count: u32,
    persistent_types: &BTreeSet<u32>,
) -> Result<BTreeSet<u32>> {
    let mut functions = BTreeSet::new();
    let mut next_defined = 0u32;
    for payload in Parser::new(0).parse_all(input) {
        let Payload::CodeSectionEntry(body) =
            payload.context("failed to parse Kotlin persistent operation scan")?
        else {
            continue;
        };
        let function = imported_function_count
            .checked_add(next_defined)
            .context("Kotlin function index overflow")?;
        next_defined = next_defined
            .checked_add(1)
            .context("Kotlin function index overflow")?;
        let mut reader = body.get_operators_reader()?;
        while !reader.eof() {
            let persistent = match reader.read()? {
                Operator::StructNew { struct_type_index }
                | Operator::StructNewDefault { struct_type_index }
                | Operator::StructGet {
                    struct_type_index, ..
                }
                | Operator::StructGetS {
                    struct_type_index, ..
                }
                | Operator::StructGetU {
                    struct_type_index, ..
                }
                | Operator::StructSet {
                    struct_type_index, ..
                } => persistent_types.contains(&struct_type_index),
                Operator::ArrayCopy {
                    array_type_index_dst,
                    array_type_index_src,
                } => {
                    persistent_types.contains(&array_type_index_dst)
                        || persistent_types.contains(&array_type_index_src)
                }
                Operator::ArrayNew { array_type_index }
                | Operator::ArrayNewDefault { array_type_index }
                | Operator::ArrayNewFixed {
                    array_type_index, ..
                }
                | Operator::ArrayNewData {
                    array_type_index, ..
                }
                | Operator::ArrayNewElem {
                    array_type_index, ..
                }
                | Operator::ArrayGet { array_type_index }
                | Operator::ArrayGetS { array_type_index }
                | Operator::ArrayGetU { array_type_index }
                | Operator::ArraySet { array_type_index }
                | Operator::ArrayFill { array_type_index }
                | Operator::ArrayInitData {
                    array_type_index, ..
                }
                | Operator::ArrayInitElem {
                    array_type_index, ..
                } => persistent_types.contains(&array_type_index),
                Operator::RefNull { hty } => {
                    heap_type_index(hty).is_some_and(|index| persistent_types.contains(&index))
                }
                _ => false,
            };
            if persistent {
                functions.insert(function);
                break;
            }
        }
    }
    Ok(functions)
}

fn function_type_signatures(input: &[u8]) -> Result<BTreeMap<u32, FunctionSignature>> {
    let mut signatures = BTreeMap::new();
    let mut next_type_index = 0u32;

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin rewrite type payload")? {
            Payload::TypeSection(section) => {
                for group in section {
                    let group = group.context("failed to parse Kotlin rewrite type group")?;
                    for ty in group.into_types() {
                        if let CompositeInnerType::Func(func) = ty.composite_type.inner {
                            signatures.insert(
                                next_type_index,
                                FunctionSignature {
                                    params: func.params().to_vec(),
                                    results: func.results().to_vec(),
                                },
                            );
                        }
                        next_type_index += 1;
                    }
                }
            }
            _ => {}
        }
    }

    Ok(signatures)
}

fn function_signatures_by_index(input: &[u8]) -> Result<BTreeMap<u32, FunctionSignature>> {
    let type_signatures = function_type_signatures(input)?;
    let mut function_signatures = BTreeMap::new();
    for (function_index, type_index) in imported_function_type_indices(input)?
        .into_iter()
        .chain(defined_function_type_indices(input)?.into_iter())
        .enumerate()
    {
        if let Some(signature) = type_signatures.get(&type_index).cloned() {
            function_signatures.insert(
                u32::try_from(function_index).context("Kotlin rewrite function index overflow")?,
                signature,
            );
        }
    }
    Ok(function_signatures)
}

fn defined_function_type_indices(input: &[u8]) -> Result<Vec<u32>> {
    let mut type_indices = Vec::new();

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin rewrite function payload")? {
            Payload::FunctionSection(section) => {
                for type_index in section {
                    type_indices.push(
                        type_index.context("failed to parse Kotlin rewrite function type index")?,
                    );
                }
            }
            _ => {}
        }
    }

    Ok(type_indices)
}

fn gc_type_info(input: &[u8], sidecar: &KotlinSidecar) -> Result<GcTypeInfo> {
    let mut gc_type_indices = Vec::new();
    let mut info = GcTypeInfo::default();
    let mut next_type_index = 0u32;
    let type_names = name_section_type_names(input)?;
    info.struct_field_names = name_section_field_names(input)?;

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin rewrite type payload")? {
            Payload::TypeSection(section) => {
                for group in section {
                    let group = group.context("failed to parse Kotlin rewrite type group")?;
                    for ty in group.into_types() {
                        match ty.composite_type.inner {
                            CompositeInnerType::Struct(struct_ty) => {
                                info.struct_field_counts
                                    .insert(next_type_index, struct_ty.fields.len());
                                for (field_index, field) in struct_ty.fields.iter().enumerate() {
                                    info.struct_field_storage.insert(
                                        (next_type_index, field_index as u32),
                                        field.element_type,
                                    );
                                    info.struct_fields.insert(
                                        (next_type_index, field_index as u32),
                                        field.element_type.unpack(),
                                    );
                                }
                                gc_type_indices
                                    .push((next_type_index, KotlinPersistentKind::Struct));
                            }
                            CompositeInnerType::Array(array_ty) => {
                                info.array_element_storage
                                    .insert(next_type_index, array_ty.0.element_type);
                                info.array_elements
                                    .insert(next_type_index, array_ty.0.element_type.unpack());
                                gc_type_indices
                                    .push((next_type_index, KotlinPersistentKind::Array));
                            }
                            CompositeInnerType::Func(func_ty) => {
                                info.function_types.insert(
                                    next_type_index,
                                    FunctionSignature {
                                        params: func_ty.params().to_vec(),
                                        results: func_ty.results().to_vec(),
                                    },
                                );
                            }
                            _ => {}
                        }
                        next_type_index += 1;
                    }
                }
            }
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import.context("failed to parse Kotlin rewrite import")?;
                    if let TypeRef::Global(global) = import.ty {
                        let global_index = u32::try_from(info.globals.len())
                            .context("Kotlin rewrite global index overflow")?;
                        info.globals.insert(global_index, global.content_type);
                    }
                }
            }
            Payload::GlobalSection(section) => {
                for global in section {
                    let global = global.context("failed to parse Kotlin rewrite global")?;
                    let global_index = u32::try_from(info.globals.len())
                        .context("Kotlin rewrite global index overflow")?;
                    info.globals.insert(global_index, global.ty.content_type);
                }
            }
            _ => {}
        }
    }

    if sidecar.gc_wasm.capture == KotlinGcWasmCapture::AllModuleGcTypes {
        for (name, indices) in &type_names {
            let denied = kotlin_type_denied(name, &sidecar.gc_wasm.deny_types);
            let gc_indices = indices
                .iter()
                .copied()
                .filter(|type_index| gc_type_kind(&info, *type_index).is_some())
                .collect::<Vec<_>>();
            if gc_indices.len() == 1 {
                info.module_type_indices.insert(name.clone(), gc_indices[0]);
            }
            for type_index in gc_indices {
                if denied {
                    info.denied_type_indices.insert(type_index);
                    continue;
                }
                match gc_type_kind(&info, type_index).context("missing Kotlin rewrite GC kind")? {
                    KotlinPersistentKind::Struct => {
                        info.persistent.structs.insert(type_index);
                    }
                    KotlinPersistentKind::Array => {
                        info.persistent.arrays.insert(type_index);
                    }
                }
            }
        }

        for (type_index, kind) in &gc_type_indices {
            if info.denied_type_indices.contains(type_index) {
                continue;
            }
            match kind {
                KotlinPersistentKind::Struct => {
                    info.persistent.structs.insert(*type_index);
                }
                KotlinPersistentKind::Array => {
                    info.persistent.arrays.insert(*type_index);
                }
            }
        }
    }

    let mut mapped_type_indices = BTreeSet::new();
    let mut fallback_ordinal = 0usize;
    for persistent_type in &sidecar.persistent_types {
        let (type_index, actual_kind) = if let Some(type_index) =
            info.module_type_indices.get(&persistent_type.name).copied()
        {
            ensure_type_not_denied(
                &info,
                &sidecar.gc_wasm.deny_types,
                &persistent_type.name,
                type_index,
                &format!("persistent type {}", persistent_type.name),
            )?;
            let actual_kind = gc_type_kind(&info, type_index)
                .context("named persistent type did not map to a GC type")?;
            let gc_position = gc_type_indices
                .iter()
                .position(|(candidate, _)| *candidate == type_index)
                .context("named persistent type did not map to a GC type")?;
            fallback_ordinal = fallback_ordinal.max(gc_position + 1);
            (type_index, actual_kind)
        } else if let Some(type_indices) = type_names.get(&persistent_type.name) {
            let gc_indices = type_indices
                .iter()
                .copied()
                .filter(|type_index| gc_type_kind(&info, *type_index).is_some())
                .collect::<BTreeSet<_>>();
            if gc_indices.len() > 1 {
                bail!(
                    "ambiguous Kotlin rewrite type name {}: {:?}",
                    persistent_type.name,
                    gc_indices
                );
            }
            let Some(type_index) = gc_indices.iter().next().copied() else {
                bail!(
                    "persistent type {} maps to non-GC type",
                    persistent_type.name
                );
            };
            ensure_type_not_denied(
                &info,
                &sidecar.gc_wasm.deny_types,
                &persistent_type.name,
                type_index,
                &format!("persistent type {}", persistent_type.name),
            )?;
            let actual_kind = gc_type_kind(&info, type_index)
                .context("named persistent type did not map to a GC type")?;
            let gc_position = gc_type_indices
                .iter()
                .position(|(candidate, _)| *candidate == type_index)
                .context("named persistent type did not map to a GC type")?;
            fallback_ordinal = fallback_ordinal.max(gc_position + 1);
            (type_index, actual_kind)
        } else {
            while gc_type_indices
                .get(fallback_ordinal)
                .is_some_and(|(candidate, _)| {
                    mapped_type_indices.contains(candidate)
                        || info.denied_type_indices.contains(candidate)
                })
            {
                fallback_ordinal += 1;
            }
            let Some((type_index, actual_kind)) = gc_type_indices.get(fallback_ordinal).copied()
            else {
                bail!(
                    "persistent type {} could not be mapped",
                    persistent_type.name
                );
            };
            fallback_ordinal += 1;
            (type_index, actual_kind)
        };

        if !mapped_type_indices.insert(type_index) {
            bail!(
                "persistent type {} maps to duplicate GC type index {}",
                persistent_type.name,
                type_index
            );
        }

        if actual_kind != persistent_type.kind {
            bail!(
                "persistent type {} expected {:?} at GC type index {}, found {:?}",
                persistent_type.name,
                persistent_type.kind,
                type_index,
                actual_kind
            );
        }

        info.sidecar_type_indices
            .insert(persistent_type.name.clone(), type_index);

        match persistent_type.kind {
            KotlinPersistentKind::Struct => {
                info.persistent.structs.insert(type_index);
                info.explicit_persistent.structs.insert(type_index);
                info.copyable.structs.insert(type_index);
            }
            KotlinPersistentKind::Array => {
                info.persistent.arrays.insert(type_index);
                info.explicit_persistent.arrays.insert(type_index);
                info.copyable.arrays.insert(type_index);
            }
        }
    }

    for copyable_type in &sidecar.copyable_types {
        ensure_runtime_type_mapping(
            &mut info,
            &type_names,
            &sidecar.gc_wasm.deny_types,
            &copyable_type.name,
            &format!("copyable type {}", copyable_type.name),
        )?;
        let type_index = info.sidecar_type_indices[&copyable_type.name];
        let actual_kind = gc_type_kind(&info, type_index)
            .context("named copyable type did not map to a GC type")?;
        if actual_kind != copyable_type.kind {
            bail!(
                "copyable type {} expected {:?} at GC type index {}, found {:?}",
                copyable_type.name,
                copyable_type.kind,
                type_index,
                actual_kind
            );
        }
        info.copyable_type_indices
            .insert(copyable_type.name.clone(), type_index);
        match copyable_type.kind {
            KotlinPersistentKind::Struct => {
                info.copyable.structs.insert(type_index);
            }
            KotlinPersistentKind::Array => {
                info.copyable.arrays.insert(type_index);
            }
        }
    }

    for root in &sidecar.roots {
        ensure_runtime_type_mapping(
            &mut info,
            &type_names,
            &sidecar.gc_wasm.deny_types,
            &root.r#type,
            &format!("Kotlin root {}", root.name),
        )?;
    }
    for persistent_type in &sidecar.persistent_types {
        for field in persistent_type
            .fields
            .iter()
            .chain(persistent_type.element.iter())
        {
            let Some(target_name) = field.r#type.as_deref() else {
                continue;
            };
            ensure_runtime_type_mapping(
                &mut info,
                &type_names,
                &sidecar.gc_wasm.deny_types,
                target_name,
                &format!(
                    "persistent type {} field {}",
                    persistent_type.name, field.name
                ),
            )?;
        }
    }
    for copyable_type in &sidecar.copyable_types {
        for field in copyable_type
            .fields
            .iter()
            .chain(copyable_type.element.iter())
        {
            let Some(target_name) = field.r#type.as_deref() else {
                continue;
            };
            ensure_runtime_type_mapping(
                &mut info,
                &type_names,
                &sidecar.gc_wasm.deny_types,
                target_name,
                &format!(
                    "copyable type {} field {} references denied type {}",
                    copyable_type.name, field.name, target_name
                ),
            )?;
        }
    }

    mark_builtin_copyable_types(&mut info);

    for persistent_type in &sidecar.persistent_types {
        let type_index = info.sidecar_type_indices[&persistent_type.name];
        validate_persistent_type_shape(type_index, persistent_type, &info)?;
        record_sidecar_boundary_fields(type_index, persistent_type, true, &mut info)?;
    }
    for copyable_type in &sidecar.copyable_types {
        let type_index = info.copyable_type_indices[&copyable_type.name];
        let persistent_like = copyable_as_persistent_type(copyable_type);
        validate_persistent_type_shape(type_index, &persistent_like, &info)?;
        record_copyable_boundary_fields(type_index, copyable_type, &mut info)?;
    }

    Ok(info)
}

fn gc_type_kind(info: &GcTypeInfo, type_index: u32) -> Option<KotlinPersistentKind> {
    if info.struct_field_counts.contains_key(&type_index) {
        Some(KotlinPersistentKind::Struct)
    } else if info.array_element_storage.contains_key(&type_index) {
        Some(KotlinPersistentKind::Array)
    } else {
        None
    }
}

fn ensure_runtime_type_mapping(
    info: &mut GcTypeInfo,
    type_names: &BTreeMap<String, BTreeSet<u32>>,
    deny_types: &[String],
    type_name: &str,
    context: &str,
) -> Result<()> {
    if let Some(type_index) = info.sidecar_type_indices.get(type_name).copied() {
        ensure_type_not_denied(info, deny_types, type_name, type_index, context)?;
        return Ok(());
    }

    let gc_indices = type_names
        .get(type_name)
        .into_iter()
        .flatten()
        .copied()
        .filter(|type_index| gc_type_kind(info, *type_index).is_some())
        .collect::<BTreeSet<_>>();

    if gc_indices.is_empty() {
        bail!("{context} has unmapped type {type_name}");
    }
    if kotlin_type_denied(type_name, deny_types)
        || gc_indices
            .iter()
            .any(|type_index| info.denied_type_indices.contains(type_index))
    {
        bail!("{context} uses denied Kotlin GC type {type_name}");
    }
    if gc_indices.len() != 1 {
        bail!(
            "{context} has ambiguous runtime GC type {type_name}: {:?}",
            gc_indices
        );
    }

    info.sidecar_type_indices
        .insert(type_name.to_string(), *gc_indices.iter().next().unwrap());
    Ok(())
}

fn ensure_type_not_denied(
    info: &GcTypeInfo,
    deny_types: &[String],
    type_name: &str,
    type_index: u32,
    context: &str,
) -> Result<()> {
    if kotlin_type_denied(type_name, deny_types) || info.denied_type_indices.contains(&type_index) {
        bail!("{context} uses denied Kotlin GC type {type_name}");
    }
    Ok(())
}

fn kotlin_type_denied(name: &str, deny_types: &[String]) -> bool {
    deny_types.iter().any(|pattern| {
        pattern.strip_suffix(".*").is_some_and(|prefix| {
            name == prefix
                || name
                    .strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.starts_with('.'))
        }) || pattern == name
    })
}

fn mark_builtin_copyable_types(info: &mut GcTypeInfo) {
    let builtin_indices = info
        .sidecar_type_indices
        .iter()
        .filter_map(|(name, type_index)| {
            is_builtin_copyable_type_name(name).then_some((*type_index, name.clone()))
        })
        .collect::<Vec<_>>();
    for (type_index, _name) in builtin_indices {
        match gc_type_kind(info, type_index) {
            Some(KotlinPersistentKind::Struct) => {
                info.copyable.structs.insert(type_index);
            }
            Some(KotlinPersistentKind::Array) => {
                info.copyable.arrays.insert(type_index);
            }
            None => {}
        }
    }
}

fn is_builtin_copyable_type_name(name: &str) -> bool {
    matches!(
        name,
        "kotlin.String"
            | "String"
            | "kotlin.Boolean"
            | "kotlin.Byte"
            | "kotlin.Short"
            | "kotlin.Int"
            | "kotlin.Long"
            | "kotlin.Float"
            | "kotlin.Double"
            | "kotlin.Char"
            | "kotlin.Unit"
    )
}

fn name_section_function_names(input: &[u8]) -> Result<Vec<(String, u32)>> {
    name_section_index_names(input, NameSectionIndexKind::Function)
}

fn name_section_type_names(input: &[u8]) -> Result<BTreeMap<String, BTreeSet<u32>>> {
    let mut names = BTreeMap::<String, BTreeSet<u32>>::new();
    for (name, index) in name_section_index_names(input, NameSectionIndexKind::Type)? {
        names.entry(name).or_default().insert(index);
    }
    Ok(names)
}

fn name_section_field_names(input: &[u8]) -> Result<BTreeMap<(u32, String), BTreeSet<u32>>> {
    let mut names = BTreeMap::<(u32, String), BTreeSet<u32>>::new();

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin rewrite field-name payload")? {
            Payload::CustomSection(section) => {
                let KnownCustom::Name(name_section) = section.as_known() else {
                    continue;
                };
                for subsection in name_section {
                    let subsection = subsection
                        .context("failed to parse Kotlin rewrite field-name subsection")?;
                    let Name::Field(indirect_map) = subsection else {
                        continue;
                    };
                    for indirect in indirect_map {
                        let indirect = indirect
                            .context("failed to parse Kotlin rewrite field-name type entry")?;
                        for naming in indirect.names {
                            let naming = naming
                                .context("failed to parse Kotlin rewrite field-name entry")?;
                            names
                                .entry((indirect.index, naming.name.to_string()))
                                .or_default()
                                .insert(naming.index);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Ok(names)
}

#[derive(Clone, Copy)]
enum NameSectionIndexKind {
    Function,
    Type,
}

fn name_section_index_names(
    input: &[u8],
    kind: NameSectionIndexKind,
) -> Result<Vec<(String, u32)>> {
    let mut names = Vec::new();

    for payload in Parser::new(0).parse_all(input) {
        match payload.context("failed to parse Kotlin rewrite name payload")? {
            Payload::CustomSection(section) => {
                let KnownCustom::Name(name_section) = section.as_known() else {
                    continue;
                };
                for subsection in name_section {
                    let subsection =
                        subsection.context("failed to parse Kotlin rewrite name subsection")?;
                    match (kind, subsection) {
                        (NameSectionIndexKind::Function, Name::Function(map))
                        | (NameSectionIndexKind::Type, Name::Type(map)) => {
                            for naming in map {
                                let naming = naming.context(
                                    "failed to parse Kotlin rewrite name subsection entry",
                                )?;
                                names.push((naming.name.to_string(), naming.index));
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    Ok(names)
}

fn validate_persistent_type_shape(
    type_index: u32,
    persistent_type: &KotlinPersistentType,
    info: &GcTypeInfo,
) -> Result<()> {
    match persistent_type.kind {
        KotlinPersistentKind::Struct => {
            let has_named_fields = info
                .struct_field_names
                .keys()
                .any(|(named_type_index, _)| *named_type_index == type_index);
            if !has_named_fields {
                let actual_count = *info
                    .struct_field_counts
                    .get(&type_index)
                    .context("missing Kotlin rewrite struct field count")?;
                if actual_count != persistent_type.fields.len() {
                    bail!(
                        "persistent type {} field count mismatch: sidecar has {}, WasmGC type has {}",
                        persistent_type.name,
                        persistent_type.fields.len(),
                        actual_count
                    );
                }
            } else {
                let actual_count = *info
                    .struct_field_counts
                    .get(&type_index)
                    .context("missing Kotlin rewrite struct field count")?;
                let named_count = info
                    .struct_field_names
                    .keys()
                    .filter(|(named_type_index, _)| *named_type_index == type_index)
                    .count();
                if named_count != actual_count {
                    bail!(
                        "persistent type {} has unnamed non-runtime WasmGC fields",
                        persistent_type.name
                    );
                }
                let sidecar_fields = persistent_type
                    .fields
                    .iter()
                    .map(|field| field.name.as_str())
                    .collect::<BTreeSet<_>>();
                for ((_, field_name), _) in info
                    .struct_field_names
                    .iter()
                    .filter(|((named_type_index, _), _)| *named_type_index == type_index)
                {
                    if KOTLIN_RUNTIME_STRUCT_FIELDS.contains(&field_name.as_str()) {
                        continue;
                    }
                    if !sidecar_fields.contains(field_name.as_str()) {
                        bail!(
                            "persistent type {} missing persistent field {} in sidecar",
                            persistent_type.name,
                            field_name
                        );
                    }
                }
            }

            for (ordinal, field) in persistent_type.fields.iter().enumerate() {
                let field_index = if has_named_fields {
                    let field_indices = info
                        .struct_field_names
                        .get(&(type_index, field.name.clone()))
                        .with_context(|| {
                            format!(
                                "persistent type {} field {} was not found in WasmGC field names",
                                persistent_type.name, field.name
                            )
                        })?;
                    if field_indices.len() != 1 {
                        bail!(
                            "ambiguous Kotlin rewrite field name {} on persistent type {}: {:?}",
                            field.name,
                            persistent_type.name,
                            field_indices
                        );
                    }
                    *field_indices.iter().next().unwrap()
                } else {
                    u32::try_from(ordinal).context("Kotlin sidecar field ordinal overflow")?
                };
                let actual = *info
                    .struct_field_storage
                    .get(&(type_index, field_index))
                    .context("missing Kotlin rewrite struct field type")?;
                validate_sidecar_field_type(
                    actual,
                    field,
                    &format!(
                        "persistent type {} field {}",
                        persistent_type.name, field.name
                    ),
                    info,
                )?;
            }
        }
        KotlinPersistentKind::Array => {
            let actual = *info
                .array_element_storage
                .get(&type_index)
                .context("missing Kotlin rewrite array element type")?;
            let element = persistent_type
                .element
                .as_ref()
                .context("array sidecar element was not validated")?;
            validate_sidecar_field_type(
                actual,
                element,
                &format!("persistent type {} element", persistent_type.name),
                info,
            )?;
        }
    }

    Ok(())
}

fn record_sidecar_boundary_fields(
    type_index: u32,
    persistent_type: &KotlinPersistentType,
    explicit_persistent: bool,
    info: &mut GcTypeInfo,
) -> Result<()> {
    match persistent_type.kind {
        KotlinPersistentKind::Struct => {
            let fields = sidecar_struct_field_indices(type_index, &persistent_type.fields, info)?;
            for (field_index, field) in fields {
                if explicit_persistent {
                    info.explicit_persistent_struct_fields
                        .insert((type_index, field_index), field.clone());
                } else {
                    info.copyable_struct_fields
                        .insert((type_index, field_index), field.clone());
                }
            }
        }
        KotlinPersistentKind::Array => {
            let Some(element) = persistent_type.element.clone() else {
                return Ok(());
            };
            if explicit_persistent {
                info.explicit_persistent_array_elements
                    .insert(type_index, element);
            } else {
                info.copyable_array_elements.insert(type_index, element);
            }
        }
    }
    Ok(())
}

fn record_copyable_boundary_fields(
    type_index: u32,
    copyable_type: &KotlinCopyableType,
    info: &mut GcTypeInfo,
) -> Result<()> {
    let persistent_like = copyable_as_persistent_type(copyable_type);
    record_sidecar_boundary_fields(type_index, &persistent_like, false, info)
}

fn copyable_as_persistent_type(copyable_type: &KotlinCopyableType) -> KotlinPersistentType {
    KotlinPersistentType {
        name: copyable_type.name.clone(),
        kind: copyable_type.kind,
        fields: copyable_type.fields.clone(),
        element: copyable_type.element.clone(),
    }
}

fn sidecar_struct_field_indices<'a>(
    type_index: u32,
    fields: &'a [KotlinField],
    info: &GcTypeInfo,
) -> Result<Vec<(u32, &'a KotlinField)>> {
    let has_named_fields = info
        .struct_field_names
        .keys()
        .any(|(named_type_index, _)| *named_type_index == type_index);
    fields
        .iter()
        .enumerate()
        .map(|(ordinal, field)| {
            let field_index = if has_named_fields {
                let field_indices = info
                    .struct_field_names
                    .get(&(type_index, field.name.clone()))
                    .with_context(|| {
                        format!(
                            "Kotlin rewrite field {} was not found in WasmGC field names",
                            field.name
                        )
                    })?;
                ensure!(
                    field_indices.len() == 1,
                    "ambiguous Kotlin rewrite field name {} on type index {}: {:?}",
                    field.name,
                    type_index,
                    field_indices
                );
                *field_indices.iter().next().unwrap()
            } else {
                u32::try_from(ordinal).context("Kotlin sidecar field ordinal overflow")?
            };
            Ok((field_index, field))
        })
        .collect()
}

fn validate_sidecar_field_type(
    actual: StorageType,
    field: &KotlinField,
    context: &str,
    info: &GcTypeInfo,
) -> Result<()> {
    match field.kind {
        KotlinFieldKind::I31 => match actual {
            StorageType::Val(ParserValType::Ref(ref_type))
                if matches!(
                    ref_type.heap_type(),
                    HeapType::Abstract {
                        ty: AbstractHeapType::I31,
                        ..
                    }
                ) && ref_type.is_nullable() == field.nullable =>
            {
                Ok(())
            }
            _ => bail!("{context} type mismatch: expected i31, found {actual}"),
        },
        KotlinFieldKind::I32 => validate_scalar_field(actual, ParserValType::I32, context, "i32"),
        KotlinFieldKind::I64 => validate_scalar_field(actual, ParserValType::I64, context, "i64"),
        KotlinFieldKind::F32 => validate_scalar_field(actual, ParserValType::F32, context, "f32"),
        KotlinFieldKind::F64 => validate_scalar_field(actual, ParserValType::F64, context, "f64"),
        KotlinFieldKind::V128 => {
            validate_scalar_field(actual, ParserValType::V128, context, "v128")
        }
        KotlinFieldKind::Ref => validate_ref_field(actual, field, context, info),
    }
}

fn validate_scalar_field(
    actual: StorageType,
    expected: ParserValType,
    context: &str,
    expected_name: &str,
) -> Result<()> {
    if actual == StorageType::Val(expected) {
        Ok(())
    } else {
        bail!("{context} type mismatch: expected {expected_name}, found {actual}")
    }
}

fn validate_ref_field(
    actual: StorageType,
    field: &KotlinField,
    context: &str,
    info: &GcTypeInfo,
) -> Result<()> {
    let StorageType::Val(ParserValType::Ref(ref_type)) = actual else {
        bail!("{context} type mismatch: expected ref, found {actual}");
    };

    if ref_type.is_nullable() != field.nullable {
        bail!(
            "{context} nullability mismatch: sidecar has nullable={}, WasmGC type has nullable={}",
            field.nullable,
            ref_type.is_nullable()
        );
    }

    let actual_type_index = ref_type
        .type_index()
        .and_then(|index| index.unpack().as_module_index())
        .with_context(|| format!("{context} type mismatch: expected concrete persistent ref"))?;
    let Some(target_name) = field.r#type.as_deref() else {
        bail!("{context} is missing ref target type");
    };
    let Some(expected_type_index) = info.sidecar_type_indices.get(target_name).copied() else {
        bail!("{context} references unknown persistent type: {target_name}");
    };

    // A field may hold a copyable type (strings, `TxCopyable` classes, declared
    // persistent classes). It may also hold a captured standard-library type,
    // such as the `kotlin.Any` behind a `MutableList` field: users cannot
    // annotate those. An undeclared user type is still rejected.
    let captured_library_type = target_name.starts_with("kotlin.")
        && (info.persistent.structs.contains(&actual_type_index)
            || info.persistent.arrays.contains(&actual_type_index));
    if !is_copyable_type(info, actual_type_index) && !captured_library_type {
        bail!(
            "{context} points at non-copyable GC type index {}",
            actual_type_index
        );
    }

    if actual_type_index != expected_type_index {
        bail!(
            "{context} type mismatch: expected ref to {}, found persistent GC type index {}",
            target_name,
            actual_type_index
        );
    }

    Ok(())
}
