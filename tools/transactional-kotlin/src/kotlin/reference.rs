use anyhow::{Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use wasm_encoder::reencode::{Error, Reencode};
use wasm_encoder::{CodeSection, EntityNamespace, GlobalSection, Instruction, Module};
use wasmparser::{
    CompositeInnerType, ExternalKind, HeapType, Operator, Parser, Payload, TypeRef, ValType,
};

struct Adapter {
    ordinary: BTreeMap<u32, u32>,
    transactional: BTreeMap<u32, u32>,
    ordinary_data: BTreeMap<u32, u32>,
    transactional_data: BTreeMap<u32, u32>,
    function_types: BTreeSet<u32>,
    transactional_operands: BTreeMap<u64, bool>,
    transactional_operand: bool,
    host_memory: Option<wasmparser::MemoryType>,
    start: Option<u32>,
    wrappers: Vec<Wrapper>,
    type_count: u32,
    function_count: u32,
}

struct Wrapper {
    name: String,
    function: u32,
    parameters: Vec<ValType>,
    results: usize,
}

pub fn adapt_module(bytes: &[u8]) -> Result<Vec<u8>> {
    wasmparser::Validator::new().validate_all(bytes)?;
    let mut adapter = Adapter {
        ordinary: BTreeMap::new(),
        transactional: BTreeMap::new(),
        ordinary_data: BTreeMap::new(),
        transactional_data: BTreeMap::new(),
        function_types: BTreeSet::new(),
        transactional_operands: BTreeMap::new(),
        transactional_operand: false,
        host_memory: None,
        start: None,
        wrappers: Vec::new(),
        type_count: 0,
        function_count: 0,
    };
    let mut type_index = 0;
    let mut ordinary_index = 0;
    let mut transactional_index = 0;
    let mut global_index = 0;
    let mut random_import = false;
    let mut memories = Vec::new();
    let mut function_type_indices = Vec::new();
    let mut transactional_function_types = BTreeSet::new();
    let mut signatures = BTreeMap::new();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::TypeSection(section) => {
                for group in section {
                    for subtype in group?.into_types() {
                        if let CompositeInnerType::Func(function) = &subtype.composite_type.inner {
                            adapter.function_types.insert(type_index);
                            if function.transaction() {
                                transactional_function_types.insert(type_index);
                            }
                            signatures.insert(type_index, function.clone());
                        }
                        type_index += 1;
                    }
                }
            }
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import?;
                    if let TypeRef::Func(index) | TypeRef::FuncExact(index) = import.ty {
                        function_type_indices.push(index);
                    }
                    if import.module == "wasi_snapshot_preview1" {
                        ensure!(
                            import.name == "random_get",
                            "the reference host only supports WASI random_get, not {}",
                            import.name
                        );
                        random_import = true;
                    }
                    ensure!(
                        !matches!(
                            import.ty,
                            TypeRef::Global(_)
                                | TypeRef::TGlobal(_)
                                | TypeRef::Memory(_)
                                | TypeRef::TMemory(_)
                        ),
                        "the reference profile does not lower imported globals or memories"
                    );
                }
            }
            Payload::MemorySection(section) => {
                memories.extend(section.into_iter().collect::<Result<Vec<_>, _>>()?);
            }
            Payload::DataSection(section) => {
                for (index, data) in section.into_iter().enumerate() {
                    let data = data?;
                    let indices = if data.namespace == wasmparser::EntityNamespace::Ordinary {
                        &mut adapter.ordinary_data
                    } else {
                        &mut adapter.transactional_data
                    };
                    indices.insert(indices.len() as u32, index as u32);
                }
            }
            Payload::FunctionSection(section) => {
                function_type_indices.extend(section.into_iter().collect::<Result<Vec<_>, _>>()?);
            }
            Payload::StartSection { func, .. } => adapter.start = Some(func),
            Payload::TableSection(section) => ensure!(
                section.count() == 0,
                "the reference profile currently requires table-free Kotlin output"
            ),
            Payload::GlobalSection(section) => {
                for global in section {
                    let global = global?;
                    ensure!(
                        !global.ty.persistent,
                        "the reference interpreter has no pglobal; persistent roots cannot be silently downgraded"
                    );
                    if global.ty.namespace == wasmparser::EntityNamespace::Transactional {
                        adapter
                            .transactional
                            .insert(transactional_index, global_index);
                        transactional_index += 1;
                    } else {
                        adapter.ordinary.insert(ordinary_index, global_index);
                        ordinary_index += 1;
                    }
                    global_index += 1;
                }
            }
            _ => {}
        }
    }
    adapter.type_count = type_index;
    adapter.function_count = function_type_indices.len() as u32;
    for payload in Parser::new(0).parse_all(bytes) {
        if let Payload::ExportSection(section) = payload? {
            for export in section {
                let export = export?;
                ensure!(
                    !export.name.starts_with("__twasm_try_") && export.name != "__twasm_initialize",
                    "reference adapter export name is reserved: {}",
                    export.name
                );
                if matches!(export.kind, ExternalKind::Func | ExternalKind::FuncExact)
                    && !export.name.starts_with("__txn_global_initialize_")
                {
                    ensure!(
                        transactional_function_types
                            .contains(&function_type_indices[export.index as usize]),
                        "reference entrypoint {} must be declared @TxnFunc; put explicit transaction blocks in called helpers",
                        export.name
                    );
                }
                if matches!(export.kind, ExternalKind::Func | ExternalKind::FuncExact) {
                    let signature = &signatures[&function_type_indices[export.index as usize]];
                    adapter.wrappers.push(Wrapper {
                        name: format!("__twasm_try_{}", export.name),
                        function: export.index,
                        parameters: signature.params().to_vec(),
                        results: signature.results().len(),
                    });
                }
            }
        }
    }
    ensure!(
        memories.len() <= 1,
        "the reference profile requires at most one linear memory"
    );
    ensure!(
        adapter.start.is_none() || !adapter.wrappers.is_empty(),
        "a deferred reference initializer requires an exported entrypoint"
    );
    if random_import {
        ensure!(
            memories.len() == 1,
            "random_get needs one linear scratch memory"
        );
        let memory = memories[0];
        ensure!(
            !memory.shared && !memory.memory64 && memory.page_size_log2.is_none(),
            "the reference host requires unshared 32-bit, 64-KiB-page scratch memory"
        );
        adapter.host_memory = Some(memory);
    }
    let mut validator = wasmparser::Validator::new();
    for payload in Parser::new(0).parse_all(bytes) {
        if let wasmparser::ValidPayload::Func(function, body) = validator.payload(&payload?)? {
            let mut function = function.into_validator(Default::default());
            function.read_locals(&mut body.get_binary_reader())?;
            let mut reader = body.get_operators_reader()?;
            while !reader.eof() {
                let offset = reader.original_position();
                let operator = reader.read()?;
                let transactional = matches!(function.get_operand_type(0).flatten(),
                    Some(ValType::Ref(reference)) if reference.has_transactional_ref_identity()
                        || matches!(reference.heap_type(), HeapType::Abstract {
                            ty: wasmparser::AbstractHeapType::Func | wasmparser::AbstractHeapType::NoFunc, ..
                        })
                        || matches!(reference.heap_type(), HeapType::Concrete(index)
                            if index.as_module_index().is_some_and(|index| adapter.function_types.contains(&index))));
                adapter.transactional_operands.insert(offset, transactional);
                function.op(offset, &operator)?;
            }
        }
    }
    let mut module = Module::new();
    adapter
        .parse_core_module(&mut module, Parser::new(0), bytes)
        .map_err(|error| anyhow::anyhow!("reference lowering failed: {error}"))?;
    module.section(&wasm_encoder::CustomSection {
        name: "twasm.kotlin.reference-profile".into(),
        data: br#"{"version":1,"entrypoints":"transactional","exceptions":"trap","globals":"transactional","scratchMemory":"transactional","durability":false}"#.as_slice().into(),
    });
    let encoded = module.finish();
    let mut without_start = Module::new();
    for payload in Parser::new(0).parse_all(&encoded) {
        let payload = payload?;
        if matches!(payload, Payload::StartSection { .. }) {
            continue;
        }
        if let Some((id, range)) = payload.as_section() {
            without_start.section(&wasm_encoder::RawSection {
                id,
                data: &encoded[range.start as usize..range.end as usize],
            });
        }
    }
    let bytes = without_start.finish();
    wasmparser::Validator::new().validate_all(&bytes)?;
    Ok(bytes)
}

impl Reencode for Adapter {
    type Error = Infallible;

    fn parse_type_section(
        &mut self,
        section: &mut wasm_encoder::TypeSection,
        input: wasmparser::TypeSectionReader<'_>,
    ) -> Result<(), Error<Self::Error>> {
        wasm_encoder::reencode::utils::parse_type_section(self, section, input)?;
        for position in 0..self.wrappers.len() {
            let parameters = self.wrappers[position]
                .parameters
                .clone()
                .into_iter()
                .map(|value| self.val_type(value))
                .collect::<Result<Vec<_>, _>>()?;
            section
                .ty()
                .function(parameters, [wasm_encoder::ValType::I32]);
        }
        Ok(())
    }

    fn parse_function_section(
        &mut self,
        section: &mut wasm_encoder::FunctionSection,
        input: wasmparser::FunctionSectionReader<'_>,
    ) -> Result<(), Error<Self::Error>> {
        wasm_encoder::reencode::utils::parse_function_section(self, section, input)?;
        for position in 0..self.wrappers.len() {
            section.function(self.type_count + position as u32);
        }
        Ok(())
    }

    fn parse_code_section(
        &mut self,
        section: &mut CodeSection,
        input: wasmparser::CodeSectionReader<'_>,
    ) -> Result<(), Error<Self::Error>> {
        wasm_encoder::reencode::utils::parse_code_section(self, section, input)?;
        for wrapper in &self.wrappers {
            let mut function = wasm_encoder::Function::new([]);
            function.instruction(&Instruction::TTry(wasm_encoder::BlockType::Result(
                wasm_encoder::ValType::I32,
            )));
            for position in 0..wrapper.parameters.len() {
                function.instruction(&Instruction::LocalGet(position as u32));
            }
            function.instruction(&Instruction::TCall(wrapper.function));
            for _ in 0..wrapper.results {
                function.instruction(&Instruction::Drop);
            }
            function.instruction(&Instruction::I32Const(1));
            function.instruction(&Instruction::Else);
            function.instruction(&Instruction::Drop);
            function.instruction(&Instruction::I32Const(0));
            function.instruction(&Instruction::End);
            function.instruction(&Instruction::End);
            section.function(&function);
        }
        Ok(())
    }

    fn parse_import_section(
        &mut self,
        imports: &mut wasm_encoder::ImportSection,
        section: wasmparser::ImportSectionReader<'_>,
    ) -> Result<(), Error<Self::Error>> {
        for import in section.into_imports() {
            self.parse_import(imports, import?)?;
        }
        if let Some(memory) = self.host_memory {
            imports.import(
                super::reference_host::HOST_MODULE,
                "memory",
                wasm_encoder::EntityType::TMemory(self.memory_type(memory)?),
            );
        }
        Ok(())
    }

    fn parse_import(
        &mut self,
        imports: &mut wasm_encoder::ImportSection,
        import: wasmparser::Import<'_>,
    ) -> Result<(), Error<Self::Error>> {
        let module = if import.module == "wasi_snapshot_preview1" {
            super::reference_host::HOST_MODULE
        } else {
            import.module
        };
        imports.import(module, import.name, self.entity_type(import.ty)?);
        Ok(())
    }

    fn parse_memory_section(
        &mut self,
        memories: &mut wasm_encoder::MemorySection,
        section: wasmparser::MemorySectionReader<'_>,
    ) -> Result<(), Error<Self::Error>> {
        if self.host_memory.is_none() {
            wasm_encoder::reencode::utils::parse_memory_section(self, memories, section)?;
        }
        Ok(())
    }

    fn heap_type(&mut self, heap: HeapType) -> Result<wasm_encoder::HeapType, Error<Self::Error>> {
        let heap = match heap {
            HeapType::Abstract {
                shared,
                ty: wasmparser::AbstractHeapType::Func,
            } => HeapType::Abstract {
                shared,
                ty: wasmparser::AbstractHeapType::TFunc,
            },
            HeapType::Abstract {
                shared,
                ty: wasmparser::AbstractHeapType::NoFunc,
            } => HeapType::Abstract {
                shared,
                ty: wasmparser::AbstractHeapType::TNoFunc,
            },
            other => other,
        };
        wasm_encoder::reencode::utils::heap_type(self, heap)
    }

    fn ref_type(
        &mut self,
        reference: wasmparser::RefType,
    ) -> Result<wasm_encoder::RefType, Error<Self::Error>> {
        let mut reference = wasm_encoder::reencode::utils::ref_type(self, reference)?;
        if matches!(
            reference.heap_type,
            wasm_encoder::HeapType::Abstract {
                ty: wasm_encoder::AbstractHeapType::TFunc | wasm_encoder::AbstractHeapType::TNoFunc,
                ..
            }
        ) || matches!(reference.heap_type, wasm_encoder::HeapType::Concrete(index) if self.function_types.contains(&index))
        {
            reference.transactional = true;
        }
        Ok(reference)
    }

    fn func_type(
        &mut self,
        function: wasmparser::FuncType,
    ) -> Result<wasm_encoder::FuncType, Error<Self::Error>> {
        let parameters = function
            .params()
            .iter()
            .map(|value| self.val_type(*value))
            .collect::<Result<Vec<_>, _>>()?;
        let results = function
            .results()
            .iter()
            .map(|value| self.val_type(*value))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(wasm_encoder::FuncType::new_with_transaction(
            parameters, results, true,
        ))
    }

    fn memory_type(
        &mut self,
        memory: wasmparser::MemoryType,
    ) -> Result<wasm_encoder::MemoryType, Error<Self::Error>> {
        let mut memory = wasm_encoder::reencode::utils::memory_type(self, memory);
        memory.namespace = EntityNamespace::Transactional;
        Ok(memory)
    }

    fn parse_data(
        &mut self,
        section: &mut wasm_encoder::DataSection,
        data: wasmparser::Data<'_>,
    ) -> Result<(), Error<Self::Error>> {
        let mut data = data;
        data.namespace = wasmparser::EntityNamespace::Transactional;
        wasm_encoder::reencode::utils::parse_data(self, section, data)
    }

    fn entity_type(
        &mut self,
        entity: TypeRef,
    ) -> Result<wasm_encoder::EntityType, Error<Self::Error>> {
        match entity {
            TypeRef::Func(index) | TypeRef::FuncExact(index) => {
                Ok(wasm_encoder::EntityType::Function(index))
            }
            other => wasm_encoder::reencode::utils::entity_type(self, other),
        }
    }

    fn instruction<'a>(
        &mut self,
        operator: Operator<'a>,
    ) -> Result<Instruction<'a>, Error<Self::Error>> {
        Ok(match operator {
            Operator::RefNull { hty }
                if matches!(
                    hty,
                    HeapType::Abstract {
                        ty: wasmparser::AbstractHeapType::Func
                            | wasmparser::AbstractHeapType::NoFunc,
                        ..
                    }
                ) || matches!(hty, HeapType::Concrete(index)
                    if index.as_module_index().is_some_and(|index| self.function_types.contains(&index))) =>
            {
                Instruction::TRefNull(self.heap_type(hty)?)
            }
            Operator::RefIsNull if self.transactional_operand => Instruction::TRefIsNull,
            Operator::RefAsNonNull if self.transactional_operand => Instruction::TRefAsNonNull,
            Operator::BrOnNull { relative_depth } if self.transactional_operand => {
                Instruction::BrOnTNull(relative_depth)
            }
            Operator::BrOnNonNull { relative_depth } if self.transactional_operand => {
                Instruction::BrOnTNonNull(relative_depth)
            }
            Operator::RefFunc { function_index } => Instruction::TRefFunc(function_index),
            Operator::Call { function_index } => Instruction::TCall(function_index),
            Operator::ReturnCall { function_index } => Instruction::ReturnTCall(function_index),
            Operator::CallRef { type_index } => Instruction::TCallRef(type_index),
            Operator::ReturnCallRef { type_index } => Instruction::ReturnTCallRef(type_index),
            Operator::GlobalGet { global_index } => Instruction::TGlobalGet {
                global_index: self.ordinary[&global_index],
            },
            Operator::GlobalSet { global_index } => Instruction::TGlobalSet {
                global_index: self.ordinary[&global_index],
            },
            Operator::TGlobalGet { global_index } => Instruction::TGlobalGet {
                global_index: self.transactional[&global_index],
            },
            Operator::TGlobalSet { global_index } => Instruction::TGlobalSet {
                global_index: self.transactional[&global_index],
            },
            Operator::MemorySize { mem } => Instruction::TMemorySize { mem },
            Operator::MemoryGrow { mem } => Instruction::TMemoryGrow { mem },
            Operator::MemoryCopy { dst_mem, src_mem } => {
                Instruction::TMemoryCopy { dst_mem, src_mem }
            }
            Operator::MemoryFill { mem } => Instruction::TMemoryFill(mem),
            Operator::MemoryInit { data_index, mem } => Instruction::TMemoryInit {
                data_index: self.ordinary_data[&data_index],
                mem,
            },
            Operator::DataDrop { data_index } => {
                Instruction::TDataDrop(self.ordinary_data[&data_index])
            }
            Operator::TMemoryInit { data_index, mem } => Instruction::TMemoryInit {
                data_index: self.transactional_data[&data_index],
                mem,
            },
            Operator::TDataDrop { data_index } => {
                Instruction::TDataDrop(self.transactional_data[&data_index])
            }
            Operator::TArrayNewData {
                array_type_index,
                array_data_index,
            } => Instruction::TArrayNewData {
                array_type_index,
                array_data_index: self.transactional_data[&array_data_index],
            },
            Operator::TArrayInitData {
                array_type_index,
                array_data_index,
            } => Instruction::TArrayInitData {
                array_type_index,
                array_data_index: self.transactional_data[&array_data_index],
            },
            Operator::I32Load { memarg } => Instruction::I32TLoad {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Load { memarg } => Instruction::I64TLoad {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::F32Load { memarg } => Instruction::F32TLoad {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::F64Load { memarg } => Instruction::F64TLoad {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I32Load8S { memarg } => Instruction::I32TLoad8S {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I32Load8U { memarg } => Instruction::I32TLoad8U {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I32Load16S { memarg } => Instruction::I32TLoad16S {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I32Load16U { memarg } => Instruction::I32TLoad16U {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Load8S { memarg } => Instruction::I64TLoad8S {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Load8U { memarg } => Instruction::I64TLoad8U {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Load16S { memarg } => Instruction::I64TLoad16S {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Load16U { memarg } => Instruction::I64TLoad16U {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Load32S { memarg } => Instruction::I64TLoad32S {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Load32U { memarg } => Instruction::I64TLoad32U {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I32Store { memarg } => Instruction::I32TStore {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Store { memarg } => Instruction::I64TStore {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::F32Store { memarg } => Instruction::F32TStore {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::F64Store { memarg } => Instruction::F64TStore {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I32Store8 { memarg } => Instruction::I32TStore8 {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I32Store16 { memarg } => Instruction::I32TStore16 {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Store8 { memarg } => Instruction::I64TStore8 {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Store16 { memarg } => Instruction::I64TStore16 {
                memarg: self.mem_arg(memarg)?,
            },
            Operator::I64Store32 { memarg } => Instruction::I64TStore32 {
                memarg: self.mem_arg(memarg)?,
            },
            other => wasm_encoder::reencode::utils::instruction(self, other)?,
        })
    }

    fn parse_global_section(
        &mut self,
        section: &mut GlobalSection,
        input: wasmparser::GlobalSectionReader<'_>,
    ) -> Result<(), Error<Self::Error>> {
        for global in input {
            let global = global?;
            let mut encoded = self.global_type(global.ty)?;
            encoded.namespace = EntityNamespace::Transactional;
            section.global(encoded, &self.const_expr(global.init_expr)?);
        }
        Ok(())
    }

    fn parse_function_body(
        &mut self,
        section: &mut CodeSection,
        input: wasmparser::FunctionBody<'_>,
    ) -> Result<(), Error<Self::Error>> {
        let mut function = self.new_function_with_parsed_locals(&input)?;
        let mut reader = input.get_operators_reader()?;
        while !reader.eof() {
            self.transactional_operand = self
                .transactional_operands
                .get(&reader.original_position())
                .copied()
                .unwrap_or(false);
            function.instruction(&self.instruction(reader.read()?)?);
        }
        self.transactional_operand = false;
        section.function(&function);
        Ok(())
    }

    fn parse_export(
        &mut self,
        section: &mut wasm_encoder::ExportSection,
        export: wasmparser::Export<'_>,
    ) -> Result<(), Error<Self::Error>> {
        let (kind, index) = match export.kind {
            ExternalKind::Func | ExternalKind::FuncExact => {
                (wasm_encoder::ExportKind::Func, export.index)
            }
            ExternalKind::Global => (
                wasm_encoder::ExportKind::TGlobal,
                self.ordinary[&export.index],
            ),
            ExternalKind::TGlobal => (
                wasm_encoder::ExportKind::TGlobal,
                self.transactional[&export.index],
            ),
            ExternalKind::Memory => (wasm_encoder::ExportKind::TMemory, export.index),
            other => (self.export_kind(other)?, export.index),
        };
        section.export(export.name, kind, index);
        Ok(())
    }

    fn parse_export_section(
        &mut self,
        section: &mut wasm_encoder::ExportSection,
        input: wasmparser::ExportSectionReader<'_>,
    ) -> Result<(), Error<Self::Error>> {
        wasm_encoder::reencode::utils::parse_export_section(self, section, input)?;
        if let Some(start) = self.start {
            section.export("__twasm_initialize", wasm_encoder::ExportKind::Func, start);
        }
        for (position, wrapper) in self.wrappers.iter().enumerate() {
            section.export(
                &wrapper.name,
                wasm_encoder::ExportKind::Func,
                self.function_count + position as u32,
            );
        }
        Ok(())
    }

    fn element_items<'a>(
        &mut self,
        items: wasmparser::ElementItems<'a>,
    ) -> Result<wasm_encoder::Elements<'a>, Error<Self::Error>> {
        match items {
            wasmparser::ElementItems::Functions(functions) => {
                Ok(wasm_encoder::Elements::TransactionFunctions(
                    functions.into_iter().collect::<Result<Vec<_>, _>>()?.into(),
                ))
            }
            other => wasm_encoder::reencode::utils::element_items(self, other),
        }
    }
}
