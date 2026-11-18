mod gc;
pub(crate) mod stack_switching;

use crate::alias_region::AliasRegions;
use crate::compiler::Compiler;
use crate::translate::{
    FuncTranslationStacks, Heap, HeapData, MemoryKind, StructFieldsVec, TableData, TableSize,
    TargetEnvironment, VmctxLoadChain,
};
use crate::trap::TranslateTrap;
use crate::{
    BuiltinFunctionSignatures, Reachability, TRAP_ARRAY_OUT_OF_BOUNDS, TRAP_GC_HEAP_CORRUPT,
    TRAP_TABLE_OUT_OF_BOUNDS,
};
use cranelift_codegen::cursor::FuncCursor;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::immediates::{Ieee32, Ieee64, Imm64, V128Imm};
use cranelift_codegen::ir::{
    self, BlockArg, Endianness, ExceptionTableData, ExceptionTableItem, types,
};
use cranelift_codegen::ir::{ArgumentPurpose, ConstantData, Function, InstBuilder, MemFlagsData};
use cranelift_codegen::ir::{Block, types::*};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig, TargetIsa};
use cranelift_entity::packed_option::{PackedOption, ReservedValue};
use cranelift_entity::{EntityRef, PrimaryMap, SecondaryMap};
use cranelift_frontend::Variable;
use cranelift_frontend::{FuncInstBuilder, FunctionBuilder};
use smallvec::{SmallVec, smallvec};
use std::iter::Peekable;
use std::marker::PhantomData;
use std::mem;
use wasmparser::{
    BranchHint, FuncValidator, Operator, SectionLimitedIntoIter, TransactionRefPermission,
    WasmModuleResources,
};
use wasmtime_core::math::f64_cvt_to_int_bounds;
use wasmtime_environ::{
    BuiltinFunctionIndex, ComponentPC, ConstExpr, ConstOp, DataIndex, DefinedFuncIndex,
    DefinedGlobalIndex, DefinedTGlobalIndex, DefinedTTableIndex, DefinedTableIndex, ElemIndex,
    EngineOrModuleTypeIndex, FactInlineIntrinsic, FrameStateSlotBuilder, FrameValType, FuncIndex,
    FuncKey, GlobalConstValue, GlobalIndex, IndexType, KnownFunc, KnownGlobal, Memory, MemoryIndex,
    MemoryInit, MemorySegmentOffset, MemoryTunables, Module, ModuleInternedTypeIndex,
    ModuleTranslation, ModuleTypesBuilder, PassiveElemIndex, RuntimeDataIndex, RuntimeTDataIndex,
    TDataIndex, TElemIndex, TGlobalIndex, TMemoryIndex, TMemoryInit, TTableIndex, TTableSegment,
    Table, TableIndex, TableInitialValue, TableSegment, TableSegmentElements, TagIndex, Tunables,
    TypeConvert, TypeIndex, VMOffsets, WasmCompositeInnerType, WasmFuncType, WasmHeapTopType,
    WasmHeapType, WasmRefType, WasmResult, WasmStorageType, WasmValType,
};
use wasmtime_environ::{FUNCREF_INIT_BIT, FUNCREF_MASK};

#[derive(Copy, Clone, Debug)]
pub(crate) enum Extension {
    Sign,
    Zero,
}

const TRANSACTION_OBJECT_VALUE_ABI_SIZE: u32 = 24;
const TRANSACTION_OBJECT_VALUE_ABI_TAG_OFFSET: i32 = 0;
const TRANSACTION_OBJECT_VALUE_ABI_LOW_OFFSET: i32 = 8;
const TRANSACTION_OBJECT_VALUE_ABI_HIGH_OFFSET: i32 = 16;
const TRANSACTION_OBJECT_VALUE_ABI_TAG_I32: u32 = 0;
const TRANSACTION_OBJECT_VALUE_ABI_TAG_I64: u32 = 1;
const TRANSACTION_OBJECT_VALUE_ABI_TAG_F32: u32 = 2;
const TRANSACTION_OBJECT_VALUE_ABI_TAG_F64: u32 = 3;
const TRANSACTION_OBJECT_VALUE_ABI_TAG_V128: u32 = 4;
const TRANSACTION_OBJECT_VALUE_ABI_TAG_REF: u32 = 5;
const TRANSACTION_OBJECT_VALUE_ABI_LIVE_REF_KIND_GC: u64 = 1;
const TRANSACTION_OBJECT_VALUE_ABI_LIVE_REF_KIND_FUNC: u64 = 2;
const TRANSACTION_OBJECT_VALUE_ABI_LIVE_REF_KIND_I31: u64 = 3;
const TRANSACTION_OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN: u64 = 4;
const TRANSACTION_OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT: u64 = 5;
const TRANSACTION_PERSISTENT_OBJECT_VALUE_RECORD_SIZE: u32 = 20;
const TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_SIZE: u32 = 16;
const TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_INDEX_OFFSET: i32 = 0;
const TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_FIELD_OFFSET_OFFSET: i32 = 4;
const TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_VALUE_SIZE_OFFSET: i32 = 8;
const TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_IS_REF_OFFSET: i32 = 12;
const TRANSACTION_TREF_TEST_EXPECTED_TYPE_NONE: i64 = -1;
const TRANSACTION_TREF_TEST_KIND_EQ: u32 = 1;
const TRANSACTION_TREF_TEST_KIND_STRUCT: u32 = 3;
const TRANSACTION_TREF_TEST_KIND_ARRAY: u32 = 4;

#[cfg(all(test, feature = "transaction-address-offset"))]
mod transaction_identity_tests {
    use super::*;
    use cranelift_frontend::FunctionBuilderContext;

    #[test]
    fn ref_eq_lowering_preserves_reference_width_and_identity_builtin() {
        let isa = cranelift_native::builder()
            .unwrap()
            .finish(cranelift_codegen::settings::Flags::new(
                cranelift_codegen::settings::builder(),
            ))
            .unwrap();
        let mut tunables = Tunables::default_host();
        tunables.transaction_addressing = wasmtime_environ::TransactionAddressing::PersistentOffset;
        let compiler = Compiler::new(
            tunables,
            isa,
            None,
            false,
            crate::builder::LinkOptions::default(),
            None,
            false,
        );
        let translation = ModuleTranslation::new(wasmtime_environ::StaticModuleIndex::from_u32(0));
        let types = ModuleTypesBuilder::new(&wasmparser::Validator::new());
        let wasm_type = WasmFuncType::new([], []).unwrap();
        let builtin = BuiltinFunctionIndex::transaction_ref_eq();

        for transactional in [false, true] {
            let reference = WasmRefType {
                nullable: true,
                heap_type: WasmHeapType::Eq,
                transactional,
            };
            let offset = wasmtime_environ::uses_transaction_offset_abi(
                compiler.tunables(),
                WasmValType::Ref(reference),
            );
            let mut env = FuncEnvironment::new(
                &compiler,
                &translation,
                &types,
                &wasm_type,
                FuncKey::WasmToBuiltinTrampoline(builtin),
                None,
                0,
            );
            let mut signature = ir::Signature::new(compiler.isa().default_call_conv());
            signature.params.push(ir::AbiParam::special(
                env.pointer_type(),
                ArgumentPurpose::VMContext,
            ));
            let operand_type = if offset { I64 } else { I32 };
            signature.params.push(ir::AbiParam::new(operand_type));
            signature.params.push(ir::AbiParam::new(operand_type));
            signature.returns.push(ir::AbiParam::new(I32));
            let mut function = Function::with_name_signature(
                ir::UserFuncName::testcase("reference_identity"),
                signature,
            );
            let mut frontend = FunctionBuilderContext::new();
            let mut builder = FunctionBuilder::new(&mut function, &mut frontend);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let lhs = builder.block_params(entry)[1];
            let rhs = builder.block_params(entry)[2];
            let result = env
                .translate_ref_eq(&mut builder, lhs, rhs, reference, reference)
                .unwrap();
            assert_eq!(builder.func.dfg.value_type(result), I32);
            builder.ins().return_(&[result]);
            builder.seal_all_blocks();
            builder.finalize(compiler.isa().frontend_config());

            let callee = env.builtin_functions.builtins[builtin.index() as usize];
            assert_eq!(callee.is_some(), offset);
            if let Some(callee) = callee {
                let signature = &function.dfg.signatures[function.dfg.ext_funcs[callee].signature];
                assert_eq!(signature.params.len(), 3);
                assert_eq!(signature.params[1].value_type, I64);
                assert_eq!(signature.params[2].value_type, I64);
                assert_eq!(signature.returns[0].value_type, I64);
            } else {
                assert!(function.dfg.ext_funcs.is_empty());
            }
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum TransactionControlKind {
    TBlock,
    TTry,
}

#[derive(Clone, Debug)]
pub(crate) struct TransactionTryFrame {
    pub(crate) kind: TransactionControlKind,
    pub(crate) handler: Block,
    pub(crate) handler_enabled: ir::Value,
    pub(crate) started_here: ir::Value,
    pub(crate) result_types: SmallVec<[WasmValType; 4]>,
    pub(crate) local_snapshots: SmallVec<[(Variable, ir::Value); 16]>,
    pub(crate) control_stack_depth: usize,
    pub(crate) head_is_reachable: bool,
    pub(crate) in_handler: bool,
}

#[derive(Copy, Clone, Debug)]
struct TransactionLocalRef {
    ty: WasmRefType,
    permission: TransactionRefPermission,
}

/// A struct with an `Option<ir::FuncRef>` member for every builtin
/// function, to de-duplicate constructing/getting its function.
pub(crate) struct BuiltinFunctions {
    types: BuiltinFunctionSignatures,

    builtins: [Option<ir::FuncRef>; BuiltinFunctionIndex::len() as usize],
    breakpoint_trampoline: Option<ir::FuncRef>,
}

impl BuiltinFunctions {
    pub(crate) fn new(compiler: &Compiler) -> Self {
        Self {
            types: BuiltinFunctionSignatures::new(compiler),
            builtins: [None; BuiltinFunctionIndex::len() as usize],
            breakpoint_trampoline: None,
        }
    }

    pub(crate) fn load_builtin(
        &mut self,
        func: &mut Function,
        builtin: BuiltinFunctionIndex,
    ) -> ir::FuncRef {
        let cache = &mut self.builtins[builtin.index() as usize];
        if let Some(f) = cache {
            return *f;
        }
        let signature = func.import_signature(self.types.wasm_signature(builtin));
        let key = FuncKey::WasmToBuiltinTrampoline(builtin);
        let (namespace, index) = key.into_raw_parts();
        let name = ir::ExternalName::User(
            func.declare_imported_user_function(ir::UserExternalName { namespace, index }),
        );
        let f = func.import_function(ir::ExtFuncData {
            name,
            signature,
            colocated: true,
            patchable: false,
        });
        *cache = Some(f);
        f
    }

    pub(crate) fn patchable_breakpoint(&mut self, func: &mut Function) -> ir::FuncRef {
        *self.breakpoint_trampoline.get_or_insert_with(|| {
            let mut signature = ir::Signature::new(CallConv::PreserveAll);
            signature
                .params
                .push(ir::AbiParam::new(self.types.pointer_type));
            let signature = func.import_signature(signature);
            let key = FuncKey::PatchableToBuiltinTrampoline(BuiltinFunctionIndex::breakpoint());
            let (namespace, index) = key.into_raw_parts();
            let name = ir::ExternalName::User(
                func.declare_imported_user_function(ir::UserExternalName { namespace, index }),
            );
            func.import_function(ir::ExtFuncData {
                name,
                signature,
                colocated: true,
                patchable: true,
            })
        })
    }
}

// Generate helper methods on `BuiltinFunctions` above for each named builtin
// as well.
macro_rules! declare_function_signatures {
    ($(
        $( #[$attr:meta] )*
        $name:ident( $( $pname:ident: $param:ident ),* ) $( -> $result:ident )?;
    )*) => {
        $(impl BuiltinFunctions {
            $( #[$attr] )*
            #[allow(dead_code, reason = "debug breakpoint libcall not used in host ABI, only patchable ABI")]
            pub(crate) fn $name(&mut self, func: &mut Function) -> ir::FuncRef {
                self.load_builtin(func, BuiltinFunctionIndex::$name())
            }
        })*
    };
}
wasmtime_environ::foreach_builtin_function!(declare_function_signatures);

/// The `FuncEnvironment` implementation for use by the `ModuleEnvironment`.
pub struct FuncEnvironment<'module_environment> {
    compiler: &'module_environment Compiler,
    isa: &'module_environment (dyn TargetIsa + 'static),
    key: FuncKey,
    pub(crate) module: &'module_environment Module,
    types: &'module_environment ModuleTypesBuilder,
    wasm_func_ty: &'module_environment WasmFuncType,
    sig_ref_to_ty: SecondaryMap<ir::SigRef, Option<&'module_environment WasmFuncType>>,
    needs_gc_heap: bool,
    entities: WasmEntities,

    /// The byte offset of the module's wasm binary within the outer
    /// binary (e.g. a component). Used to make source locations in
    /// guest-debug frame tables module-relative.
    pub(crate) wasm_module_offset: u64,

    /// Translation state at the given point.
    pub(crate) stacks: FuncTranslationStacks,

    ty_to_gc_layout: std::collections::HashMap<
        wasmtime_environ::ModuleInternedTypeIndex,
        wasmtime_environ::GcLayout,
    >,

    gc_heap: Option<Heap>,

    translation: &'module_environment ModuleTranslation<'module_environment>,

    /// Heaps implementing WebAssembly linear memories.
    heaps: PrimaryMap<Heap, HeapData>,

    /// When translating a fused sync-to-sync adapter, the explicit stack slot
    /// holding the `VMDeferredThread` pushed by the inline `enter-sync-call`
    /// lowering, shared with the matching inline `exit-sync-call`. `None`
    /// outside that window.
    fact_sync_call_slot: Option<ir::StackSlot>,

    /// Caches of signatures for builtin functions.
    builtin_functions: BuiltinFunctions,

    /// Offsets to struct fields accessed by JIT code.
    pub(crate) offsets: VMOffsets<u8>,

    tunables: &'module_environment Tunables,

    /// A function-local variable which stores the cached value of the amount of
    /// fuel remaining to execute. If used this is modified frequently so it's
    /// stored locally as a variable instead of always referenced from the field
    /// in `*const VMStoreContext`
    fuel_var: cranelift_frontend::Variable,

    /// A cached epoch deadline value, when performing epoch-based
    /// interruption. Loaded from `VMStoreContext` and reloaded after
    /// any yield.
    epoch_deadline_var: cranelift_frontend::Variable,

    /// A cached pointer to the per-Engine epoch counter, when
    /// performing epoch-based interruption. Initialized in the
    /// function prologue. We prefer to use a variable here rather
    /// than reload on each check because it's better to let the
    /// regalloc keep it in a register if able; if not, it can always
    /// spill, and this isn't any worse than reloading each time.
    epoch_ptr_var: cranelift_frontend::Variable,

    fuel_consumed: i64,

    #[cfg(feature = "transaction")]
    transaction_mutator_ops: u16,

    /// A stack limit for when signals-based traps are disabled.
    ///
    /// Typically this resides in the `stack_limit` value of `ir::Function` but
    /// that requires signal handlers on the host and when that's disabled this
    /// is here with an explicit check instead. Note that the explicit check is
    /// always present even if this is a "leaf" function, as we have to call
    /// into the host to trap when signal handlers are disabled.
    pub(crate) stack_limit_at_function_entry: Option<VmctxLoadChain>,

    /// Used by the stack switching feature. If set, we have a allocated a
    /// slot on this function's stack to be used for the
    /// current stack's `handler_list` field.
    stack_switching_handler_list_buffer: Option<ir::StackSlot>,

    /// Used by the stack switching feature. If set, we have a allocated a
    /// slot on this function's stack to be used for the
    /// current continuation's `values` field.
    stack_switching_values_buffer: Option<ir::StackSlot>,

    /// The stack-slot used for exposing Wasm state via debug
    /// instrumentation, if any, and the builder containing its metadata.
    pub(crate) state_slot: Option<(ir::StackSlot, FrameStateSlotBuilder)>,

    /// The next-srcloc: the location of the operator *after* this one
    /// (in original bytecode order, i.e., not accounting for
    /// nonlinear control flow). This is useful in cases where we need
    /// to e.g. record the return-address of a callsite for debuginfo.
    pub(crate) next_srcloc: ir::SourceLoc,

    /// Lazily-decoded branch hints for the current function, in ascending
    /// `func_offset` order (as the proposal requires). `None` when the function
    /// carries no hints.
    branch_hints: Option<Peekable<SectionLimitedIntoIter<'module_environment, BranchHint>>>,
    /// Module-relative byte offset of the current function body's start.
    func_body_offset: u64,

    /// Cached alias regions for alias analysis.
    pub(crate) alias_regions: AliasRegions<VMOffsets<u8>>,

    /// Whether this function has translated a transaction begin and therefore
    /// needs to commit an active transaction before normal returns.
    transaction_may_be_active_on_return: bool,

    /// Whether the currently translated wasm function was declared as `tfunc`.
    is_current_tfunc: bool,

    /// Function-local flag set by dynamically executed `ttry`.
    transaction_began_in_function_var: Variable,

    /// CLIF types for WebAssembly locals in the current function.
    local_types: Vec<ir::Type>,

    /// Transaction-reference metadata omitted from the CLIF representation.
    transaction_local_refs: Vec<Option<TransactionLocalRef>>,

    /// Structured transaction handlers currently active during translation.
    pub(crate) transaction_try_stack: Vec<TransactionTryFrame>,
}

impl<'module_environment> FuncEnvironment<'module_environment> {
    pub fn new(
        compiler: &'module_environment Compiler,
        translation: &'module_environment ModuleTranslation<'module_environment>,
        types: &'module_environment ModuleTypesBuilder,
        wasm_func_ty: &'module_environment WasmFuncType,
        key: FuncKey,
        func_index: Option<FuncIndex>,
        func_body_offset: u64,
    ) -> Self {
        let tunables = compiler.tunables();
        let builtin_functions = BuiltinFunctions::new(compiler);

        // Synthesized functions without a wasm body (e.g. module startup) pass
        // `None`, yielding no hints.
        let branch_hints = func_index
            .and_then(|func_index| translation.branch_hints(func_index))
            .map(|reader| reader.into_iter().peekable());
        let is_current_tfunc = func_index
            .map(|func_index| translation.module.is_tfunc(func_index))
            .unwrap_or(false);

        // This isn't used during translation, so squash the warning about this
        // being unused from the compiler.
        let _ = BuiltinFunctions::raise;

        let isa = compiler.isa();
        let offsets = VMOffsets::new(isa.pointer_bytes(), &translation.module);
        Self {
            key,
            isa,
            module: &translation.module,
            compiler,
            types,
            wasm_func_ty,
            sig_ref_to_ty: SecondaryMap::default(),
            needs_gc_heap: false,
            entities: WasmEntities::default(),
            stacks: FuncTranslationStacks::new(),

            ty_to_gc_layout: std::collections::HashMap::new(),
            gc_heap: None,

            heaps: PrimaryMap::default(),
            fact_sync_call_slot: None,
            builtin_functions,
            offsets,
            tunables,
            fuel_var: Variable::reserved_value(),
            epoch_deadline_var: Variable::reserved_value(),
            epoch_ptr_var: Variable::reserved_value(),

            // Start with at least one fuel being consumed because even empty
            // functions should consume at least some fuel.
            fuel_consumed: 1,

            #[cfg(feature = "transaction")]
            transaction_mutator_ops: 0,

            translation,

            stack_limit_at_function_entry: None,

            stack_switching_handler_list_buffer: None,
            stack_switching_values_buffer: None,

            state_slot: None,
            next_srcloc: ir::SourceLoc::default(),
            wasm_module_offset: translation.wasm_module_offset,

            branch_hints,
            func_body_offset,

            alias_regions: AliasRegions::new(offsets),
            transaction_may_be_active_on_return: false,
            is_current_tfunc,
            transaction_began_in_function_var: Variable::reserved_value(),
            local_types: Vec::new(),
            transaction_local_refs: Vec::new(),
            transaction_try_stack: Vec::new(),
        }
    }

    /// Consume the branch hint for the instruction at module-relative `offset`
    /// (i.e. `builder.srcloc().bits()`), if any. The lazy decoder only moves
    /// forward, making this O(n) over a function body.
    pub(crate) fn take_branch_hint(&mut self, offset: u64) -> Option<BranchHint> {
        // Fast path: no hints (always so when the proposal is off), and this
        // runs for every `if`/`br_if`.
        let hints = self.branch_hints.as_mut()?;
        let rel = u32::try_from(offset.checked_sub(self.func_body_offset)?).ok()?;
        loop {
            // Hint bytes were validated when the section was decoded, so an error
            // here is unexpected; treat it like exhaustion (end of hints).
            let hint = *hints.peek()?.as_ref().ok()?;
            if hint.func_offset < rel {
                hints.next();
                continue;
            }
            if hint.func_offset == rel {
                hints.next();
                return Some(hint);
            }
            // The next hint is for a later offset; nothing for this branch.
            return None;
        }
    }

    pub(crate) fn record_local_type(&mut self, local: Variable, ty: ir::Type) {
        let index = local.index();
        if self.local_types.len() <= index {
            self.local_types.resize(index + 1, types::INVALID);
        }
        self.local_types[index] = ty;
    }

    pub(crate) fn record_wasm_local_type(
        &mut self,
        local_index: u32,
        ty: wasmparser::ValType,
    ) -> WasmResult<()> {
        let wasmparser::ValType::Ref(parser_ty) = ty else {
            return Ok(());
        };
        if !parser_ty.is_transactional_ref() {
            return Ok(());
        }
        let WasmValType::Ref(ty) = self.convert_valtype(ty)? else {
            unreachable!()
        };
        let local_index = usize::try_from(local_index).unwrap();
        if self.transaction_local_refs.len() <= local_index {
            self.transaction_local_refs.resize(local_index + 1, None);
        }
        self.transaction_local_refs[local_index] = Some(TransactionLocalRef {
            ty,
            permission: parser_ty.transaction_permission(),
        });
        Ok(())
    }

    pub(crate) fn pointer_type(&self) -> ir::Type {
        self.isa.pointer_type()
    }

    /// Get the alias region to use for accesses of the given memory.
    ///
    /// XXX: Keep the `{memory,global,table}_alias_region` methods in sync with
    /// each other.
    pub(crate) fn memory_alias_region(
        &mut self,
        func: &mut Function,
        memory: MemoryIndex,
    ) -> ir::AliasRegion {
        match self.module.defined_memory_index(memory) {
            // A memory defined by this module. When it is exported, a function
            // that operates on it can be inlined into a caller in a different
            // module that imports that memory, and vice versa. That other module
            // accesses the memory with `AliasRegionKey::PublicMemory` unless it
            // statically knows that its import is always this memory, so we can
            // only use this memory's precise region when every module that may
            // import it does know that. Memory accessed with two different alias
            // regions must not actually alias, or else we will get miscompiles.
            Some(def) => {
                if self.module.is_exported_memory(memory)
                    && !self.translation.memories_known_to_importers.contains(def)
                {
                    self.alias_regions.public_memory_region(func)
                } else {
                    self.alias_regions.defined_memory_region(
                        func,
                        self.translation.module_index(),
                        def,
                    )
                }
            }

            // A memory imported by this module: use the precise region when we
            // statically know which defined memory always satisfies the import
            // and everything else that imports it knows the same.
            None => match self.translation.known_imported_memories[memory] {
                Some(known) => {
                    self.alias_regions
                        .defined_memory_region(func, known.module, known.index)
                }
                None => self.alias_regions.public_memory_region(func),
            },
        }
    }

    /// Get the alias region to use for accesses of the given table.
    ///
    /// XXX: Keep the `{memory,global,table}_alias_region` methods in sync with
    /// each other.
    pub(crate) fn table_alias_region(
        &mut self,
        func: &mut Function,
        table: TableIndex,
    ) -> ir::AliasRegion {
        // See the comments in `memory_alias_region` for details.
        match self.module.defined_table_index(table) {
            Some(def) => {
                if self.module.is_exported_table(table)
                    && !self.translation.tables_known_to_importers.contains(def)
                {
                    self.alias_regions.public_table_region(func)
                } else {
                    self.alias_regions.defined_table_region(
                        func,
                        self.translation.module_index(),
                        def,
                    )
                }
            }
            None => match self.translation.known_imported_tables[table] {
                Some(known) => {
                    self.alias_regions
                        .defined_table_region(func, known.module, known.index)
                }
                None => self.alias_regions.public_table_region(func),
            },
        }
    }

    /// Get the alias region to use for accesses of the given global.
    ///
    /// XXX: Keep the `{memory,global,table}_alias_region` methods in sync with
    /// each other.
    pub(crate) fn global_alias_region(
        &mut self,
        func: &mut Function,
        global: GlobalIndex,
    ) -> ir::AliasRegion {
        // See the comments in `memory_alias_region` for details.
        match self.module.defined_global_index(global) {
            Some(def) => {
                if self.module.is_exported_global(global)
                    && !self.translation.globals_known_to_importers.contains(def)
                {
                    self.alias_regions.public_global_region(func)
                } else {
                    self.alias_regions.defined_global_region(
                        func,
                        self.translation.module_index(),
                        def,
                    )
                }
            }
            None => match self.translation.known_imported_globals[global] {
                Some(KnownGlobal::Defined(known)) => {
                    self.alias_regions
                        .defined_global_region(func, known.module, known.index)
                }
                Some(KnownGlobal::ComponentInstanceFlags(instance)) => self
                    .alias_regions
                    .vmcomponent()
                    .may_leave(instance)
                    .region(func),
                None => self.alias_regions.public_global_region(func),
            },
        }
    }

    /// Get the alias region for the storage of a bulk-copy entity.
    fn bulk_copy_alias_region(
        &mut self,
        func: &mut Function,
        entity: CheckedEntity,
    ) -> ir::AliasRegion {
        match entity {
            CheckedEntity::Memory(index) => self.memory_alias_region(func, index),
            CheckedEntity::Table { table, .. } => self.table_alias_region(func, table),
            CheckedEntity::Array { .. } => self.alias_regions.gc_heap_region(func),
            CheckedEntity::Elem(_) => self.alias_regions.element_segment_region(func),
            CheckedEntity::Data { .. } | CheckedEntity::RuntimeData(_) => {
                self.alias_regions.data_segment_region(func)
            }
        }
    }

    /// Build the `MemFlags` for accessing a passive element segment's runtime
    /// `ValRaw` storage: little-endian, tagged with the `ElementSegment` region.
    fn element_segment_memflags(&mut self, func: &mut Function) -> ir::MemFlagsData {
        let region = self.alias_regions.element_segment_region(func);
        ir::MemFlagsData::trusted()
            .with_endianness(Endianness::Little)
            .with_alias_region(Some(region))
    }

    fn get_memory_atomic_wait(&mut self, func: &mut Function, ty: ir::Type) -> ir::FuncRef {
        match ty {
            I32 => self.builtin_functions.memory_atomic_wait32(func),
            I64 => self.builtin_functions.memory_atomic_wait64(func),
            x => panic!("get_memory_atomic_wait unsupported type: {x:?}"),
        }
    }

    fn get_global_location(
        &mut self,
        pos: &mut FuncCursor<'_>,
        index: GlobalIndex,
    ) -> (ir::Value, i32) {
        let vmctx = self.vmctx_val(pos);
        if let Some(def_index) = self.module.defined_global_index(index) {
            let offset = i32::try_from(self.offsets.globals().at(def_index)).unwrap();
            (vmctx, offset)
        } else {
            let import_off = self.offsets.imported_globals().at(index);
            let addr = self
                .alias_regions
                .vm_global_import()
                .from()
                .relative_to(import_off)
                .load(pos, vmctx);
            (addr, 0)
        }
    }

    /// Get the `*mut VMStoreContext` value for our `VMContext`.
    fn get_vmstore_context_ptr(&mut self, builder: &mut FunctionBuilder) -> ir::Value {
        let vmctx = self.vmctx_val(&mut builder.cursor());
        self.alias_regions
            .vmctx()
            .store_context()
            .load(&mut builder.cursor(), vmctx)
    }

    fn fuel_function_entry(&mut self, builder: &mut FunctionBuilder<'_>) {
        // On function entry we load the amount of fuel into a function-local
        // `self.fuel_var` to make fuel modifications fast locally. This cache
        // is then periodically flushed to the Store-defined location in
        // `VMStoreContext` later.
        debug_assert!(self.fuel_var.is_reserved_value());
        self.fuel_var = builder.declare_var(ir::types::I64);
        self.fuel_load_into_var(builder);
        self.fuel_check(builder);
    }

    fn fuel_function_exit(&mut self, builder: &mut FunctionBuilder<'_>) {
        // On exiting the function we need to be sure to save the fuel we have
        // cached locally in `self.fuel_var` back into the Store-defined
        // location.
        self.fuel_save_from_var(builder);
    }

    fn fuel_before_op(
        &mut self,
        op: &Operator<'_>,
        builder: &mut FunctionBuilder<'_>,
        reachable: bool,
    ) {
        if !reachable {
            // In unreachable code we shouldn't have any leftover fuel we
            // haven't accounted for since the reason for us to become
            // unreachable should have already added it to `self.fuel_var`.
            debug_assert_eq!(self.fuel_consumed, 0);
            return;
        }

        self.fuel_consumed += self.tunables.operator_cost.cost(op);

        match op {
            // Exiting a function (via a return or unreachable) or otherwise
            // entering a different function (via a call) means that we need to
            // update the fuel consumption in `VMStoreContext` because we're
            // about to move control out of this function itself and the fuel
            // may need to be read.
            //
            // Before this we need to update the fuel counter from our own cost
            // leading up to this function call, and then we can store
            // `self.fuel_var` into `VMStoreContext`.
            Operator::Unreachable
            | Operator::Return
            | Operator::CallIndirect { .. }
            | Operator::Call { .. }
            | Operator::ReturnCall { .. }
            | Operator::ReturnCallRef { .. }
            | Operator::ReturnCallIndirect { .. }
            | Operator::Throw { .. } | Operator::ThrowRef => {
                self.fuel_increment_var(builder);
                self.fuel_save_from_var(builder);
            }

            // To ensure all code preceding a loop is only counted once we
            // update the fuel variable on entry.
            Operator::Loop { .. }

            // Entering into an `if` block means that the edge we take isn't
            // known until runtime, so we need to update our fuel consumption
            // before we take the branch.
            | Operator::If { .. }

            // Control-flow instructions mean that we're moving to the end/exit
            // of a block somewhere else. That means we need to update the fuel
            // counter since we're effectively terminating our basic block.
            | Operator::Br { .. }
            | Operator::BrIf { .. }
            | Operator::BrTable { .. }
            | Operator::BrOnNull { .. }
            | Operator::BrOnNonNull { .. }
            | Operator::BrOnCast { .. }
            | Operator::BrOnCastFail { .. }
            | Operator::TBrOnCast { .. }
            | Operator::TBrOnCastFail { .. }

            // Exiting a scope means that we need to update the fuel
            // consumption because there are multiple ways to exit a scope and
            // this is the only time we have to account for instructions
            // executed so far.
            | Operator::End

            // This is similar to `end`, except that it's only the terminator
            // for an `if` block. The same reasoning applies though in that we
            // are terminating a basic block and need to update the fuel
            // variable.
            | Operator::Else => self.fuel_increment_var(builder),

            // This is a normal instruction where the fuel is buffered to later
            // get added to `self.fuel_var`.
            //
            // Note that we generally ignore instructions which may trap and
            // therefore result in exiting a block early. Current usage of fuel
            // means that it's not too important to account for a precise amount
            // of fuel consumed but rather "close to the actual amount" is good
            // enough. For 100% precise counting, however, we'd probably need to
            // not only increment but also save the fuel amount more often
            // around trapping instructions. (see the `unreachable` instruction
            // case above)
            //
            // Note that `Block` is specifically omitted from incrementing the
            // fuel variable. Control flow entering a `block` is unconditional
            // which means it's effectively executing straight-line code. We'll
            // update the counter when exiting a block, but we shouldn't need to
            // do so upon entering a block.
            _ => {}
        }
    }

    fn fuel_after_op(&mut self, op: &Operator<'_>, builder: &mut FunctionBuilder<'_>) {
        // After a function call we need to reload our fuel value since the
        // function may have changed it.
        match op {
            Operator::Call { .. } | Operator::CallIndirect { .. } => {
                self.fuel_load_into_var(builder);
            }
            _ => {}
        }
    }

    /// Adds `self.fuel_consumed` to the `fuel_var`, zero-ing out the amount of
    /// fuel consumed at that point.
    fn fuel_increment_var(&mut self, builder: &mut FunctionBuilder<'_>) {
        let consumption = mem::replace(&mut self.fuel_consumed, 0);
        if consumption == 0 {
            return;
        }

        let fuel = builder.use_var(self.fuel_var);
        let fuel = builder.ins().iadd_imm_s(fuel, consumption);
        builder.def_var(self.fuel_var, fuel);
    }

    /// Loads the fuel consumption value from `VMStoreContext` into `self.fuel_var`
    fn fuel_load_into_var(&mut self, builder: &mut FunctionBuilder<'_>) {
        let vmstore_ctx = self.get_vmstore_context_ptr(builder);
        let fuel = self
            .alias_regions
            .vm_store_context()
            .fuel_consumed()
            .load(&mut builder.cursor(), vmstore_ctx);
        builder.def_var(self.fuel_var, fuel);
    }

    /// Stores the fuel consumption value from `self.fuel_var` into
    /// `VMStoreContext`.
    fn fuel_save_from_var(&mut self, builder: &mut FunctionBuilder<'_>) {
        let vmstore_ctx = self.get_vmstore_context_ptr(builder);
        let fuel_consumed = builder.use_var(self.fuel_var);
        self.alias_regions.vm_store_context().fuel_consumed().store(
            &mut builder.cursor(),
            vmstore_ctx,
            fuel_consumed,
        );
    }

    /// Checks the amount of remaining, and if we've run out of fuel we call
    /// the out-of-fuel function.
    fn fuel_check(&mut self, builder: &mut FunctionBuilder) {
        self.fuel_increment_var(builder);
        let out_of_gas_block = builder.create_block();
        let continuation_block = builder.create_block();

        // Note that our fuel is encoded as adding positive values to a
        // negative number. Whenever the negative number goes positive that
        // means we ran out of fuel.
        //
        // Compare to see if our fuel is positive, and if so we ran out of gas.
        // Otherwise we can continue on like usual.
        let zero = builder.ins().iconst(ir::types::I64, 0);
        let fuel = builder.use_var(self.fuel_var);
        let cmp = builder
            .ins()
            .icmp(IntCC::SignedGreaterThanOrEqual, fuel, zero);
        builder
            .ins()
            .brif(cmp, out_of_gas_block, &[], continuation_block, &[]);
        builder.seal_block(out_of_gas_block);

        // If we ran out of gas then we call our out-of-gas intrinsic and it
        // figures out what to do. Note that this may raise a trap, or do
        // something like yield to an async runtime. In either case we don't
        // assume what happens and handle the case the intrinsic returns.
        //
        // Note that we save/reload fuel around this since the out-of-gas
        // intrinsic may alter how much fuel is in the system.
        builder.switch_to_block(out_of_gas_block);
        self.fuel_save_from_var(builder);
        let out_of_gas = self.builtin_functions.out_of_gas(builder.func);
        let vmctx = self.vmctx_val(&mut builder.cursor());
        builder.ins().call(out_of_gas, &[vmctx]);
        self.fuel_load_into_var(builder);
        builder.ins().jump(continuation_block, &[]);
        builder.seal_block(continuation_block);

        builder.switch_to_block(continuation_block);
    }

    fn epoch_function_entry(&mut self, builder: &mut FunctionBuilder<'_>) {
        debug_assert!(self.epoch_deadline_var.is_reserved_value());
        self.epoch_deadline_var = builder.declare_var(ir::types::I64);
        // Let epoch_check_full load the current deadline and call def_var

        debug_assert!(self.epoch_ptr_var.is_reserved_value());
        self.epoch_ptr_var = builder.declare_var(self.pointer_type());
        let epoch_ptr = self.epoch_ptr(builder);
        builder.def_var(self.epoch_ptr_var, epoch_ptr);

        // We must check for an epoch change when entering a
        // function. Why? Why aren't checks at loops sufficient to
        // bound runtime to O(|static program size|)?
        //
        // The reason is that one can construct a "zip-bomb-like"
        // program with exponential-in-program-size runtime, with no
        // backedges (loops), by building a tree of function calls: f0
        // calls f1 ten times, f1 calls f2 ten times, etc. E.g., nine
        // levels of this yields a billion function calls with no
        // backedges. So we can't do checks only at backedges.
        //
        // In this "call-tree" scenario, and in fact in any program
        // that uses calls as a sort of control flow to try to evade
        // backedge checks, a check at every function entry is
        // sufficient. Then, combined with checks at every backedge
        // (loop) the longest runtime between checks is bounded by the
        // straightline length of any function body.
        let continuation_block = builder.create_block();
        let cur_epoch_value = self.epoch_load_current(builder);
        self.epoch_check_full(builder, cur_epoch_value, continuation_block);
    }

    fn hook_malloc_exit(&mut self, builder: &mut FunctionBuilder, retvals: &[ir::Value]) {
        let check_malloc = self.builtin_functions.check_malloc(builder.func);
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let func_args = builder
            .func
            .dfg
            .block_params(builder.func.layout.entry_block().unwrap());
        let len = if func_args.len() < 3 {
            return;
        } else {
            // If a function named `malloc` has at least one argument, we assume the
            // first argument is the requested allocation size.
            func_args[2]
        };
        let retval = if retvals.len() < 1 {
            return;
        } else {
            retvals[0]
        };
        builder.ins().call(check_malloc, &[vmctx, retval, len]);
    }

    fn hook_free_exit(&mut self, builder: &mut FunctionBuilder) {
        let check_free = self.builtin_functions.check_free(builder.func);
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let func_args = builder
            .func
            .dfg
            .block_params(builder.func.layout.entry_block().unwrap());
        let ptr = if func_args.len() < 3 {
            return;
        } else {
            // If a function named `free` has at least one argument, we assume the
            // first argument is a pointer to memory.
            func_args[2]
        };
        builder.ins().call(check_free, &[vmctx, ptr]);
    }

    fn epoch_ptr(&mut self, builder: &mut FunctionBuilder<'_>) -> ir::Value {
        let vmctx = self.vmctx_val(&mut builder.cursor());
        self.alias_regions
            .vmctx()
            .epoch_ptr()
            .load(&mut builder.cursor(), vmctx)
    }

    fn epoch_load_current(&mut self, builder: &mut FunctionBuilder<'_>) -> ir::Value {
        let addr = builder.use_var(self.epoch_ptr_var);
        self.alias_regions
            .epoch_counter(&mut builder.cursor(), addr)
    }

    fn epoch_check(&mut self, builder: &mut FunctionBuilder<'_>) {
        let continuation_block = builder.create_block();

        // Load new epoch and check against the cached deadline.
        let cur_epoch_value = self.epoch_load_current(builder);
        self.epoch_check_cached(builder, cur_epoch_value, continuation_block);

        // At this point we've noticed that the epoch has exceeded our
        // cached deadline. However the real deadline may have been
        // updated (within another yield) during some function that we
        // called in the meantime, so reload the cache and check again.
        self.epoch_check_full(builder, cur_epoch_value, continuation_block);
    }

    fn epoch_check_cached(
        &mut self,
        builder: &mut FunctionBuilder,
        cur_epoch_value: ir::Value,
        continuation_block: ir::Block,
    ) {
        let new_epoch_block = builder.create_block();
        builder.set_cold_block(new_epoch_block);

        let epoch_deadline = builder.use_var(self.epoch_deadline_var);
        let cmp = builder.ins().icmp(
            IntCC::UnsignedGreaterThanOrEqual,
            cur_epoch_value,
            epoch_deadline,
        );
        builder
            .ins()
            .brif(cmp, new_epoch_block, &[], continuation_block, &[]);
        builder.seal_block(new_epoch_block);

        builder.switch_to_block(new_epoch_block);
    }

    fn epoch_check_full(
        &mut self,
        builder: &mut FunctionBuilder,
        cur_epoch_value: ir::Value,
        continuation_block: ir::Block,
    ) {
        // We keep the deadline cached in a register to speed the checks
        // in the common case (between epoch ticks) but we want to do a
        // precise check here by reloading the cache first.
        let vmstore_ctx = self.get_vmstore_context_ptr(builder);
        let deadline = self
            .alias_regions
            .vm_store_context()
            .epoch_deadline()
            .load(&mut builder.cursor(), vmstore_ctx);
        builder.def_var(self.epoch_deadline_var, deadline);
        self.epoch_check_cached(builder, cur_epoch_value, continuation_block);

        let new_epoch = self.builtin_functions.new_epoch(builder.func);
        let vmctx = self.vmctx_val(&mut builder.cursor());
        // new_epoch() returns the new deadline, so we don't have to
        // reload it.
        let call = builder.ins().call(new_epoch, &[vmctx]);
        let new_deadline = *builder.func.dfg.inst_results(call).first().unwrap();
        builder.def_var(self.epoch_deadline_var, new_deadline);
        builder.ins().jump(continuation_block, &[]);
        builder.seal_block(continuation_block);

        builder.switch_to_block(continuation_block);
    }

    /// Get the Memory for the given index.
    fn memory(&self, index: MemoryIndex) -> Memory {
        self.module.memories[index]
    }

    /// Get the Table for the given index.
    fn table(&self, index: TableIndex) -> Table {
        self.module.tables[index]
    }

    /// Cast the value to I64 and sign extend if necessary.
    ///
    /// Returns the value casted to I64.
    fn cast_index_to_i64(
        &self,
        pos: &mut FuncCursor<'_>,
        val: ir::Value,
        index_type: IndexType,
    ) -> ir::Value {
        match index_type {
            IndexType::I32 => pos.ins().uextend(I64, val),
            IndexType::I64 => val,
        }
    }

    /// Cast the wasm pointer `val`, with type `index_type`, to a host pointer
    /// type.
    ///
    /// Does not perform any in-bounds checks, so `val` must already be
    /// validated to be in-bounds.
    fn unchecked_cast_wasm_addr_to_native_addr(
        &self,
        pos: &mut FuncCursor<'_>,
        val: ir::Value,
        index_type: IndexType,
    ) -> ir::Value {
        match (self.pointer_type(), index_type) {
            (I32, IndexType::I32) | (I64, IndexType::I64) => val,
            (I32, IndexType::I64) => pos.ins().ireduce(I32, val),
            (I64, IndexType::I32) => pos.ins().uextend(I64, val),
            _ => unreachable!(),
        }
    }

    /// Convert the target pointer-sized integer `val` into the memory/table's index type.
    ///
    /// For memory, `val` is holding a memory length (or the `-1` `memory.grow`-failed sentinel).
    /// For table, `val` is holding a table length.
    ///
    /// This might involve extending or truncating it depending on the memory/table's
    /// index type and the target's pointer type.
    fn convert_pointer_to_index_type(
        &self,
        mut pos: FuncCursor<'_>,
        val: ir::Value,
        index_type: IndexType,
        // When it is a memory and the memory is using single-byte pages,
        // we need to handle the truncation differently. See comments below.
        //
        // When it is a table, this should be set to false.
        single_byte_pages: bool,
    ) -> ir::Value {
        let desired_type = index_type_to_ir_type(index_type);
        let pointer_type = self.pointer_type();
        assert_eq!(pos.func.dfg.value_type(val), pointer_type);

        // The current length is of type `pointer_type` but we need to fit it
        // into `desired_type`. We are guaranteed that the result will always
        // fit, so we just need to do the right ireduce/sextend here.
        if pointer_type == desired_type {
            val
        } else if pointer_type.bits() > desired_type.bits() {
            pos.ins().ireduce(desired_type, val)
        } else {
            // We have a 64-bit memory/table on a 32-bit host -- this combo doesn't
            // really make a whole lot of sense to do from a user perspective
            // but that is neither here nor there. We want to logically do an
            // unsigned extend *except* when we are given the `-1` sentinel,
            // which we must preserve as `-1` in the wider type.
            match single_byte_pages {
                false => {
                    // In the case that we have default page sizes, we can
                    // always sign extend, since valid memory lengths (in pages)
                    // never have their sign bit set, and so if the sign bit is
                    // set then this must be the `-1` sentinel, which we want to
                    // preserve through the extension.
                    //
                    // When it comes to table, `single_byte_pages` should have always been set to false.
                    // Then we simply do a signed extension.
                    pos.ins().sextend(desired_type, val)
                }
                true => {
                    // For single-byte pages, we have to explicitly check for
                    // `-1` and choose whether to do an unsigned extension or
                    // return a larger `-1` because there are valid memory
                    // lengths (in pages) that have the sign bit set.
                    let extended = pos.ins().uextend(desired_type, val);
                    let neg_one = pos.ins().iconst(desired_type, -1);
                    let is_failure = pos.ins().icmp_imm_s(IntCC::Equal, val, -1);
                    pos.ins().select(is_failure, neg_one, extended)
                }
            }
        }
    }

    fn table_get_funcref(
        &mut self,
        builder: &mut FunctionBuilder,
        table_index: TableIndex,
        index: ir::Value,
        cold_blocks: bool,
    ) -> ir::Value {
        let pointer_type = self.pointer_type();
        let table_data = self.get_or_create_table(builder.func, table_index);

        // To support lazy initialization of table
        // contents, we check for a null entry here, and
        // if null, we take a slow-path that invokes a
        // libcall.
        let (table_entry_addr, flags) =
            table_data.prepare_table_addr(self, builder, index, table_index);
        let value = builder.ins().load(pointer_type, flags, table_entry_addr, 0);

        if !self.tunables.table_lazy_init {
            return value;
        }
        let pointer_type = self.pointer_type();

        // Mask off the "initialized bit". See documentation on
        // FUNCREF_INIT_BIT in crates/environ/src/ref_bits.rs for more
        // details. Note that `FUNCREF_MASK` has type `usize` which may not be
        // appropriate for the target architecture. Right now its value is
        // always -2 so assert that part doesn't change and then thread through
        // -2 as the immediate.
        assert_eq!(FUNCREF_MASK as isize, -2);
        let value_masked = builder.ins().band_imm_u(value, Imm64::from(-2));

        let null_block = builder.create_block();
        let continuation_block = builder.create_block();
        if cold_blocks {
            builder.set_cold_block(null_block);
            builder.set_cold_block(continuation_block);
        }
        let result_param = builder.append_block_param(continuation_block, pointer_type);
        builder.set_cold_block(null_block);

        builder.ins().brif(
            value,
            continuation_block,
            &[value_masked.into()],
            null_block,
            &[],
        );
        builder.seal_block(null_block);

        builder.switch_to_block(null_block);
        let index_type = self.table(table_index).idx_type;
        let table_index = builder.ins().iconst(I32, table_index.index() as i64);
        let lazy_init = self
            .builtin_functions
            .table_get_lazy_init_func_ref(builder.func);
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let index = self.cast_index_to_i64(&mut builder.cursor(), index, index_type);
        let call_inst = builder.ins().call(lazy_init, &[vmctx, table_index, index]);
        let returned_entry = builder.func.dfg.inst_results(call_inst)[0];
        builder
            .ins()
            .jump(continuation_block, &[returned_entry.into()]);
        builder.seal_block(continuation_block);

        builder.switch_to_block(continuation_block);
        result_param
    }

    fn check_malloc_start(&mut self, builder: &mut FunctionBuilder) {
        let malloc_start = self.builtin_functions.malloc_start(builder.func);
        let vmctx = self.vmctx_val(&mut builder.cursor());
        builder.ins().call(malloc_start, &[vmctx]);
    }

    fn check_free_start(&mut self, builder: &mut FunctionBuilder) {
        let free_start = self.builtin_functions.free_start(builder.func);
        let vmctx = self.vmctx_val(&mut builder.cursor());
        builder.ins().call(free_start, &[vmctx]);
    }

    fn current_func_name(&self, builder: &mut FunctionBuilder) -> Option<&str> {
        let func_index = match &builder.func.name {
            ir::UserFuncName::User(user) => FuncIndex::from_u32(user.index),
            _ => {
                panic!("function name not a UserFuncName::User as expected")
            }
        };
        self.translation
            .debuginfo
            .name_section
            .func_names
            .get(&func_index)
            .copied()
    }

    /// Helper used when `!self.clif_instruction_traps_enabled()` is enabled to
    /// test whether the divisor is zero.
    fn guard_zero_divisor(&mut self, builder: &mut FunctionBuilder, rhs: ir::Value) {
        if self.clif_instruction_traps_enabled() {
            return;
        }
        self.trapz(builder, rhs, ir::TrapCode::INTEGER_DIVISION_BY_ZERO);
    }

    /// Helper used when `!self.clif_instruction_traps_enabled()` is enabled to
    /// test whether a signed division operation will raise a trap.
    fn guard_signed_divide(
        &mut self,
        builder: &mut FunctionBuilder,
        lhs: ir::Value,
        rhs: ir::Value,
    ) {
        if self.clif_instruction_traps_enabled() {
            return;
        }
        self.trapz(builder, rhs, ir::TrapCode::INTEGER_DIVISION_BY_ZERO);

        let ty = builder.func.dfg.value_type(rhs);
        let minus_one = builder.ins().iconst(ty, -1);
        let rhs_is_minus_one = builder.ins().icmp(IntCC::Equal, rhs, minus_one);
        let int_min = builder.ins().iconst(
            ty,
            match ty {
                I32 => i64::from(i32::MIN),
                I64 => i64::MIN,
                _ => unreachable!(),
            },
        );
        let lhs_is_int_min = builder.ins().icmp(IntCC::Equal, lhs, int_min);
        let is_integer_overflow = builder.ins().band(rhs_is_minus_one, lhs_is_int_min);
        self.conditionally_trap(builder, is_integer_overflow, ir::TrapCode::INTEGER_OVERFLOW);
    }

    /// Helper used when `!self.clif_instruction_traps_enabled()` is enabled to
    /// guard the traps from float-to-int conversions.
    fn guard_fcvt_to_int(
        &mut self,
        builder: &mut FunctionBuilder,
        ty: ir::Type,
        val: ir::Value,
        signed: bool,
    ) {
        assert!(!self.clif_instruction_traps_enabled());
        let val_ty = builder.func.dfg.value_type(val);
        let val = if val_ty == F64 {
            val
        } else {
            builder.ins().fpromote(F64, val)
        };
        let isnan = builder.ins().fcmp(FloatCC::NotEqual, val, val);
        self.trapnz(builder, isnan, ir::TrapCode::BAD_CONVERSION_TO_INTEGER);
        let val = self.trunc_f64(builder, val);
        let (lower_bound, upper_bound) = f64_cvt_to_int_bounds(signed, ty.bits());
        let lower_bound = builder.ins().f64const(lower_bound);
        let too_small = builder
            .ins()
            .fcmp(FloatCC::LessThanOrEqual, val, lower_bound);
        self.trapnz(builder, too_small, ir::TrapCode::INTEGER_OVERFLOW);
        let upper_bound = builder.ins().f64const(upper_bound);
        let too_large = builder
            .ins()
            .fcmp(FloatCC::GreaterThanOrEqual, val, upper_bound);
        self.trapnz(builder, too_large, ir::TrapCode::INTEGER_OVERFLOW);
    }

    /// Get the `ir::Type` for a `VMSharedTypeIndex`.
    pub(crate) fn vmshared_type_index_ty(&self) -> Type {
        Type::int_with_byte_size(self.offsets.size_of_vmshared_type_index().into()).unwrap()
    }

    /// Given a `ModuleInternedTypeIndex`, emit code to get the corresponding
    /// `VMSharedTypeIndex` at runtime.
    pub(crate) fn module_interned_to_shared_ty(
        &mut self,
        pos: &mut FuncCursor,
        interned_ty: ModuleInternedTypeIndex,
    ) -> ir::Value {
        let vmctx = self.vmctx_val(pos);
        // Load the base pointer of the array of `VMSharedTypeIndex`es.
        let shared_indices = self.alias_regions.vmctx().type_ids().load(pos, vmctx);

        // Calculate the offset in that array for this type's entry.

        // Load the`VMSharedTypeIndex` that this `ModuleInternedTypeIndex` is
        // associated with at runtime from the array.
        self.alias_regions
            .type_ids_array_element(pos, shared_indices, interned_ty)
    }

    /// Does this function need a GC heap?
    pub fn needs_gc_heap(&self) -> bool {
        self.needs_gc_heap
    }

    /// Get the number of Wasm parameters for the given function.
    pub(crate) fn num_params_for_func(&self, function_index: FuncIndex) -> usize {
        let ty = self.module.functions[function_index]
            .signature
            .unwrap_module_type_index();
        self.types[ty].unwrap_func().params().len()
    }

    /// Get the number of Wasm parameters for the given function type.
    ///
    /// Panics on non-function types.
    pub(crate) fn num_params_for_function_type(&self, type_index: TypeIndex) -> usize {
        let ty = self.module.types[type_index].unwrap_module_type_index();
        self.types[ty].unwrap_func().params().len()
    }

    /// Initialize the state slot with an empty layout.
    pub(crate) fn create_state_slot(&mut self, builder: &mut FunctionBuilder) {
        if self.tunables.debug_guest {
            let frame_builder = FrameStateSlotBuilder::new(self.key, self.pointer_type().bytes());

            // Initially zero-size and with no descriptor; we will fill in
            // this info once we're done with the function body.
            let slot = builder
                .func
                .create_sized_stack_slot(ir::StackSlotData::new_with_key(
                    ir::StackSlotKind::ExplicitSlot,
                    0,
                    0,
                    ir::StackSlotKey::new(self.key.into_raw_u64()),
                ));

            self.state_slot = Some((slot, frame_builder));
        }
    }

    fn memflags_for_debug_slot_value_wasm_ty(&self, ty: WasmValType) -> MemFlagsData {
        // Store vectors in little-endian format: this is
        // universally supported, while native or
        // big-endian formats may not be in all cases
        // (e.g. Pulley on s390x).
        let mut flags = MemFlagsData::new().with_notrap();
        if ty == WasmValType::V128 {
            flags.set_endianness(Endianness::Little);
        }
        flags
    }

    fn memflags_for_debug_slot_value_clif_ty(&self, ty: ir::Type) -> MemFlagsData {
        let mut flags = MemFlagsData::new().with_notrap();
        if ty.is_vector() {
            flags.set_endianness(Endianness::Little);
        }
        flags
    }

    /// Update the state slot layout with a new layout given a local.
    pub(crate) fn add_state_slot_local(
        &mut self,
        builder: &mut FunctionBuilder,
        ty: WasmValType,
        init: Option<ir::Value>,
    ) {
        if let Some((slot, b)) = &mut self.state_slot {
            let offset = b.add_local(FrameValType::from(ty));
            if let Some(init) = init {
                let slot = *slot;
                let region = self.alias_regions.stack_slot_region(builder.func, slot);
                let address = builder
                    .ins()
                    .stack_addr(self.pointer_type(), slot, offset.offset());
                let flags = self
                    .memflags_for_debug_slot_value_wasm_ty(ty)
                    .with_alias_region(Some(region));
                builder.ins().store(flags, init, address, 0);
            }
        }
    }

    fn update_state_slot_stack(
        &mut self,
        validator: &FuncValidator<impl WasmModuleResources>,
        builder: &mut FunctionBuilder,
    ) -> WasmResult<()> {
        // Take ownership of the state-slot builder temporarily rather
        // than mutably borrowing so we can invoke a method below.
        if let Some((slot, mut b)) = self.state_slot.take() {
            // If the stack-shape stack is shorter than the value
            // stack, that means that values were popped and then new
            // values were pushed; hence, these operand-stack values
            // are "dirty" and need to be flushed to the stackslot.
            //
            // N.B.: note that we explicitly GC-root instrumentation
            // slots, so we do not need to synchronize the canonical GC
            // refs across may-GC points; the values will be separately
            // updated by a GC pass in these slots.
            for i in self.stacks.stack_shape.len()..self.stacks.stack.len() {
                let parent_shape = i
                    .checked_sub(1)
                    .map(|parent_idx| self.stacks.stack_shape[parent_idx]);
                if let Some(this_ty) = validator
                    .get_operand_type(self.stacks.stack.len() - i - 1)
                    .expect("Index should not be out of range")
                {
                    let wasm_ty = self.convert_valtype(this_ty)?;
                    let (this_shape, offset) =
                        b.push_stack(parent_shape, FrameValType::from(wasm_ty));
                    self.stacks.stack_shape.push(this_shape);

                    let value = self.stacks.stack[i];
                    let region = self.alias_regions.stack_slot_region(builder.func, slot);
                    let address =
                        builder
                            .ins()
                            .stack_addr(self.pointer_type(), slot, offset.offset());
                    let flags = self
                        .memflags_for_debug_slot_value_wasm_ty(wasm_ty)
                        .with_alias_region(Some(region));
                    builder.ins().store(flags, value, address, 0);
                } else {
                    // Unreachable code with unknown type -- no
                    // flushes for this or later-pushed values.
                    break;
                }
            }

            self.state_slot = Some((slot, b));
        }

        Ok(())
    }

    pub(crate) fn debug_tags(&self, srcloc: ir::SourceLoc) -> Vec<ir::DebugTag> {
        if let Some((slot, _b)) = &self.state_slot {
            self.stacks.assert_debug_stack_is_synced();
            let stack_shape = self
                .stacks
                .stack_shape
                .last()
                .map(|s| s.raw())
                .unwrap_or(u32::MAX);
            // Convert component-relative srcloc to module-relative
            // Wasm PC for the frame table. The srcloc on the builder
            // remains component-relative for native DWARF and other
            // purposes, but the frame table must be module-relative
            // because the guest-debug API presents a purely core-Wasm
            // view of the world where components are deconstructed
            // into core Wasm modules.
            let component_pc = ComponentPC::new(srcloc.bits());
            let module_pc = component_pc.to_module_pc(self.wasm_module_offset);
            vec![
                ir::DebugTag::StackSlot(*slot),
                ir::DebugTag::User(module_pc.raw()),
                ir::DebugTag::User(stack_shape),
            ]
        } else {
            vec![]
        }
    }

    fn finish_debug_metadata(&self, builder: &mut FunctionBuilder) {
        if let Some((slot, b)) = &self.state_slot {
            builder.func.sized_stack_slots[*slot].size = b.size();
        }
    }

    /// Store a new value for a local in the state slot, if present.
    pub(crate) fn state_slot_local_set(
        &mut self,
        builder: &mut FunctionBuilder,
        local: u32,
        value: ir::Value,
    ) {
        let Some((slot, offset)) = self
            .state_slot
            .as_ref()
            .map(|(slot, b)| (*slot, b.local_offset(local)))
        else {
            return;
        };
        let region = self.alias_regions.stack_slot_region(builder.func, slot);
        let address = builder
            .ins()
            .stack_addr(self.pointer_type(), slot, offset.offset());
        let ty = builder.func.dfg.value_type(value);
        let flags = self
            .memflags_for_debug_slot_value_clif_ty(ty)
            .with_alias_region(Some(region));
        builder.ins().store(flags, value, address, 0);
    }

    fn update_state_slot_vmctx(&mut self, builder: &mut FunctionBuilder) {
        if let &Some((slot, _)) = &self.state_slot {
            let vmctx = self.vmctx_val(&mut builder.cursor());
            // N.B.: we always store vmctx at offset 0 in the slot. This is
            // relied upon in `crates/wasmtime/src/runtime/debug.rs` in
            // `raw_instance()`. See also the slot layout computation in
            // `crates/environ/src/`.
            //
            // This is a native-endian store because it is read by host code
            // directly as a pointer.
            let region = self.alias_regions.stack_slot_region(builder.func, slot);
            let address = builder.ins().stack_addr(self.pointer_type(), slot, 0);
            let flags = ir::MemFlagsData::new()
                .with_notrap()
                .with_alias_region(Some(region));
            builder.ins().store(flags, vmctx, address, 0);
        }
    }

    pub(crate) fn wasm_reference_type(&self, reference: WasmRefType) -> (ir::Type, bool) {
        if wasmtime_environ::uses_transaction_offset_abi(self.tunables, WasmValType::Ref(reference)) {
            (I64, !reference.heap_type.is_bottom())
        } else {
            let ty = crate::reference_type(reference.heap_type, self.pointer_type());
            (ty, self.val_ty_needs_stack_map(WasmValType::Ref(reference)))
        }
    }

    pub(crate) fn mark_transaction_object_reference(
        &self,
        builder: &mut FunctionBuilder<'_>,
        value: ir::Value,
    ) {
        if self.tunables.uses_persistent_offset() {
            debug_assert_eq!(builder.func.dfg.value_type(value), I64);
            builder.declare_value_needs_stack_map(value);
        }
    }

    pub(crate) fn val_ty_needs_stack_map(&self, ty: WasmValType) -> bool {
        if wasmtime_environ::uses_transaction_offset_abi(self.tunables, ty) {
            return matches!(ty, WasmValType::Ref(r) if !r.heap_type.is_bottom());
        }
        match ty {
            WasmValType::Ref(r) if r.is_transactional_ref() => {
                r.heap_type.top() == WasmHeapTopType::Extern && !r.heap_type.is_bottom()
            }
            WasmValType::Ref(r) => self.heap_ty_needs_stack_map(r.heap_type),
            _ => false,
        }
    }

    fn transaction_produced_value(
        &self,
        builder: &mut FunctionBuilder<'_>,
        value: ir::Value,
        ty: WasmValType,
    ) -> ir::Value {
        if self.val_ty_needs_stack_map(ty) {
            builder.declare_value_needs_stack_map(value);
        }
        value
    }

    pub(crate) fn heap_ty_needs_stack_map(&self, ty: WasmHeapType) -> bool {
        ty.is_vmgcref_type_and_not_i31() && !ty.is_bottom()
    }
}

impl TranslateTrap<VMOffsets<u8>> for FuncEnvironment<'_> {
    fn compiler(&self) -> &Compiler {
        &self.compiler
    }

    fn vmctx_val(&mut self, pos: &mut FuncCursor<'_>) -> ir::Value {
        pos.func
            .special_param(ir::ArgumentPurpose::VMContext)
            .expect("Missing vmctx parameter")
    }

    fn alias_regions(&mut self) -> &mut AliasRegions<VMOffsets<u8>> {
        &mut self.alias_regions
    }

    fn builtin_funcref(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        index: BuiltinFunctionIndex,
    ) -> ir::FuncRef {
        self.builtin_functions.load_builtin(builder.func, index)
    }

    fn debug_tags(&self, srcloc: ir::SourceLoc) -> Vec<ir::DebugTag> {
        FuncEnvironment::debug_tags(self, srcloc)
    }
}

#[derive(Default)]
pub(crate) struct WasmEntities {
    /// Map from a Wasm memory index to its `Heap` implementation in the
    /// Cranelift function we are building.
    pub(crate) memories: SecondaryMap<MemoryIndex, PackedOption<Heap>>,

    /// Map from an (interned) Wasm type index from this module to its
    /// `ir::SigRef` in the Cranelift function we are building.
    pub(crate) sig_refs: SecondaryMap<ModuleInternedTypeIndex, PackedOption<ir::SigRef>>,

    /// Map from a defined Wasm function index to its associated function
    /// reference in the Cranelift function we are building.
    pub(crate) defined_func_refs: SecondaryMap<DefinedFuncIndex, PackedOption<ir::FuncRef>>,

    /// Map from an imported Wasm function index for which we statically know
    /// which function will always be used to satisfy that import to its
    /// associated function reference in the Cranelift function we are building.
    pub(crate) imported_func_refs: SecondaryMap<FuncIndex, PackedOption<ir::FuncRef>>,

    /// Map from a Wasm table index to its associated implementation in the
    /// Cranelift function we are building.
    pub(crate) tables: SecondaryMap<TableIndex, Option<TableData>>,
}

macro_rules! define_get_or_create_methods {
    ( $( $name:ident ( $map:ident ) : $create:ident : $key:ty => $val:ty ; )* ) => {
        $(
            pub(crate) fn $name(&mut self, func: &mut ir::Function, key: $key) -> $val {
                match self.entities.$map[key].clone().into() {
                    Some(val) => val,
                    None => {
                        let val = self.$create(func, key);
                        self.entities.$map[key] = Some(val.clone()).into();
                        val
                    }
                }
            }
        )*
    };
}

impl FuncEnvironment<'_> {
    define_get_or_create_methods! {
        get_or_create_heap(memories) : make_heap : MemoryIndex => Heap;
        get_or_create_interned_sig_ref(sig_refs) : make_sig_ref : ModuleInternedTypeIndex => ir::SigRef;
        get_or_create_defined_func_ref(defined_func_refs) : make_defined_func_ref : DefinedFuncIndex => ir::FuncRef;
        get_or_create_imported_func_ref(imported_func_refs) : make_imported_func_ref : FuncIndex => ir::FuncRef;
        get_or_create_table(tables) : make_table : TableIndex => TableData;
    }

    fn get_const_value_for_global(&mut self, index: GlobalIndex) -> Option<GlobalConstValue> {
        let ty = self.module.globals[index].wasm_ty;

        if !ty.is_vmgcref_type() && !self.module.globals[index].mutability {
            if let Some(index) = self.module.defined_global_index(index) {
                if let Ok(i) = self
                    .module
                    .global_initializers
                    .binary_search_by_key(&index, |(def_index, _)| *def_index)
                {
                    let (_, value) = self.module.global_initializers[i];
                    return Some(value);
                }
            }
        }

        None
    }

    pub(crate) fn get_or_create_sig_ref(
        &mut self,
        func: &mut ir::Function,
        ty: TypeIndex,
    ) -> ir::SigRef {
        let ty = self.module.types[ty].unwrap_module_type_index();
        self.get_or_create_interned_sig_ref(func, ty)
    }

    fn make_sig_ref(
        &mut self,
        func: &mut ir::Function,
        index: ModuleInternedTypeIndex,
    ) -> ir::SigRef {
        let wasm_func_ty = self.types[index].unwrap_func();
        let sig = crate::wasm_call_signature(self.isa, wasm_func_ty, &self.tunables);
        let sig_ref = func.import_signature(sig);
        self.sig_ref_to_ty[sig_ref] = Some(wasm_func_ty);
        sig_ref
    }

    fn make_defined_func_ref(
        &mut self,
        func: &mut ir::Function,
        def_func_index: DefinedFuncIndex,
    ) -> ir::FuncRef {
        let func_index = self.module.func_index(def_func_index);

        let ty = self.module.functions[func_index]
            .signature
            .unwrap_module_type_index();
        let signature = self.get_or_create_interned_sig_ref(func, ty);

        let key = FuncKey::DefinedWasmFunction(self.translation.module_index(), def_func_index);
        let (namespace, index) = key.into_raw_parts();
        let name = ir::ExternalName::User(
            func.declare_imported_user_function(ir::UserExternalName { namespace, index }),
        );

        func.import_function(ir::ExtFuncData {
            name,
            signature,
            colocated: true,
            patchable: false,
        })
    }

    fn make_imported_func_ref(
        &mut self,
        func: &mut ir::Function,
        func_index: FuncIndex,
    ) -> ir::FuncRef {
        assert!(self.module.is_imported_function(func_index));
        assert!(self.translation.known_imported_functions[func_index].is_some());

        let ty = self.module.functions[func_index]
            .signature
            .unwrap_module_type_index();
        let signature = self.get_or_create_interned_sig_ref(func, ty);

        let key = match self.translation.known_imported_functions[func_index] {
            Some(KnownFunc::FuncKey(key @ FuncKey::DefinedWasmFunction(..))) => key,

            Some(KnownFunc::FuncKey(key @ FuncKey::UnsafeIntrinsic(..))) => key,

            Some(ref f) => {
                panic!("unexpected kind of known-import function: {f:?}")
            }

            None => panic!(
                "cannot make an `ir::FuncRef` for a function import that is not statically known"
            ),
        };

        let (namespace, index) = key.into_raw_parts();
        let name = ir::ExternalName::User(
            func.declare_imported_user_function(ir::UserExternalName { namespace, index }),
        );

        func.import_function(ir::ExtFuncData {
            name,
            signature,
            colocated: true,
            patchable: false,
        })
    }

    fn make_heap(&mut self, func: &mut ir::Function, index: MemoryIndex) -> Heap {
        let memory = self.module.memories[index];
        let (base, bound) = self.make_heap_base_bound(func, index);
        self.heaps.push(HeapData {
            base,
            bound,
            kind: MemoryKind::LinearMemory,
            memory,
        })
    }

    fn make_heap_base_bound(
        &mut self,
        func: &mut ir::Function,
        index: MemoryIndex,
    ) -> (VmctxLoadChain, VmctxLoadChain) {
        let memory = self.module.memories[index];
        let is_shared = memory.shared;

        // The base pointer load is `can_move`, and additionally `readonly` when
        // this memory's base can never move.
        let memory_tunables = MemoryTunables::new(self.tunables, MemoryKind::LinearMemory);
        let base_readonly = !memory.memory_may_move(&memory_tunables);

        if let Some(def_index) = self.module.defined_memory_index(index) {
            if is_shared {
                // As with imported memory, the `VMMemoryDefinition` for a
                // shared memory is stored elsewhere. We store a `*mut
                // VMMemoryDefinition` to it and dereference that when
                // atomically growing it.
                let mem = self
                    .alias_regions
                    .vmctx()
                    .memories(def_index)
                    .to_deferred_load(func);
                let base = self
                    .alias_regions
                    .vm_memory_definition()
                    .base()
                    .can_move()
                    .readonly_if(base_readonly)
                    .to_deferred_load(func);
                let len = self
                    .alias_regions
                    .vm_memory_definition()
                    .current_length()
                    .to_deferred_load(func);
                (
                    VmctxLoadChain::new(smallvec![mem, base]),
                    VmctxLoadChain::new(smallvec![mem, len]),
                )
            } else {
                // A defined, owned memory's `VMMemoryDefinition` is inlined into
                // the `vmctx` at an absolute offset, so its fields are loaded
                // relative to the `vmctx` itself: fold that offset into each
                // field's offset.
                let owned_index = self.module.owned_memory_index(def_index);
                let vmctx_off = self.offsets.owned_memories().at(owned_index);
                let base = self
                    .alias_regions
                    .vm_memory_definition()
                    .base()
                    .can_move()
                    .readonly_if(base_readonly)
                    .relative_to(vmctx_off)
                    .to_deferred_load(func);
                let len = self
                    .alias_regions
                    .vm_memory_definition()
                    .current_length()
                    .relative_to(vmctx_off)
                    .to_deferred_load(func);
                (
                    VmctxLoadChain::new(smallvec![base]),
                    VmctxLoadChain::new(smallvec![len]),
                )
            }
        } else {
            let import_off = self.offsets.imported_memories().at(index);
            let mem = self
                .alias_regions
                .vm_memory_import()
                .from()
                .relative_to(import_off)
                .to_deferred_load(func);
            let base = self
                .alias_regions
                .vm_memory_definition()
                .base()
                .can_move()
                .readonly_if(base_readonly)
                .to_deferred_load(func);
            let len = self
                .alias_regions
                .vm_memory_definition()
                .current_length()
                .to_deferred_load(func);
            (
                VmctxLoadChain::new(smallvec![mem, base]),
                VmctxLoadChain::new(smallvec![mem, len]),
            )
        }
    }

    fn make_table(&mut self, func: &mut ir::Function, index: TableIndex) -> TableData {
        let table = self.module.tables[index];
        let element_size = if table.ref_type.is_vmgcref_type() {
            // For GC-managed references, tables store `Option<VMGcRef>`s.
            ir::types::I32.bytes()
        } else {
            self.wasm_reference_type(table.ref_type).0.bytes()
        };
        let (base, bound) = self.make_table_base_bound(func, index);
        TableData {
            base,
            bound,
            element_size,
        }
    }

    fn make_table_base_bound(
        &mut self,
        func: &mut ir::Function,
        index: TableIndex,
    ) -> (VmctxLoadChain, TableSize) {
        let table = self.module.tables[index];
        let bound_ty = ir::Type::int(
            u16::from(self.offsets.size_of_vmtable_definition_current_elements()) * 8,
        )
        .unwrap();

        // A fixed-size table can't be resized, so its base address won't change
        // and its base load is `readonly` and `can_move`.
        let is_static = Some(table.limits.min) == table.limits.max;

        if let Some(def_index) = self.module.defined_table_index(index) {
            // A defined table's `VMTableDefinition` is inlined into the vmctx,
            // reached at an absolute `vmctx` offset.
            let vmctx_off = self.offsets.tables().at(def_index);
            let base = VmctxLoadChain::new(smallvec![
                self.alias_regions
                    .vm_table_definition()
                    .base()
                    .readonly_if(is_static)
                    .can_move_if(is_static)
                    .relative_to(vmctx_off)
                    .to_deferred_load(func)
            ]);
            let bound = if is_static {
                TableSize::Static {
                    bound: table.limits.min,
                }
            } else {
                TableSize::Dynamic {
                    bound: VmctxLoadChain::new(smallvec![
                        self.alias_regions
                            .vm_table_definition()
                            .current_elements()
                            .cast(bound_ty)
                            .relative_to(vmctx_off)
                            .to_deferred_load(func)
                    ]),
                }
            };
            (base, bound)
        } else {
            // An imported table is reached through a `*mut VMTableDefinition`
            // loaded from the `vmctx`.
            let import_off = self.offsets.imported_tables().at(index);
            let from = self
                .alias_regions
                .vm_table_import()
                .from()
                .relative_to(import_off)
                .to_deferred_load(func);
            let base = VmctxLoadChain::new(smallvec![
                from,
                self.alias_regions
                    .vm_table_definition()
                    .base()
                    .readonly_if(is_static)
                    .can_move_if(is_static)
                    .to_deferred_load(func),
            ]);
            let bound = if is_static {
                TableSize::Static {
                    bound: table.limits.min,
                }
            } else {
                TableSize::Dynamic {
                    bound: VmctxLoadChain::new(smallvec![
                        from,
                        self.alias_regions
                            .vm_table_definition()
                            .current_elements()
                            .cast(bound_ty)
                            .to_deferred_load(func),
                    ]),
                }
            };
            (base, bound)
        }
    }

    /// Get the type index associated with an exception object.
    pub(crate) fn exception_type_from_tag(&self, tag: TagIndex) -> EngineOrModuleTypeIndex {
        self.module.tags[tag].exception
    }

    /// Get the parameter arity of the associated function type for the given tag.
    pub(crate) fn tag_param_arity(&self, tag: TagIndex) -> usize {
        let func_ty = self.module.tags[tag].signature.unwrap_module_type_index();
        let func_ty = self
            .types
            .unwrap_func(func_ty)
            .expect("already validated to refer to a function type");
        func_ty.params().len()
    }

    /// Get the runtime instance ID and defined-tag ID in that
    /// instance for a particular static tag ID.
    pub(crate) fn get_instance_and_tag(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        tag_index: TagIndex,
    ) -> (ir::Value, ir::Value) {
        if let Some(defined_tag_index) = self.module.defined_tag_index(tag_index) {
            // Our own tag -- we only need to get our instance ID.
            let builtin = self.builtin_functions.get_instance_id(builder.func);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let call = builder.ins().call(builtin, &[vmctx]);
            let instance_id = builder.func.dfg.inst_results(call)[0];
            let tag_id = builder
                .ins()
                .iconst(I32, i64::from(defined_tag_index.as_u32()));
            (instance_id, tag_id)
        } else {
            // An imported tag -- we need to load the VMTagImport struct.
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let import_off = self.offsets.imported_tags().at(tag_index);
            let from_vmctx = self
                .alias_regions
                .vm_tag_import()
                .vmctx()
                .relative_to(import_off)
                .load(&mut builder.cursor(), vmctx);
            let index = self
                .alias_regions
                .vm_tag_import()
                .index()
                .relative_to(import_off)
                .load(&mut builder.cursor(), vmctx);
            let builtin = self.builtin_functions.get_instance_id(builder.func);
            let call = builder.ins().call(builtin, &[from_vmctx]);
            let from_instance_id = builder.func.dfg.inst_results(call)[0];
            (from_instance_id, index)
        }
    }
}

struct Call<'a, 'func, 'module_env> {
    builder: &'a mut FunctionBuilder<'func>,
    env: &'a mut FuncEnvironment<'module_env>,
    srcloc: ir::SourceLoc,
    tail: bool,
}

enum CheckIndirectCallTypeSignature {
    Runtime,
    StaticMatch {
        /// Whether or not the funcref may be null or if it's statically known
        /// to not be null.
        may_be_null: bool,
    },
    StaticTrap,
}

type CallRets = SmallVec<[ir::Value; 4]>;

/// The table namespace selected by a transactional indirect call.
///
/// Keeping the two index types separate prevents an index in one entity space
/// from being accidentally used to access the other one.
#[derive(Clone, Copy)]
pub(crate) enum TransactionCallTable {
    Ordinary(TableIndex),
    Transactional(TTableIndex),
}

impl<'a, 'func, 'module_env> Call<'a, 'func, 'module_env> {
    /// Create a new `Call` site that will do regular, non-tail calls.
    pub fn new(
        builder: &'a mut FunctionBuilder<'func>,
        env: &'a mut FuncEnvironment<'module_env>,
        srcloc: ir::SourceLoc,
    ) -> Self {
        Call {
            builder,
            env,
            srcloc,
            tail: false,
        }
    }

    /// Create a new `Call` site that will perform tail calls.
    pub fn new_tail(
        builder: &'a mut FunctionBuilder<'func>,
        env: &'a mut FuncEnvironment<'module_env>,
        srcloc: ir::SourceLoc,
    ) -> Self {
        Call {
            builder,
            env,
            srcloc,
            tail: true,
        }
    }

    /// Do a Wasm-level direct call to the given callee function.
    pub fn direct_call(
        mut self,
        callee_index: FuncIndex,
        sig_ref: ir::SigRef,
        wasm_call_args: &[ir::Value],
    ) -> WasmResult<Reachability<CallRets>> {
        let mut real_call_args = Vec::with_capacity(wasm_call_args.len() + 2);
        let caller_vmctx = self
            .builder
            .func
            .special_param(ArgumentPurpose::VMContext)
            .unwrap();

        // Handle direct calls to locally-defined functions.
        if let Some(def_func_index) = self.env.module.defined_func_index(callee_index) {
            // First append the callee vmctx address, which is the same as the caller vmctx in
            // this case.
            real_call_args.push(caller_vmctx);

            // Then append the caller vmctx address.
            real_call_args.push(caller_vmctx);

            // Then append the regular call arguments.
            real_call_args.extend_from_slice(wasm_call_args);

            // Finally, make the direct call!
            let callee = self
                .env
                .get_or_create_defined_func_ref(self.builder.func, def_func_index);
            return Ok(Reachability::Reachable(
                self.direct_call_inst(callee, &real_call_args),
            ));
        }

        // Handle direct calls to imported functions. We use an indirect call
        // so that we don't have to patch the code at runtime.

        // First append the callee vmctx address.
        let vmctx = self.env.vmctx_val(&mut self.builder.cursor());
        let import_off = self.env.offsets.imported_functions().at(callee_index);
        let callee_vmctx = self
            .env
            .alias_regions
            .vm_function_import()
            .vmctx()
            .relative_to(import_off)
            .load(&mut self.builder.cursor(), vmctx);
        real_call_args.push(callee_vmctx);
        real_call_args.push(caller_vmctx);

        // Then append the Wasm call arguments.
        real_call_args.extend_from_slice(wasm_call_args);

        // If we statically know the imported function (e.g. this is a
        // component-to-component call where we statically know both components)
        // then we can avoid doing an indirect call.
        match self.env.translation.known_imported_functions[callee_index].as_ref() {
            // The import is always a compile-time builtin intrinsic. Make a
            // direct call to that function (presumably it will eventually be
            // inlined).
            Some(KnownFunc::FuncKey(FuncKey::UnsafeIntrinsic(abi, intrinsic))) => {
                let callee = self
                    .env
                    .get_or_create_imported_func_ref(self.builder.func, callee_index);
                if self.can_directly_inline_unsafe_intrinsic(*abi) {
                    let isa = self.env.compiler.isa();
                    let tunables = self.env.compiler.tunables();
                    let mut intrinsic_compiler =
                        super::compiler::component::UnsafeIntrinsicCompiler {
                            builder: self.builder,
                            isa,
                            tunables,
                            traps: self.env,
                            phantom: PhantomData,
                        };
                    let result = intrinsic_compiler
                        .translate(*intrinsic, &real_call_args)
                        .unwrap();
                    Ok(Reachability::Reachable(result.into_iter().collect()))
                } else {
                    Ok(Reachability::Reachable(
                        self.direct_call_inst(callee, &real_call_args),
                    ))
                }
            }

            // The import is always satisfied with the given defined Wasm
            // function, so do a direct call to that function! (Although we take
            // care to still pass its `funcref`'s `vmctx` as the callee `vmctx`
            // in `real_call_args` and not the caller's.)
            Some(KnownFunc::FuncKey(FuncKey::DefinedWasmFunction(..))) => {
                let callee = self
                    .env
                    .get_or_create_imported_func_ref(self.builder.func, callee_index);
                Ok(Reachability::Reachable(
                    self.direct_call_inst(callee, &real_call_args),
                ))
            }

            // Fused adapter intrinsics that are lowered inline rather than
            // called.
            Some(KnownFunc::FactIntrinsic(intrinsic)) => {
                match intrinsic {
                    FactInlineIntrinsic::Trap(trap) => {
                        self.env
                            .trap(self.builder, crate::env_trap_to_clif_trap(*trap));
                        return Ok(Reachability::Unreachable);
                    }

                    // The guest-to-guest sync fast path: these adapter
                    // intrinsics are lowered inline rather than called, but
                    // only when concurrency support is enabled (the deferred
                    // thread state only exists then) and this isn't a tail call
                    // (the deferred frame must outlive the call). Otherwise
                    // fall back to the indirect call, which is also the
                    // out-of-line slow path the inline `exit` branches to.
                    FactInlineIntrinsic::EnterSyncCall if self.env.tunables.concurrency_support => {
                        debug_assert!(!self.tail);
                        return Ok(Reachability::Reachable(
                            self.lower_fact_enter_sync_call(&real_call_args),
                        ));
                    }
                    FactInlineIntrinsic::ExitSyncCall if self.env.tunables.concurrency_support => {
                        debug_assert!(!self.tail);
                        return Ok(Reachability::Reachable(self.lower_fact_exit_sync_call(
                            callee_index,
                            sig_ref,
                            &real_call_args,
                        )));
                    }
                    FactInlineIntrinsic::EnterSyncCall | FactInlineIntrinsic::ExitSyncCall => {}
                }
                let import_off = self.env.offsets.imported_functions().at(callee_index);
                let func_addr = self
                    .env
                    .alias_regions
                    .vm_function_import()
                    .wasm_call()
                    .relative_to(import_off)
                    .load(&mut self.builder.cursor(), vmctx);
                Ok(Reachability::Reachable(self.indirect_call_inst(
                    sig_ref,
                    func_addr,
                    &real_call_args,
                )))
            }

            Some(key) => panic!("unexpected kind of known-import function: {key:?}"),

            // Unknown import function or this module is instantiated many times
            // and with different functions. Either way, we have to do the
            // indirect call.
            None => {
                let import_off = self.env.offsets.imported_functions().at(callee_index);
                let func_addr = self
                    .env
                    .alias_regions
                    .vm_function_import()
                    .wasm_call()
                    .relative_to(import_off)
                    .load(&mut self.builder.cursor(), vmctx);
                Ok(Reachability::Reachable(self.indirect_call_inst(
                    sig_ref,
                    func_addr,
                    &real_call_args,
                )))
            }
        }
    }

    /// Determines if a direct inline-during-translation is possible for a call
    /// made to an `UnsafeIntrinsic`.
    ///
    /// This only happens in "normal" circumstances where it's considered safe
    /// to bypass the otherwise off-by-default Cranelift inliner that Wasmtime
    /// has. This is a performance optimization to avoid needing to turn on all
    /// of inlining to get the performance benefit of inlining unsafe
    /// intrinsics. The fallback of issuing a `call` to the intrinsic is always
    /// suitable to do and is used in situations where the call instruction may
    /// have extra context.
    fn can_directly_inline_unsafe_intrinsic(&self, abi: wasmtime_environ::Abi) -> bool {
        abi == wasmtime_environ::Abi::Wasm && !self.tail && !self.env.tunables.debug_guest
    }

    /// Inline lowering of a FACT adapter's `enter-sync-call` intrinsic, which
    /// defers the heavyweight task bookkeeping the `enter_sync_call` libcall
    /// would otherwise do eagerly.
    ///
    /// `real_call_args` is `[callee_vmctx, caller_vmctx, caller_instance,
    /// callee_async, callee_instance]`.
    fn lower_fact_enter_sync_call(&mut self, real_call_args: &[ir::Value]) -> CallRets {
        let vmctx = self.env.vmctx_val(&mut self.builder.cursor());
        let slot = crate::component_sync_call::enter(
            self.builder,
            &mut self.env.alias_regions,
            vmctx,
            crate::component_sync_call::EnterArgs {
                caller_instance: real_call_args[2],
                callee_async: real_call_args[3],
                callee_instance: real_call_args[4],
            },
        );

        debug_assert!(self.env.fact_sync_call_slot.is_none());
        self.env.fact_sync_call_slot = Some(slot);
        CallRets::new()
    }

    /// Inline lowering of a FACT adapter's `exit-sync-call` intrinsic, the
    /// counterpart to `lower_fact_enter_sync_call`.
    fn lower_fact_exit_sync_call(
        &mut self,
        callee_index: FuncIndex,
        sig_ref: ir::SigRef,
        real_call_args: &[ir::Value],
    ) -> CallRets {
        let slot = self
            .env
            .fact_sync_call_slot
            .take()
            .expect("inline exit-sync-call without a matching enter-sync-call");
        let vmctx = self.env.vmctx_val(&mut self.builder.cursor());
        let slow = crate::component_sync_call::exit(
            self.builder,
            &mut self.env.alias_regions,
            vmctx,
            slot,
        );

        let import_off = self.env.offsets.imported_functions().at(callee_index);
        let func_addr = self
            .env
            .alias_regions
            .vm_function_import()
            .wasm_call()
            .relative_to(import_off)
            .load(&mut self.builder.cursor(), vmctx);
        self.indirect_call_inst(sig_ref, func_addr, real_call_args);

        slow.finish(self.builder);
        CallRets::new()
    }

    /// Do a Wasm-level indirect call through the given funcref table.
    pub fn indirect_call(
        mut self,
        table: TransactionCallTable,
        ty_index: TypeIndex,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<Option<CallRets>> {
        let (code_ptr, callee_vmctx) =
            match self.check_and_load_code_and_callee_vmctx(table, ty_index, callee, false)? {
                Some(pair) => pair,
                None => return Ok(None),
            };

        self.unchecked_call_impl(sig_ref, code_ptr, callee_vmctx, call_args)
            .map(Some)
    }

    /// Do a transactional Wasm-level indirect tail call.
    ///
    /// An ordinary caller starts the transaction and marks tail ownership
    /// before the transactional table lookup. After resolving the target, the
    /// active ownership handoff selects the callee tfunc or host trampoline as
    /// the transaction's terminal boundary.
    pub fn transaction_indirect_tail_call(
        mut self,
        table: TransactionCallTable,
        ty_index: TypeIndex,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<()> {
        let transactional_table = matches!(table, TransactionCallTable::Transactional(_));
        if transactional_table && !self.env.is_current_tfunc {
            self.env
                .translate_transaction_prepare_ttable_lookup(self.builder)?;
        }
        let Some((code_ptr, callee_vmctx)) =
            self.check_and_load_code_and_callee_vmctx(table, ty_index, callee, false)?
        else {
            return Ok(());
        };
        if transactional_table {
            self.env
                .translate_transaction_transfer_active_ownership(self.builder)?;
        } else {
            self.env
                .translate_transaction_transfer_tail_ownership(self.builder)?;
        }
        self.unchecked_call_impl(sig_ref, code_ptr, callee_vmctx, call_args)?;
        Ok(())
    }

    fn check_and_load_code_and_callee_vmctx(
        &mut self,
        table: TransactionCallTable,
        ty_index: TypeIndex,
        callee: ir::Value,
        cold_blocks: bool,
    ) -> WasmResult<Option<(ir::Value, ir::Value)>> {
        // Get the funcref pointer from the table.
        let funcref_ptr = match table {
            TransactionCallTable::Ordinary(table_index) => {
                self.env
                    .table_get_funcref(self.builder, table_index, callee, cold_blocks)
            }
            TransactionCallTable::Transactional(table_index) => self
                .env
                .translate_transaction_ttable_get(self.builder, table_index, callee)?,
        };

        // If necessary, check the signature.
        let check = self.check_indirect_call_type_signature(table, ty_index, funcref_ptr);

        let trap_code = match check {
            // `funcref_ptr` is checked at runtime that its type matches,
            // meaning that if code gets this far it's guaranteed to not be
            // null. That means nothing in `unchecked_call` can fail.
            CheckIndirectCallTypeSignature::Runtime => None,

            // No type check was performed on `funcref_ptr` because it's
            // statically known to have the right type. Note that whether or
            // not the function is null is not necessarily tested so far since
            // no type information was inspected.
            //
            // If the table may hold null functions, then further loads in
            // `unchecked_call` may fail. If the table only holds non-null
            // functions, though, then there's no possibility of a trap.
            CheckIndirectCallTypeSignature::StaticMatch { may_be_null } => {
                if may_be_null {
                    Some(crate::TRAP_INDIRECT_CALL_TO_NULL)
                } else {
                    None
                }
            }

            // Code has already trapped, so return nothing indicating that this
            // is now unreachable code.
            CheckIndirectCallTypeSignature::StaticTrap => return Ok(None),
        };

        Ok(Some(self.load_code_and_vmctx(funcref_ptr, trap_code)))
    }

    fn check_indirect_call_type_signature(
        &mut self,
        table_index: TransactionCallTable,
        ty_index: TypeIndex,
        funcref_ptr: ir::Value,
    ) -> CheckIndirectCallTypeSignature {
        let table = match table_index {
            TransactionCallTable::Ordinary(index) => &self.env.module.tables[index],
            TransactionCallTable::Transactional(index) => &self.env.module.ttables[index],
        };

        // Test if a type check is necessary for this table. If this table is a
        // table of typed functions and that type matches `ty_index`, then
        // there's no need to perform a typecheck.
        match table.ref_type.heap_type {
            // Functions do not have a statically known type in the table, a
            // typecheck is required. Fall through to below to perform the
            // actual typecheck.
            WasmHeapType::Func => {}

            // Functions that have a statically known type are either going to
            // always succeed or always fail. Figure out by inspecting the types
            // further.
            WasmHeapType::ConcreteFunc(EngineOrModuleTypeIndex::Module(table_ty)) => {
                // If `ty_index` matches `table_ty`, then this call is
                // statically known to have the right type, so no checks are
                // necessary.
                let specified_ty = self.env.module.types[ty_index].unwrap_module_type_index();
                if specified_ty == table_ty {
                    return CheckIndirectCallTypeSignature::StaticMatch {
                        may_be_null: table.ref_type.nullable,
                    };
                }
            }

            // Tables of `nofunc` can only be inhabited by null, so go ahead and
            // trap with that.
            WasmHeapType::NoFunc => {
                assert!(table.ref_type.nullable);
                self.env
                    .trap(self.builder, crate::TRAP_INDIRECT_CALL_TO_NULL);
                return CheckIndirectCallTypeSignature::StaticTrap;
            }

            // Engine-indexed types don't show up until runtime and it's a Wasm
            // validation error to perform a call through a non-function table,
            // so these cases are dynamically not reachable.
            WasmHeapType::ConcreteFunc(EngineOrModuleTypeIndex::Engine(_))
            | WasmHeapType::ConcreteFunc(EngineOrModuleTypeIndex::RecGroup(_))
            | WasmHeapType::Extern
            | WasmHeapType::NoExtern
            | WasmHeapType::Any
            | WasmHeapType::Eq
            | WasmHeapType::I31
            | WasmHeapType::Array
            | WasmHeapType::ConcreteArray(_)
            | WasmHeapType::Struct
            | WasmHeapType::ConcreteStruct(_)
            | WasmHeapType::Exn
            | WasmHeapType::ConcreteExn(_)
            | WasmHeapType::NoExn
            | WasmHeapType::Cont
            | WasmHeapType::ConcreteCont(_)
            | WasmHeapType::NoCont
            | WasmHeapType::None => {
                unreachable!()
            }
        }

        // Load the caller's `VMSharedTypeIndex.
        let interned_ty = self.env.module.types[ty_index].unwrap_module_type_index();
        let caller_sig_id = self
            .env
            .module_interned_to_shared_ty(&mut self.builder.cursor(), interned_ty);

        // Load the callee's `VMSharedTypeIndex`.
        //
        // Note that the callee may be null in which case this load may
        // trap. If so use the `TRAP_INDIRECT_CALL_TO_NULL` trap code.
        let trap_code = if self.env.clif_memory_traps_enabled() {
            Some(crate::TRAP_INDIRECT_CALL_TO_NULL)
        } else {
            self.env
                .trapz(self.builder, funcref_ptr, crate::TRAP_INDIRECT_CALL_TO_NULL);
            None
        };
        let callee_sig_id = self
            .env
            .alias_regions
            .vm_func_ref()
            .type_index()
            .trap_code(trap_code)
            .load(&mut self.builder.cursor(), funcref_ptr);

        // Check that they match: in the case of Wasm GC, this means doing a
        // full subtype check. Otherwise, we do a simple equality check.
        let matches = self
            .env
            .is_subtype(self.builder, callee_sig_id, caller_sig_id, interned_ty);
        self.env
            .trapz(self.builder, matches, crate::TRAP_BAD_SIGNATURE);
        CheckIndirectCallTypeSignature::Runtime
    }

    /// Call a typed function reference.
    pub fn call_ref(
        self,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        args: &[ir::Value],
    ) -> WasmResult<CallRets> {
        // FIXME: the wasm type system tracks enough information to know whether
        // `callee` is a null reference or not. In some situations it can be
        // statically known here that `callee` cannot be null in which case this
        // can be `None` instead. This requires feeding type information from
        // wasmparser's validator into this function, however, which is not
        // easily done at this time.
        let callee_load_trap_code = Some(crate::TRAP_NULL_REFERENCE);

        self.unchecked_call(sig_ref, callee, callee_load_trap_code, args)
    }

    /// This calls a function by reference without checking the signature.
    ///
    /// It gets the function address, sets relevant flags, and passes the
    /// special callee/caller vmctxs. It is used by both call_indirect (which
    /// checks the signature) and call_ref (which doesn't).
    fn unchecked_call(
        mut self,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        callee_load_trap_code: Option<ir::TrapCode>,
        call_args: &[ir::Value],
    ) -> WasmResult<CallRets> {
        let (func_addr, callee_vmctx) = self.load_code_and_vmctx(callee, callee_load_trap_code);
        self.unchecked_call_impl(sig_ref, func_addr, callee_vmctx, call_args)
    }

    fn load_code_and_vmctx(
        &mut self,
        callee: ir::Value,
        callee_load_trap_code: Option<ir::TrapCode>,
    ) -> (ir::Value, ir::Value) {
        // Dereference callee pointer to get the function address.
        //
        // Note that this may trap if `callee` hasn't previously been verified
        // to be non-null. This means that this load is annotated with an
        // optional trap code provided by the caller of `unchecked_call` which
        // will handle the case where this is either already known to be
        // non-null or may trap.
        let callee_load_trap_code = if self.env.clif_memory_traps_enabled() {
            callee_load_trap_code
        } else {
            if let Some(trap) = callee_load_trap_code {
                self.env.trapz(self.builder, callee, trap);
            }
            None
        };
        let func_addr = self
            .env
            .alias_regions
            .vm_func_ref()
            .wasm_call()
            .trap_code(callee_load_trap_code)
            .load(&mut self.builder.cursor(), callee);
        let callee_vmctx = self
            .env
            .alias_regions
            .vm_func_ref()
            .vmctx()
            .load(&mut self.builder.cursor(), callee);

        (func_addr, callee_vmctx)
    }

    fn caller_vmctx(&self) -> ir::Value {
        self.builder
            .func
            .special_param(ArgumentPurpose::VMContext)
            .unwrap()
    }

    /// This calls a function by reference without checking the
    /// signature, given the raw code pointer to the
    /// Wasm-calling-convention entry point and the callee vmctx.
    fn unchecked_call_impl(
        mut self,
        sig_ref: ir::SigRef,
        func_addr: ir::Value,
        callee_vmctx: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<CallRets> {
        let mut real_call_args = Vec::with_capacity(call_args.len() + 2);
        let caller_vmctx = self.caller_vmctx();

        // First append the callee and caller vmctx addresses.
        real_call_args.push(callee_vmctx);
        real_call_args.push(caller_vmctx);

        // Then append the regular call arguments.
        real_call_args.extend_from_slice(call_args);

        Ok(self.indirect_call_inst(sig_ref, func_addr, &real_call_args))
    }

    fn exception_table(
        &mut self,
        sig: ir::SigRef,
    ) -> Option<(ir::ExceptionTable, Block, CallRets)> {
        if !self.tail && !self.env.stacks.handlers.is_empty() {
            let continuation_block = self.builder.create_block();
            let mut args = vec![];
            let mut results = smallvec![];
            for i in 0..self.builder.func.dfg.signatures[sig].returns.len() {
                let ty = self.builder.func.dfg.signatures[sig].returns[i].value_type;
                results.push(
                    self.builder
                        .func
                        .dfg
                        .append_block_param(continuation_block, ty),
                );
                args.push(BlockArg::TryCallRet(u32::try_from(i).unwrap()));
            }

            let continuation = self
                .builder
                .func
                .dfg
                .block_call(continuation_block, args.iter());
            let mut handlers = vec![ExceptionTableItem::Context(self.caller_vmctx())];
            for (tag, block) in self.env.stacks.handlers.handlers() {
                let block_call = self
                    .builder
                    .func
                    .dfg
                    .block_call(block, &[BlockArg::TryCallExn(0)]);
                handlers.push(match tag {
                    Some(tag) => ExceptionTableItem::Tag(tag, block_call),
                    None => ExceptionTableItem::Default(block_call),
                });
            }
            let etd = ExceptionTableData::new(sig, continuation, handlers);
            let et = self.builder.func.dfg.exception_tables.push(etd);
            Some((et, continuation_block, results))
        } else {
            None
        }
    }

    fn results_from_call_inst(&self, inst: ir::Inst) -> CallRets {
        self.builder
            .func
            .dfg
            .inst_results(inst)
            .iter()
            .copied()
            .collect()
    }

    fn handle_call_result_stackmap(&mut self, results: &[ir::Value], sig_ref: ir::SigRef) {
        for (i, &val) in results.iter().enumerate() {
            if self.env.sig_ref_result_needs_stack_map(sig_ref, i) {
                self.builder.declare_value_needs_stack_map(val);
            }
        }
    }

    fn direct_call_inst(&mut self, callee: ir::FuncRef, args: &[ir::Value]) -> CallRets {
        let sig_ref = self.builder.func.dfg.ext_funcs[callee].signature;
        if self.tail {
            self.builder.ins().return_call(callee, args);
            smallvec![]
        } else if let Some((exception_table, continuation_block, results)) =
            self.exception_table(sig_ref)
        {
            let inst = self.builder.ins().try_call(callee, args, exception_table);
            self.handle_call_result_stackmap(&results, sig_ref);
            self.builder.switch_to_block(continuation_block);
            self.builder.seal_block(continuation_block);
            self.attach_tags(inst);
            results
        } else {
            let inst = self.builder.ins().call(callee, args);
            let results = self.results_from_call_inst(inst);
            self.handle_call_result_stackmap(&results, sig_ref);
            self.attach_tags(inst);
            results
        }
    }

    fn indirect_call_inst(
        &mut self,
        sig_ref: ir::SigRef,
        func_addr: ir::Value,
        args: &[ir::Value],
    ) -> CallRets {
        if self.tail {
            self.builder
                .ins()
                .return_call_indirect(sig_ref, func_addr, args);
            smallvec![]
        } else if let Some((exception_table, continuation_block, results)) =
            self.exception_table(sig_ref)
        {
            let inst = self
                .builder
                .ins()
                .try_call_indirect(func_addr, args, exception_table);
            self.handle_call_result_stackmap(&results, sig_ref);
            self.builder.switch_to_block(continuation_block);
            self.builder.seal_block(continuation_block);
            self.attach_tags(inst);
            results
        } else {
            let inst = self.builder.ins().call_indirect(sig_ref, func_addr, args);
            let results = self.results_from_call_inst(inst);
            self.handle_call_result_stackmap(&results, sig_ref);
            self.attach_tags(inst);
            results
        }
    }

    fn attach_tags(&mut self, inst: ir::Inst) {
        let tags = self.env.debug_tags(self.srcloc);
        if !tags.is_empty() {
            self.builder.func.debug_tags.set(inst, tags);
        }
    }
}

impl TypeConvert for FuncEnvironment<'_> {
    fn lookup_heap_type(&self, ty: wasmparser::UnpackedIndex) -> WasmHeapType {
        wasmtime_environ::WasmparserTypeConverter::new(self.types, |idx| {
            self.module.types[idx].unwrap_module_type_index()
        })
        .lookup_heap_type(ty)
    }

    fn lookup_type_index(&self, index: wasmparser::UnpackedIndex) -> EngineOrModuleTypeIndex {
        wasmtime_environ::WasmparserTypeConverter::new(self.types, |idx| {
            self.module.types[idx].unwrap_module_type_index()
        })
        .lookup_type_index(index)
    }
}

impl<'module_environment> TargetEnvironment for FuncEnvironment<'module_environment> {
    fn target_config(&self) -> TargetFrontendConfig {
        self.isa.frontend_config()
    }

    fn reference_type(&self, wasm_ty: WasmHeapType) -> (ir::Type, bool) {
        let ty = crate::reference_type(wasm_ty, self.pointer_type());
        let needs_stack_map = self.heap_ty_needs_stack_map(wasm_ty);
        (ty, needs_stack_map)
    }

    fn heap_access_spectre_mitigation(&self) -> bool {
        self.isa.flags().enable_heap_access_spectre_mitigation()
    }

    fn tunables(&self) -> &Tunables {
        self.compiler.tunables()
    }
}

impl FuncEnvironment<'_> {
    pub fn heaps(&self) -> &PrimaryMap<Heap, HeapData> {
        &self.heaps
    }

    pub fn is_wasm_parameter(&self, index: usize) -> bool {
        // The first two parameters are the vmctx and caller vmctx. The rest are
        // the wasm parameters.
        index >= 2
    }

    pub fn clif_param_as_wasm_param(&self, index: usize) -> Option<WasmValType> {
        if index >= 2 {
            Some(self.wasm_func_ty.params()[index - 2])
        } else {
            None
        }
    }

    pub fn param_needs_stack_map(&self, _signature: &ir::Signature, index: usize) -> bool {
        // Skip the caller and callee vmctx.
        if index < 2 {
            return false;
        }

        self.val_ty_needs_stack_map(self.wasm_func_ty.params()[index - 2])
    }

    pub fn sig_ref_result_needs_stack_map(&self, sig_ref: ir::SigRef, index: usize) -> bool {
        let wasm_func_ty = self.sig_ref_to_ty[sig_ref].as_ref().unwrap();
        self.val_ty_needs_stack_map(wasm_func_ty.results()[index])
    }

    pub fn translate_table_grow(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TableIndex,
        delta: ir::Value,
        init_value: ir::Value,
    ) -> WasmResult<ir::Value> {
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .table_grow_per_element;
        let fuel = self.pre_translate_bulk_op(builder, delta, cost);

        let mut pos = builder.cursor();
        let table = self.table(table_index);
        let (table_vmctx, defined_table_index) =
            self.table_vmctx_and_defined_index(&mut pos, table_index);
        let index_type = table.idx_type;
        let delta64 = self.cast_index_to_i64(&mut pos, delta, index_type);

        // Call out to the host to perform the actual growth of the underlying
        // table. This will initialize table slots as all null. Afterwards the
        // `init_value` needs to be placed in all slots in compiled code.
        //
        // Note that `table_index`'s type may not allow for null entries, and
        // this creates a small window of time where the table actually has null
        // entries. Given that this table isn't shared, however, this is fine
        // because no other wasm instructions (or embedder code) can execute in
        // this window.
        let table_grow = self.builtin_functions.table_grow(pos.func);
        let call_inst = pos
            .ins()
            .call(table_grow, &[table_vmctx, defined_table_index, delta64]);
        let result = builder.func.dfg.first_result(call_inst);
        let result_idx =
            self.convert_pointer_to_index_type(builder.cursor(), result, index_type, false);

        // If `result_idx` indicates success then `init_value` needs to be
        // placed into the table. This is done with a `table.fill`.
        // Conditionally call that on growth success, and otherwise fall through
        // to continue to yield -1 for this growth operation.
        let current_block = builder.current_block().unwrap();
        let fill_block = builder.create_block();
        let done_block = builder.create_block();

        builder.insert_block_after(fill_block, current_block);
        builder.insert_block_after(done_block, fill_block);

        // Commit the operator's flat cost before branching so translating the
        // failed path cannot consume fuel that also belongs to the success path.
        if self.tunables.consume_fuel {
            self.fuel_increment_var(builder);
        }
        let failure = builder.ins().iconst(index_type_to_ir_type(index_type), -1);
        let failed = builder.ins().icmp(IntCC::Equal, result_idx, failure);
        builder.ins().brif(failed, done_block, &[], fill_block, &[]);

        builder.switch_to_block(fill_block);
        self.translate_entity_fill(
            builder,
            CheckedEntity::Table {
                table: table_index,
                initialized: false,
            },
            result_idx,
            init_value,
            delta,
        )?;
        self.post_translate_bulk_op(builder, fuel)?;

        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(done_block);

        builder.seal_block(fill_block);
        builder.seal_block(done_block);

        Ok(result_idx)
    }

    pub fn translate_table_get(
        &mut self,
        builder: &mut FunctionBuilder,
        table_index: TableIndex,
        index: ir::Value,
    ) -> WasmResult<ir::Value> {
        let table = self.module.tables[table_index];
        let table_data = self.get_or_create_table(builder.func, table_index);
        let heap_ty = table.ref_type.heap_type;
        if table.ref_type.is_transactional_ref() && heap_ty.top() == WasmHeapTopType::Any {
            let (src, flags) = table_data.prepare_table_addr(self, builder, index, table_index);
            let value =
                builder
                    .ins()
                    .load(self.wasm_reference_type(table.ref_type).0, flags, src, 0);
            return Ok(self.transaction_produced_value(
                builder,
                value,
                WasmValType::Ref(table.ref_type),
            ));
        }
        match heap_ty.top() {
            // GC-managed types.
            WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => {
                let (src, flags) = table_data.prepare_table_addr(self, builder, index, table_index);
                gc::gc_compiler(self)?.translate_read_gc_reference(
                    self,
                    builder,
                    table.ref_type,
                    src,
                    flags,
                )
            }

            // Function types.
            WasmHeapTopType::Func => Ok(self.table_get_funcref(builder, table_index, index, false)),

            // Continuation types.
            WasmHeapTopType::Cont => {
                let (elem_addr, flags) =
                    table_data.prepare_table_addr(self, builder, index, table_index);
                Ok(builder.ins().load(
                    stack_switching::fatpointer::fatpointer_type(self),
                    flags,
                    elem_addr,
                    0,
                ))
            }
        }
    }

    pub fn translate_table_set(
        &mut self,
        builder: &mut FunctionBuilder,
        table_index: TableIndex,
        value: ir::Value,
        index: ir::Value,
    ) -> WasmResult<()> {
        let table_data = self.get_or_create_table(builder.func, table_index);
        let (dst, flags) = table_data.prepare_table_addr(self, builder, index, table_index);
        self.emit_table_set(builder, table_index, dst, flags, value, true)
    }

    /// Helper to store `value` into the table address at `addr` using `flags`.
    ///
    /// This assumes that `addr` is a native address and is already
    /// bounds-checked. Additionally `value` must be appropriately typed.
    fn emit_table_set(
        &mut self,
        builder: &mut FunctionBuilder,
        table_index: TableIndex,
        addr: ir::Value,
        flags: ir::MemFlagsData,
        value: ir::Value,
        initialized: bool,
    ) -> WasmResult<()> {
        let table = self.module.tables[table_index];
        if table.ref_type.is_transactional_ref()
            && table.ref_type.heap_type.top() == WasmHeapTopType::Any
        {
            debug_assert_eq!(
                builder.func.dfg.value_type(value),
                self.wasm_reference_type(table.ref_type).0
            );
            // Transaction words belong to the selected reference domain; native
            // WasmGC barriers must never interpret them as VMGcRef addresses.
            builder.ins().store(flags, value, addr, 0);
            return Ok(());
        }
        match table.ref_type.heap_type.top() {
            // GC-managed types.
            WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => {
                let mut gc = gc::gc_compiler(self)?;
                if initialized {
                    gc.translate_write_gc_reference(
                        self,
                        builder,
                        table.ref_type,
                        addr,
                        value,
                        flags,
                    )
                } else {
                    gc.translate_init_gc_reference(
                        self,
                        builder,
                        table.ref_type,
                        addr,
                        value,
                        flags,
                    )
                }
            }

            // Function types.
            WasmHeapTopType::Func => {
                self.table_set_funcref(builder, value, addr, flags);
                Ok(())
            }

            // Continuation types.
            WasmHeapTopType::Cont => {
                builder.ins().store(flags, value, addr, 0);
                Ok(())
            }
        }
    }

    /// Helper to store the funcref `value` at the raw native address
    /// `elem_addr` using the `flags` specified.
    fn table_set_funcref(
        &mut self,
        builder: &mut FunctionBuilder,
        value: ir::Value,
        elem_addr: ir::Value,
        flags: ir::MemFlagsData,
    ) {
        // Set the "initialized bit". See doc-comment on
        // `FUNCREF_INIT_BIT` in
        // crates/environ/src/ref_bits.rs for details.
        let value_with_init_bit = if self.tunables.table_lazy_init {
            builder
                .ins()
                .bor_imm_u(value, Imm64::from(FUNCREF_INIT_BIT as i64))
        } else {
            value
        };
        builder
            .ins()
            .store(flags, value_with_init_bit, elem_addr, 0);
    }

    pub fn translate_table_fill(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TableIndex,
        dst: ir::Value,
        val: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .table_fill_per_element;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_fill(
            builder,
            CheckedEntity::Table {
                table: table_index,
                initialized: true,
            },
            dst,
            val,
            len,
        )?;
        self.post_translate_bulk_op(builder, fuel)
    }

    pub fn translate_ref_i31(
        &mut self,
        mut pos: FuncCursor,
        val: ir::Value,
    ) -> WasmResult<ir::Value> {
        debug_assert_eq!(pos.func.dfg.value_type(val), ir::types::I32);
        let shifted = pos.ins().ishl_imm_u(val, 1);
        let tagged = pos
            .ins()
            .bor_imm_u(shifted, i64::from(crate::I31_REF_DISCRIMINANT));
        let (ref_ty, _needs_stack_map) = self.reference_type(WasmHeapType::I31);
        debug_assert_eq!(ref_ty, ir::types::I32);
        Ok(tagged)
    }

    pub fn translate_i31_get_s(
        &mut self,
        builder: &mut FunctionBuilder,
        i31ref: ir::Value,
    ) -> WasmResult<ir::Value> {
        // TODO: If we knew we have a `(ref i31)` here, instead of maybe a `(ref
        // null i31)`, we could omit the `trapz`. But plumbing that type info
        // from `wasmparser` and through to here is a bit funky.
        self.trapz(builder, i31ref, crate::TRAP_NULL_REFERENCE);
        Ok(builder.ins().sshr_imm_u(i31ref, 1))
    }

    pub fn translate_i31_get_u(
        &mut self,
        builder: &mut FunctionBuilder,
        i31ref: ir::Value,
    ) -> WasmResult<ir::Value> {
        // TODO: If we knew we have a `(ref i31)` here, instead of maybe a `(ref
        // null i31)`, we could omit the `trapz`. But plumbing that type info
        // from `wasmparser` and through to here is a bit funky.
        self.trapz(builder, i31ref, crate::TRAP_NULL_REFERENCE);
        Ok(builder.ins().ushr_imm_u(i31ref, 1))
    }

    pub fn translate_transaction_tref_cast_read(
        &mut self,
        builder: &mut FunctionBuilder,
        tref: ir::Value,
    ) -> WasmResult<()> {
        self.translate_transaction_tref_cast_permission(
            builder,
            tref,
            BuiltinFunctionIndex::transaction_tref_cast_read(),
        )
    }

    pub fn translate_transaction_tref_cast_write(
        &mut self,
        builder: &mut FunctionBuilder,
        tref: ir::Value,
    ) -> WasmResult<()> {
        self.translate_transaction_tref_cast_permission(
            builder,
            tref,
            BuiltinFunctionIndex::transaction_tref_cast_write(),
        )
    }

    fn translate_transaction_tref_cast_permission(
        &mut self,
        builder: &mut FunctionBuilder,
        tref: ir::Value,
        builtin: BuiltinFunctionIndex,
    ) -> WasmResult<()> {
        let callee = self.builtin_functions.load_builtin(builder.func, builtin);
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        pos.ins().call(callee, &[vmctx, tref]);
        Ok(())
    }

    pub fn struct_fields_len(&mut self, struct_type_index: TypeIndex) -> WasmResult<usize> {
        let ty = self.module.types[struct_type_index].unwrap_module_type_index();
        match &self.types[ty].composite_type.inner {
            WasmCompositeInnerType::Struct(s) => Ok(s.fields.len()),
            _ => unreachable!(),
        }
    }

    pub fn translate_struct_new(
        &mut self,
        builder: &mut FunctionBuilder,
        struct_type_index: TypeIndex,
        fields: StructFieldsVec,
    ) -> WasmResult<ir::Value> {
        gc::translate_struct_new(self, builder, struct_type_index, &fields)
    }

    pub fn translate_struct_new_default(
        &mut self,
        builder: &mut FunctionBuilder,
        struct_type_index: TypeIndex,
    ) -> WasmResult<ir::Value> {
        gc::translate_struct_new_default(self, builder, struct_type_index)
    }

    pub fn translate_struct_get(
        &mut self,
        builder: &mut FunctionBuilder,
        struct_type_index: TypeIndex,
        field_index: u32,
        struct_ref: ir::Value,
        extension: Option<Extension>,
    ) -> WasmResult<ir::Value> {
        gc::translate_struct_get(
            self,
            builder,
            struct_type_index,
            field_index,
            struct_ref,
            extension,
        )
    }

    pub fn translate_struct_set(
        &mut self,
        builder: &mut FunctionBuilder,
        struct_type_index: TypeIndex,
        field_index: u32,
        struct_ref: ir::Value,
        value: ir::Value,
    ) -> WasmResult<()> {
        gc::translate_struct_set(
            self,
            builder,
            struct_type_index,
            field_index,
            struct_ref,
            value,
        )
    }

    pub fn translate_transaction_tstruct_new(
        &mut self,
        builder: &mut FunctionBuilder,
        struct_type_index: TypeIndex,
        fields: StructFieldsVec,
    ) -> WasmResult<ir::Value> {
        self.translate_transaction_tstruct_record_new(builder, struct_type_index, &fields)
    }

    pub fn translate_transaction_tstruct_new_default(
        &mut self,
        builder: &mut FunctionBuilder,
        struct_type_index: TypeIndex,
    ) -> WasmResult<ir::Value> {
        let field_types = self.transaction_struct_field_types(struct_type_index)?;
        let fields = field_types
            .iter()
            .map(|ty| self.transaction_default_field_value(builder, ty))
            .collect::<WasmResult<StructFieldsVec>>()?;
        self.translate_transaction_tstruct_record_new(builder, struct_type_index, &fields)
    }

    pub fn translate_transaction_tstruct_get(
        &mut self,
        builder: &mut FunctionBuilder,
        struct_type_index: TypeIndex,
        field_index: u32,
        struct_ref: ir::Value,
        extension: Option<Extension>,
    ) -> WasmResult<ir::Value> {
        self.trapz(builder, struct_ref, crate::TRAP_NULL_REFERENCE);
        let field_ty = self.transaction_struct_field_type(struct_type_index, field_index)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tstruct_get(),
        );

        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let field = pos.ins().iconst(I32, i64::from(field_index));
        let call = pos.ins().call(callee, &[vmctx, struct_ref, field]);
        let ptr = pos.func.dfg.inst_results(call)[0];
        self.translate_transaction_object_value_from_abi_pointer(builder, field_ty, ptr, extension)
    }

    pub fn translate_transaction_tstruct_set(
        &mut self,
        builder: &mut FunctionBuilder,
        struct_type_index: TypeIndex,
        field_index: u32,
        struct_ref: ir::Value,
        value: ir::Value,
    ) -> WasmResult<()> {
        self.trapz(builder, struct_ref, crate::TRAP_NULL_REFERENCE);
        let field_ty = self.transaction_struct_field_type(struct_type_index, field_index)?;
        let (tag, low, high) =
            self.translate_transaction_object_value_to_abi_values(builder, field_ty, value)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tstruct_set(),
        );

        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let field = pos.ins().iconst(I32, i64::from(field_index));
        pos.ins()
            .call(callee, &[vmctx, struct_ref, field, tag, low, high]);
        Ok(())
    }

    fn translate_transaction_tstruct_record_new(
        &mut self,
        builder: &mut FunctionBuilder,
        struct_type_index: TypeIndex,
        fields: &[ir::Value],
    ) -> WasmResult<ir::Value> {
        let field_types = self.transaction_struct_field_types(struct_type_index)?;
        debug_assert_eq!(field_types.len(), fields.len());
        let fields_ptr =
            self.translate_transaction_object_values_to_stack(builder, &field_types, fields)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tstruct_new(),
        );
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let struct_type = pos
            .ins()
            .iconst(I32, i64::try_from(struct_type_index.index()).unwrap());
        let field_count = pos.ins().iconst(I32, i64::try_from(fields.len()).unwrap());
        let call = pos
            .ins()
            .call(callee, &[vmctx, struct_type, field_count, fields_ptr]);
        Ok(pos.func.dfg.inst_results(call)[0])
    }

    fn translate_transaction_tstruct_static_record_new(
        &mut self,
        builder: &mut FunctionBuilder,
        struct_type_index: TypeIndex,
        fields: &[ir::Value],
    ) -> WasmResult<ir::Value> {
        let field_types = self.transaction_struct_field_types(struct_type_index)?;
        debug_assert_eq!(field_types.len(), fields.len());
        let fields_ptr =
            self.translate_transaction_object_values_to_stack(builder, &field_types, fields)?;
        let layout_fields_ptr =
            self.translate_transaction_persistent_struct_layout_to_stack(builder, &field_types)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tstruct_static_new(),
        );
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let struct_type = pos
            .ins()
            .iconst(I32, i64::try_from(struct_type_index.index()).unwrap());
        let field_count = pos.ins().iconst(I32, i64::try_from(fields.len()).unwrap());
        let call = pos.ins().call(
            callee,
            &[
                vmctx,
                struct_type,
                field_count,
                fields_ptr,
                layout_fields_ptr,
            ],
        );
        Ok(pos.func.dfg.inst_results(call)[0])
    }

    fn transaction_struct_field_types(
        &mut self,
        struct_type_index: TypeIndex,
    ) -> WasmResult<SmallVec<[WasmStorageType; 8]>> {
        let ty = self.module.types[struct_type_index].unwrap_module_type_index();
        let fields = &self.types.unwrap_struct(ty)?.fields;
        fields
            .iter()
            .map(|field| self.ensure_transaction_struct_field_type_supported(field.element_type))
            .collect()
    }

    fn transaction_struct_field_type(
        &mut self,
        struct_type_index: TypeIndex,
        field_index: u32,
    ) -> WasmResult<WasmStorageType> {
        let ty = self.module.types[struct_type_index].unwrap_module_type_index();
        let fields = &self.types.unwrap_struct(ty)?.fields;
        let field_index = usize::try_from(field_index).map_err(|_| {
            wasmtime_environ::WasmError::Unsupported(
                "transactional struct field index does not fit host usize".into(),
            )
        })?;
        let field = fields.get(field_index).ok_or_else(|| {
            wasmtime_environ::WasmError::Unsupported(
                "transactional struct field index is out of bounds".into(),
            )
        })?;
        self.ensure_transaction_struct_field_type_supported(field.element_type)
    }

    fn ensure_transaction_struct_field_type_supported(
        &self,
        ty: WasmStorageType,
    ) -> WasmResult<WasmStorageType> {
        if let WasmStorageType::Val(WasmValType::Ref(reference)) = ty
            && !reference.is_transactional_ref()
            && reference.heap_type.top() == WasmHeapTopType::Any
            && !matches!(reference.heap_type, WasmHeapType::I31 | WasmHeapType::None)
        {
            return Err(wasmtime_environ::WasmError::Unsupported(
                "native transactional fields cannot contain ordinary WasmGC object references; capture the referenced type too".into(),
            ));
        }
        if let WasmStorageType::Val(WasmValType::Ref(ref_ty)) = ty
            && !Self::transaction_object_ref_type_supported(ref_ty)
        {
            return Err(wasmtime_environ::WasmError::Unsupported(
                "transactional i31 reference ObjectId values are not implemented yet".into(),
            ));
        }
        Ok(ty)
    }

    fn transaction_object_ref_type_supported(ref_ty: WasmRefType) -> bool {
        ref_ty.heap_type == WasmHeapType::I31
            || ref_ty.heap_type.is_vmgcref_type_and_not_i31()
            || matches!(ref_ty.heap_type.top(), WasmHeapTopType::Func)
    }

    fn transaction_persistent_object_value_size(ty: WasmStorageType) -> WasmResult<u32> {
        Ok(match ty {
            WasmStorageType::I8 => 1,
            WasmStorageType::I16 => 2,
            WasmStorageType::Val(WasmValType::I32 | WasmValType::F32) => 4,
            WasmStorageType::Val(WasmValType::I64 | WasmValType::F64) => 8,
            WasmStorageType::Val(WasmValType::V128) => 16,
            WasmStorageType::Val(WasmValType::Ref(ref_ty))
                if Self::transaction_object_ref_type_supported(ref_ty) =>
            {
                TRANSACTION_PERSISTENT_OBJECT_VALUE_RECORD_SIZE
            }
            WasmStorageType::Val(WasmValType::Ref(_)) => {
                return Err(wasmtime_environ::WasmError::Unsupported(
                    "transactional i31 reference ObjectId values are not implemented yet".into(),
                ));
            }
        })
    }

    fn transaction_persistent_array_element_size(
        &mut self,
        array_type_index: TypeIndex,
    ) -> WasmResult<u32> {
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        if matches!(elem_ty, WasmStorageType::Val(WasmValType::Ref(_))) {
            return Ok(TRANSACTION_PERSISTENT_OBJECT_VALUE_RECORD_SIZE);
        }
        let ty = self.module.types[array_type_index].unwrap_module_type_index();
        Ok(self.array_layout(ty)?.elem_size)
    }

    fn transaction_default_field_value(
        &mut self,
        builder: &mut FunctionBuilder,
        ty: &WasmStorageType,
    ) -> WasmResult<ir::Value> {
        let mut cursor = builder.cursor();
        Ok(match ty {
            WasmStorageType::I8 | WasmStorageType::I16 => cursor.ins().iconst(I32, 0),
            WasmStorageType::Val(v) => match v {
                WasmValType::I32 => cursor.ins().iconst(I32, 0),
                WasmValType::I64 => cursor.ins().iconst(I64, 0),
                WasmValType::F32 => cursor.ins().f32const(0.0),
                WasmValType::F64 => cursor.ins().f64const(0.0),
                WasmValType::V128 => {
                    let c = cursor.func.dfg.constants.insert(vec![0; 16].into());
                    cursor.ins().vconst(I8X16, c)
                }
                WasmValType::Ref(ref_ty)
                    if Self::transaction_object_ref_type_supported(*ref_ty) =>
                {
                    match ref_ty.heap_type.top() {
                        WasmHeapTopType::Func => cursor.ins().iconst(self.pointer_type(), 0),
                        WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => {
                            cursor
                                .ins()
                                .iconst(super::value_type(self.isa, self.tunables, WasmValType::Ref(*ref_ty)), 0)
                        }
                        WasmHeapTopType::Cont => unreachable!(),
                    }
                }
                WasmValType::Ref(_) => {
                    return Err(wasmtime_environ::WasmError::Unsupported(
                        "transactional i31 reference ObjectId values are not implemented yet"
                            .into(),
                    ));
                }
            },
        })
    }

    fn translate_transaction_object_values_to_stack(
        &mut self,
        builder: &mut FunctionBuilder,
        field_types: &[WasmStorageType],
        fields: &[ir::Value],
    ) -> WasmResult<ir::Value> {
        debug_assert_eq!(field_types.len(), fields.len());
        if fields.is_empty() {
            return Ok(builder.ins().iconst(self.pointer_type(), 1));
        }
        let field_count = u32::try_from(fields.len()).map_err(|_| {
            wasmtime_environ::WasmError::Unsupported(
                "transactional struct field count does not fit u32".into(),
            )
        })?;
        let size = field_count
            .checked_mul(TRANSACTION_OBJECT_VALUE_ABI_SIZE)
            .ok_or_else(|| {
                wasmtime_environ::WasmError::Unsupported(
                    "transactional struct field ABI stack slot is too large".into(),
                )
            })?;
        let slot = builder.create_sized_stack_slot(ir::StackSlotData::new(
            ir::StackSlotKind::ExplicitSlot,
            size,
            8,
        ));
        let ptr = builder.ins().stack_addr(self.pointer_type(), slot, 0);
        let region = self.alias_regions.stack_slot_region(builder.func, slot);
        for (i, (ty, value)) in field_types.iter().zip(fields).enumerate() {
            let index = u32::try_from(i).map_err(|_| {
                wasmtime_environ::WasmError::Unsupported(
                    "transactional struct field index does not fit u32".into(),
                )
            })?;
            let offset = index
                .checked_mul(TRANSACTION_OBJECT_VALUE_ABI_SIZE)
                .and_then(|offset| i32::try_from(offset).ok())
                .ok_or_else(|| {
                    wasmtime_environ::WasmError::Unsupported(
                        "transactional struct field ABI offset is too large".into(),
                    )
                })?;
            self.store_transaction_object_value_abi(builder, ptr, region, offset, *ty, *value)?;
        }
        Ok(ptr)
    }

    fn translate_transaction_persistent_struct_layout_to_stack(
        &mut self,
        builder: &mut FunctionBuilder,
        field_types: &[WasmStorageType],
    ) -> WasmResult<ir::Value> {
        if field_types.is_empty() {
            return Ok(builder.ins().iconst(self.pointer_type(), 1));
        }
        let field_count = u32::try_from(field_types.len()).map_err(|_| {
            wasmtime_environ::WasmError::Unsupported(
                "transactional struct layout field count does not fit u32".into(),
            )
        })?;
        let size = field_count
            .checked_mul(TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_SIZE)
            .ok_or_else(|| {
                wasmtime_environ::WasmError::Unsupported(
                    "transactional struct layout ABI stack slot is too large".into(),
                )
            })?;
        let slot = builder.create_sized_stack_slot(ir::StackSlotData::new(
            ir::StackSlotKind::ExplicitSlot,
            size,
            4,
        ));
        let ptr = builder.ins().stack_addr(self.pointer_type(), slot, 0);
        let region = self.alias_regions.stack_slot_region(builder.func, slot);
        let flags = MemFlagsData::trusted().with_alias_region(Some(region));
        for (i, ty) in field_types.iter().enumerate() {
            let index = u32::try_from(i).map_err(|_| {
                wasmtime_environ::WasmError::Unsupported(
                    "transactional struct layout field index does not fit u32".into(),
                )
            })?;
            let entry_offset = index
                .checked_mul(TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_SIZE)
                .and_then(|offset| i32::try_from(offset).ok())
                .ok_or_else(|| {
                    wasmtime_environ::WasmError::Unsupported(
                        "transactional struct layout ABI offset is too large".into(),
                    )
                })?;
            let field_offset = index
                .checked_mul(TRANSACTION_PERSISTENT_OBJECT_VALUE_RECORD_SIZE)
                .ok_or_else(|| {
                    wasmtime_environ::WasmError::Unsupported(
                        "transactional persistent struct field offset is too large".into(),
                    )
                })?;
            let value_size = Self::transaction_persistent_object_value_size(*ty)?;
            let is_ref = u32::from(matches!(*ty, WasmStorageType::Val(WasmValType::Ref(_))));
            let mut cursor = builder.cursor();
            let index_value = cursor.ins().iconst(I32, i64::from(index));
            let field_offset_value = cursor.ins().iconst(I32, i64::from(field_offset));
            let value_size_value = cursor.ins().iconst(I32, i64::from(value_size));
            let is_ref_value = cursor.ins().iconst(I32, i64::from(is_ref));
            cursor.ins().store(
                flags,
                index_value,
                ptr,
                entry_offset + TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_INDEX_OFFSET,
            );
            cursor.ins().store(
                flags,
                field_offset_value,
                ptr,
                entry_offset + TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_FIELD_OFFSET_OFFSET,
            );
            cursor.ins().store(
                flags,
                value_size_value,
                ptr,
                entry_offset + TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_VALUE_SIZE_OFFSET,
            );
            cursor.ins().store(
                flags,
                is_ref_value,
                ptr,
                entry_offset + TRANSACTION_PERSISTENT_FIELD_LAYOUT_ABI_IS_REF_OFFSET,
            );
        }
        Ok(ptr)
    }

    fn store_transaction_object_value_abi(
        &mut self,
        builder: &mut FunctionBuilder,
        ptr: ir::Value,
        region: ir::AliasRegion,
        offset: i32,
        ty: WasmStorageType,
        value: ir::Value,
    ) -> WasmResult<()> {
        let (tag, low, high) =
            self.translate_transaction_object_value_to_abi_values(builder, ty, value)?;
        let flags = MemFlagsData::trusted().with_alias_region(Some(region));
        builder.ins().store(
            flags,
            tag,
            ptr,
            offset + TRANSACTION_OBJECT_VALUE_ABI_TAG_OFFSET,
        );
        builder.ins().store(
            flags,
            low,
            ptr,
            offset + TRANSACTION_OBJECT_VALUE_ABI_LOW_OFFSET,
        );
        builder.ins().store(
            flags,
            high,
            ptr,
            offset + TRANSACTION_OBJECT_VALUE_ABI_HIGH_OFFSET,
        );
        Ok(())
    }

    fn translate_transaction_object_value_to_abi_values(
        &mut self,
        builder: &mut FunctionBuilder,
        ty: WasmStorageType,
        value: ir::Value,
    ) -> WasmResult<(ir::Value, ir::Value, ir::Value)> {
        let tag =
            |builder: &mut FunctionBuilder<'_>, tag| builder.ins().iconst(I32, i64::from(tag));
        let zero_high = builder.ins().iconst(I64, 0);
        let value_ty = builder.func.dfg.value_type(value);
        Ok(match ty {
            WasmStorageType::I8 | WasmStorageType::I16 => {
                debug_assert_eq!(value_ty, I32);
                (
                    tag(builder, TRANSACTION_OBJECT_VALUE_ABI_TAG_I32),
                    builder.ins().uextend(I64, value),
                    zero_high,
                )
            }
            WasmStorageType::Val(WasmValType::I32) => {
                debug_assert_eq!(value_ty, I32);
                (
                    tag(builder, TRANSACTION_OBJECT_VALUE_ABI_TAG_I32),
                    builder.ins().uextend(I64, value),
                    zero_high,
                )
            }
            WasmStorageType::Val(WasmValType::I64) => {
                debug_assert_eq!(value_ty, I64);
                (
                    tag(builder, TRANSACTION_OBJECT_VALUE_ABI_TAG_I64),
                    value,
                    zero_high,
                )
            }
            WasmStorageType::Val(WasmValType::F32) => {
                debug_assert_eq!(value_ty, F32);
                let bits = builder.ins().bitcast(I32, MemFlagsData::new(), value);
                (
                    tag(builder, TRANSACTION_OBJECT_VALUE_ABI_TAG_F32),
                    builder.ins().uextend(I64, bits),
                    zero_high,
                )
            }
            WasmStorageType::Val(WasmValType::F64) => {
                debug_assert_eq!(value_ty, F64);
                let bits = builder.ins().bitcast(I64, MemFlagsData::new(), value);
                (
                    tag(builder, TRANSACTION_OBJECT_VALUE_ABI_TAG_F64),
                    bits,
                    zero_high,
                )
            }
            WasmStorageType::Val(WasmValType::V128) => {
                debug_assert_eq!(value_ty, I8X16);
                let (low, high) = self.translate_v128_to_i64_pair(builder, value);
                (
                    tag(builder, TRANSACTION_OBJECT_VALUE_ABI_TAG_V128),
                    low,
                    high,
                )
            }
            WasmStorageType::Val(WasmValType::Ref(ref_ty))
                if Self::transaction_object_ref_type_supported(ref_ty) =>
            {
                debug_assert!(
                    (matches!(ref_ty.heap_type.top(), WasmHeapTopType::Func)
                        && value_ty == self.pointer_type())
                        || value_ty == I32
                        || (wasmtime_environ::uses_transaction_offset_abi(self.tunables, WasmValType::Ref(
                            ref_ty
                        )) && value_ty == I64)
                );
                let low = if value_ty == I64 {
                    value
                } else {
                    builder.ins().uextend(I64, value)
                };
                let live_ref_kind = if ref_ty.heap_type == WasmHeapType::I31 {
                    TRANSACTION_OBJECT_VALUE_ABI_LIVE_REF_KIND_I31
                } else if matches!(ref_ty.heap_type.top(), WasmHeapTopType::Func) {
                    TRANSACTION_OBJECT_VALUE_ABI_LIVE_REF_KIND_FUNC
                } else if matches!(ref_ty.heap_type.top(), WasmHeapTopType::Extern) {
                    TRANSACTION_OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN
                } else {
                    TRANSACTION_OBJECT_VALUE_ABI_LIVE_REF_KIND_GC
                };
                let high = builder.ins().iconst(I64, live_ref_kind as i64);
                (
                    tag(builder, TRANSACTION_OBJECT_VALUE_ABI_TAG_REF),
                    low,
                    high,
                )
            }
            WasmStorageType::Val(WasmValType::Ref(_)) => {
                return Err(wasmtime_environ::WasmError::Unsupported(
                    "transactional i31 reference ObjectId values are not implemented yet".into(),
                ));
            }
        })
    }

    fn translate_transaction_object_value_from_abi_pointer(
        &mut self,
        builder: &mut FunctionBuilder,
        ty: WasmStorageType,
        ptr: ir::Value,
        extension: Option<Extension>,
    ) -> WasmResult<ir::Value> {
        let region = self.alias_regions.transaction_memory_region(builder.func);
        let flags = MemFlagsData::trusted().with_alias_region(Some(region));
        let tag = builder
            .ins()
            .load(I32, flags, ptr, TRANSACTION_OBJECT_VALUE_ABI_TAG_OFFSET);
        let low = builder
            .ins()
            .load(I64, flags, ptr, TRANSACTION_OBJECT_VALUE_ABI_LOW_OFFSET);
        let high = builder
            .ins()
            .load(I64, flags, ptr, TRANSACTION_OBJECT_VALUE_ABI_HIGH_OFFSET);
        let expected_tag = self.expected_transaction_object_value_abi_tag(ty)?;
        let expected = builder.ins().iconst(I32, i64::from(expected_tag));
        let tag_matches = builder.ins().icmp(IntCC::Equal, tag, expected);
        self.trapz(builder, tag_matches, crate::TRAP_INTERNAL_ASSERT);
        let high_zero = builder.ins().icmp_imm_s(IntCC::Equal, high, 0);
        match expected_tag {
            TRANSACTION_OBJECT_VALUE_ABI_TAG_REF => {
                let max_live_ref_kind = builder.ins().iconst(
                    I64,
                    TRANSACTION_OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT as i64,
                );
                let invalid_live_ref_kind =
                    builder
                        .ins()
                        .icmp(IntCC::UnsignedGreaterThan, high, max_live_ref_kind);
                self.trapnz(builder, invalid_live_ref_kind, crate::TRAP_INTERNAL_ASSERT);
            }
            TRANSACTION_OBJECT_VALUE_ABI_TAG_V128 => {}
            _ => self.trapz(builder, high_zero, crate::TRAP_INTERNAL_ASSERT),
        }

        let result = match ty {
            WasmStorageType::I8 => {
                let value = builder.ins().ireduce(I32, low);
                let value = builder.ins().ireduce(I8, value);
                match extension {
                    Some(Extension::Sign) => builder.ins().sextend(I32, value),
                    Some(Extension::Zero) => builder.ins().uextend(I32, value),
                    None => builder.ins().uextend(I32, value),
                }
            }
            WasmStorageType::I16 => {
                let value = builder.ins().ireduce(I32, low);
                let value = builder.ins().ireduce(I16, value);
                match extension {
                    Some(Extension::Sign) => builder.ins().sextend(I32, value),
                    Some(Extension::Zero) => builder.ins().uextend(I32, value),
                    None => builder.ins().uextend(I32, value),
                }
            }
            WasmStorageType::Val(WasmValType::I32) => builder.ins().ireduce(I32, low),
            WasmStorageType::Val(WasmValType::I64) => low,
            WasmStorageType::Val(WasmValType::F32) => {
                let bits = builder.ins().ireduce(I32, low);
                builder.ins().bitcast(F32, MemFlagsData::new(), bits)
            }
            WasmStorageType::Val(WasmValType::F64) => {
                builder.ins().bitcast(F64, MemFlagsData::new(), low)
            }
            WasmStorageType::Val(WasmValType::V128) => {
                self.translate_i64_pair_to_v128(builder, low, high)
            }
            WasmStorageType::Val(WasmValType::Ref(ref_ty))
                if Self::transaction_object_ref_type_supported(ref_ty) =>
            {
                if wasmtime_environ::uses_transaction_offset_abi(self.tunables, WasmValType::Ref(ref_ty)) {
                    low
                } else if ref_ty.heap_type == WasmHeapType::I31 {
                    builder.ins().ireduce(I32, low)
                } else {
                    match ref_ty.heap_type.top() {
                        WasmHeapTopType::Func if self.pointer_type() == I64 => low,
                        WasmHeapTopType::Func => builder.ins().ireduce(I32, low),
                        WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => {
                            builder.ins().ireduce(I32, low)
                        }
                        WasmHeapTopType::Cont => unreachable!(),
                    }
                }
            }
            WasmStorageType::Val(WasmValType::Ref(_)) => {
                return Err(wasmtime_environ::WasmError::Unsupported(
                    "transactional i31 reference ObjectId values are not implemented yet".into(),
                ));
            }
        };
        if let WasmStorageType::Val(ty) = ty {
            if wasmtime_environ::uses_transaction_offset_abi(self.tunables, ty) {
                builder.declare_value_needs_stack_map(result);
            }
        }
        Ok(result)
    }

    fn expected_transaction_object_value_abi_tag(&self, ty: WasmStorageType) -> WasmResult<u32> {
        Ok(match ty {
            WasmStorageType::I8 | WasmStorageType::I16 => TRANSACTION_OBJECT_VALUE_ABI_TAG_I32,
            WasmStorageType::Val(WasmValType::I32) => TRANSACTION_OBJECT_VALUE_ABI_TAG_I32,
            WasmStorageType::Val(WasmValType::I64) => TRANSACTION_OBJECT_VALUE_ABI_TAG_I64,
            WasmStorageType::Val(WasmValType::F32) => TRANSACTION_OBJECT_VALUE_ABI_TAG_F32,
            WasmStorageType::Val(WasmValType::F64) => TRANSACTION_OBJECT_VALUE_ABI_TAG_F64,
            WasmStorageType::Val(WasmValType::V128) => TRANSACTION_OBJECT_VALUE_ABI_TAG_V128,
            WasmStorageType::Val(WasmValType::Ref(ref_ty))
                if Self::transaction_object_ref_type_supported(ref_ty) =>
            {
                TRANSACTION_OBJECT_VALUE_ABI_TAG_REF
            }
            WasmStorageType::Val(WasmValType::Ref(_)) => {
                return Err(wasmtime_environ::WasmError::Unsupported(
                    "transactional i31 reference ObjectId values are not implemented yet".into(),
                ));
            }
        })
    }

    fn translate_v128_to_i64_pair(
        &mut self,
        builder: &mut FunctionBuilder,
        value: ir::Value,
    ) -> (ir::Value, ir::Value) {
        let slot = builder.create_sized_stack_slot(ir::StackSlotData::new(
            ir::StackSlotKind::ExplicitSlot,
            16,
            8,
        ));
        let ptr = builder.ins().stack_addr(self.pointer_type(), slot, 0);
        let region = self.alias_regions.stack_slot_region(builder.func, slot);
        let flags = MemFlagsData::trusted().with_alias_region(Some(region));
        builder.ins().store(flags, value, ptr, 0);
        let low = builder.ins().load(I64, flags, ptr, 0);
        let high = builder.ins().load(I64, flags, ptr, 8);
        (low, high)
    }

    fn translate_i64_pair_to_v128(
        &mut self,
        builder: &mut FunctionBuilder,
        low: ir::Value,
        high: ir::Value,
    ) -> ir::Value {
        let slot = builder.create_sized_stack_slot(ir::StackSlotData::new(
            ir::StackSlotKind::ExplicitSlot,
            16,
            8,
        ));
        let ptr = builder.ins().stack_addr(self.pointer_type(), slot, 0);
        let region = self.alias_regions.stack_slot_region(builder.func, slot);
        let flags = MemFlagsData::trusted().with_alias_region(Some(region));
        builder.ins().store(flags, low, ptr, 0);
        builder.ins().store(flags, high, ptr, 8);
        builder.ins().load(I8X16, flags, ptr, 0)
    }

    pub fn translate_exn_unbox(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        tag_index: TagIndex,
        exn_ref: ir::Value,
    ) -> WasmResult<SmallVec<[ir::Value; 4]>> {
        gc::translate_exn_unbox(self, builder, tag_index, exn_ref)
    }

    pub fn translate_exn_throw(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        tag_index: TagIndex,
        args: &[ir::Value],
    ) -> WasmResult<()> {
        gc::translate_exn_throw(self, builder, tag_index, args)
    }

    pub fn translate_exn_throw_ref(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        exnref: ir::Value,
    ) -> WasmResult<()> {
        gc::translate_exn_throw_ref(self, builder, exnref)
    }

    pub fn translate_array_new(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        elem: ir::Value,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        gc::translate_array_new(self, builder, array_type_index, elem, len)
    }

    pub fn translate_array_new_default(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        gc::translate_array_new_default(self, builder, array_type_index, len)
    }

    pub fn translate_array_new_fixed(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        elems: &[ir::Value],
    ) -> WasmResult<ir::Value> {
        gc::translate_array_new_fixed(self, builder, array_type_index, elems)
    }

    pub fn translate_array_new_data(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        data_index: DataIndex,
        data_offset: ir::Value,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        let interned_type_index = self.module.types[array_type_index].unwrap_module_type_index();
        let array_layout = self.array_layout(interned_type_index)?.clone();
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .array_new_data_per_element;
        gc::translate_array_new_entity(
            self,
            builder,
            array_type_index,
            CheckedEntity::Data {
                segment: data_index,
                element_size: array_layout.elem_size,
            },
            data_offset,
            len,
            cost,
        )
    }

    pub fn translate_array_new_elem(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        elem_index: ElemIndex,
        elem_offset: ir::Value,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .array_new_elem_per_element;
        gc::translate_array_new_entity(
            self,
            builder,
            array_type_index,
            CheckedEntity::Elem(elem_index),
            elem_offset,
            len,
            cost,
        )
    }

    pub fn translate_array_copy(
        &mut self,
        builder: &mut FunctionBuilder,
        dst_array_type_index: TypeIndex,
        dst_array: ir::Value,
        dst_index: ir::Value,
        src_array_type_index: TypeIndex,
        src_array: ir::Value,
        src_index: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let dst_ty = self.module.types[dst_array_type_index].unwrap_module_type_index();
        let src_ty = self.module.types[src_array_type_index].unwrap_module_type_index();
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .array_copy_per_element;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_copy(
            builder,
            CheckedEntity::Array {
                ty: dst_ty,
                array: dst_array,
                initialized: true,
            },
            CheckedEntity::Array {
                ty: src_ty,
                array: src_array,
                initialized: true,
            },
            dst_index,
            src_index,
            len,
        )?;
        self.post_translate_bulk_op(builder, fuel)
    }

    pub fn translate_array_fill(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        array: ir::Value,
        index: ir::Value,
        value: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let ty = self.module.types[array_type_index].unwrap_module_type_index();
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .array_fill_per_element;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_fill(
            builder,
            CheckedEntity::Array {
                ty,
                array,
                initialized: true,
            },
            index,
            value,
            len,
        )?;
        self.post_translate_bulk_op(builder, fuel)
    }

    pub fn translate_array_init_data(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        array: ir::Value,
        dst_index: ir::Value,
        data_index: DataIndex,
        data_offset: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let ty = self.module.types[array_type_index].unwrap_module_type_index();
        let array_layout = self.array_layout(ty)?.clone();
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .array_init_data_per_element;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_copy(
            builder,
            CheckedEntity::Array {
                array,
                ty,
                initialized: true,
            },
            CheckedEntity::Data {
                segment: data_index,
                element_size: array_layout.elem_size,
            },
            dst_index,
            data_offset,
            len,
        )?;
        self.post_translate_bulk_op(builder, fuel)
    }

    pub fn translate_array_init_elem(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        array: ir::Value,
        dst_index: ir::Value,
        elem_index: ElemIndex,
        elem_offset: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let ty = self.module.types[array_type_index].unwrap_module_type_index();
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .array_init_elem_per_element;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_copy(
            builder,
            CheckedEntity::Array {
                array,
                ty,
                initialized: true,
            },
            CheckedEntity::Elem(elem_index),
            dst_index,
            elem_offset,
            len,
        )?;
        self.post_translate_bulk_op(builder, fuel)
    }

    pub fn translate_array_len(
        &mut self,
        builder: &mut FunctionBuilder,
        array: ir::Value,
    ) -> WasmResult<ir::Value> {
        gc::translate_array_len(self, builder, array)
    }

    pub fn translate_array_get(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        array: ir::Value,
        index: ir::Value,
        extension: Option<Extension>,
    ) -> WasmResult<ir::Value> {
        gc::translate_array_get(self, builder, array_type_index, array, index, extension)
    }

    pub fn translate_array_set(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        array: ir::Value,
        index: ir::Value,
        value: ir::Value,
    ) -> WasmResult<()> {
        gc::translate_array_set(self, builder, array_type_index, array, index, value)
    }

    pub fn translate_transaction_tarray_new(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        elem: ir::Value,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        self.translate_transaction_tarray_record_new(builder, array_type_index, elem_ty, elem, len)
    }

    pub fn translate_transaction_tarray_new_default(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        let elem = self.transaction_default_field_value(builder, &elem_ty)?;
        self.translate_transaction_tarray_record_new(builder, array_type_index, elem_ty, elem, len)
    }

    pub fn translate_transaction_tarray_new_fixed(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        elems: &[ir::Value],
    ) -> WasmResult<ir::Value> {
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        self.translate_transaction_tarray_fixed_record_new_with_builtin(
            builder,
            BuiltinFunctionIndex::transaction_tarray_new_fixed(),
            array_type_index,
            None,
            elem_ty,
            elems,
        )
    }

    pub fn translate_transaction_tarray_new_data(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        data_index: TDataIndex,
        data_offset: ir::Value,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        let logical_data_index = data_index.as_u32();
        if builder.func.dfg.value_type(data_offset) != I32
            || builder.func.dfg.value_type(len) != I32
        {
            return Err(wasmtime_environ::WasmError::Unsupported(
                "transactional array.new_data for non-i32 indices is not implemented yet".into(),
            ));
        }
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        let tag = self.expected_transaction_object_value_abi_tag(elem_ty)?;
        let ty = self.module.types[array_type_index].unwrap_module_type_index();
        let element_size = self.array_layout(ty)?.elem_size;

        let pointer_type = self.pointer_type();
        let (data, data_len) = match self.translation.runtime_tdata_map[data_index] {
            Some(runtime_index) => {
                let runtime_index = self.module.runtime_tdata_index(runtime_index);
                (
                    self.load_runtime_data_base(builder, runtime_index),
                    self.load_runtime_data_length_as_pointer(builder, runtime_index),
                )
            }
            None => (
                builder.ins().iconst(pointer_type, 1),
                builder.ins().iconst(pointer_type, 0),
            ),
        };
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tarray_new_data(),
        );
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let array_type = pos
            .ins()
            .iconst(I32, i64::try_from(array_type_index.index()).unwrap());
        let data_len = cast_index_value_to_i64(&mut pos, data_len);
        let tag = pos.ins().iconst(I32, i64::from(tag));
        let element_size = pos.ins().iconst(I32, i64::from(element_size));
        let data_index = pos.ins().iconst(I32, i64::from(logical_data_index));
        let call = pos.ins().call(
            callee,
            &[
                vmctx,
                array_type,
                data_offset,
                len,
                data,
                data_len,
                tag,
                element_size,
                data_index,
            ],
        );
        Ok(pos.func.dfg.inst_results(call)[0])
    }

    pub fn translate_transaction_tarray_new_elem(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        elem_index: TElemIndex,
        elem_offset: ir::Value,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        let logical_elem_index = elem_index.as_u32();
        if builder.func.dfg.value_type(elem_offset) != I32
            || builder.func.dfg.value_type(len) != I32
        {
            return Err(wasmtime_environ::WasmError::Unsupported(
                "transactional array.new_elem for non-i32 indices is not implemented yet".into(),
            ));
        }
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        if !matches!(elem_ty, WasmStorageType::Val(WasmValType::Ref(_))) {
            return Err(wasmtime_environ::WasmError::Unsupported(
                "transactional array.new_elem requires reference element type".into(),
            ));
        }

        let pointer_type = self.pointer_type();
        let (elem, elem_len) = match self.translation.passive_telem_map[elem_index] {
            Some(passive_index) => {
                let vmctx = self.vmctx_val(&mut builder.cursor());
                let len_libcall = self
                    .builtin_functions
                    .passive_telem_segment_len(&mut builder.func);
                let base_libcall = self
                    .builtin_functions
                    .passive_telem_segment_base(builder.func);
                let idx = builder.ins().iconst(I32, i64::from(passive_index.as_u32()));
                let len_call = builder.ins().call(len_libcall, &[vmctx, idx]);
                let elem_len = builder.func.dfg.first_result(len_call);
                let base_call = builder.ins().call(base_libcall, &[vmctx, idx]);
                let elem = builder.func.dfg.first_result(base_call);
                (elem, elem_len)
            }
            None => (
                builder.ins().iconst(pointer_type, 1),
                builder.ins().iconst(pointer_type, 0),
            ),
        };
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tarray_new_elem(),
        );
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let array_type = pos
            .ins()
            .iconst(I32, i64::try_from(array_type_index.index()).unwrap());
        let elem_len = cast_index_value_to_i64(&mut pos, elem_len);
        let elem_index = pos.ins().iconst(I32, i64::from(logical_elem_index));
        let call = pos.ins().call(
            callee,
            &[
                vmctx,
                array_type,
                elem_offset,
                len,
                elem,
                elem_len,
                elem_index,
            ],
        );
        Ok(pos.func.dfg.inst_results(call)[0])
    }

    pub fn translate_transaction_tarray_len(
        &mut self,
        builder: &mut FunctionBuilder,
        array: ir::Value,
    ) -> WasmResult<ir::Value> {
        self.trapz(builder, array, crate::TRAP_NULL_REFERENCE);
        self.translate_transaction_tref_cast_read(builder, array)?;
        let callee = self
            .builtin_functions
            .load_builtin(builder.func, BuiltinFunctionIndex::transaction_tarray_len());
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let call = pos.ins().call(callee, &[vmctx, array]);
        let ptr = pos.func.dfg.inst_results(call)[0];
        self.translate_transaction_object_value_from_abi_pointer(
            builder,
            WasmStorageType::Val(WasmValType::I32),
            ptr,
            None,
        )
    }

    pub fn translate_transaction_tarray_get(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        array: ir::Value,
        index: ir::Value,
        extension: Option<Extension>,
    ) -> WasmResult<ir::Value> {
        self.trapz(builder, array, crate::TRAP_NULL_REFERENCE);
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        let callee = self
            .builtin_functions
            .load_builtin(builder.func, BuiltinFunctionIndex::transaction_tarray_get());
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let call = pos.ins().call(callee, &[vmctx, array, index]);
        let ptr = pos.func.dfg.inst_results(call)[0];
        self.translate_transaction_object_value_from_abi_pointer(builder, elem_ty, ptr, extension)
    }

    pub fn translate_transaction_tarray_set(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        array: ir::Value,
        index: ir::Value,
        value: ir::Value,
    ) -> WasmResult<()> {
        self.trapz(builder, array, crate::TRAP_NULL_REFERENCE);
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        let (tag, low, high) =
            self.translate_transaction_object_value_to_abi_values(builder, elem_ty, value)?;
        let callee = self
            .builtin_functions
            .load_builtin(builder.func, BuiltinFunctionIndex::transaction_tarray_set());
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        pos.ins()
            .call(callee, &[vmctx, array, index, tag, low, high]);
        Ok(())
    }

    pub fn translate_transaction_tarray_fill(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        array: ir::Value,
        index: ir::Value,
        value: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        let (tag, low, high) =
            self.translate_transaction_object_value_to_abi_values(builder, elem_ty, value)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tarray_fill(),
        );
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        pos.ins()
            .call(callee, &[vmctx, array, index, tag, low, high, len]);
        Ok(())
    }

    pub fn translate_transaction_tarray_copy(
        &mut self,
        builder: &mut FunctionBuilder,
        dst_array_type_index: TypeIndex,
        dst_array: ir::Value,
        dst_index: ir::Value,
        src_array_type_index: TypeIndex,
        src_array: ir::Value,
        src_index: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.transaction_array_element_type(dst_array_type_index)?;
        self.transaction_array_element_type(src_array_type_index)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tarray_copy(),
        );
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        pos.ins().call(
            callee,
            &[vmctx, dst_array, dst_index, src_array, src_index, len],
        );
        Ok(())
    }

    pub fn translate_transaction_tarray_init_data(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        array: ir::Value,
        dst_index: ir::Value,
        data_index: TDataIndex,
        data_offset: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let logical_data_index = data_index.as_u32();
        if builder.func.dfg.value_type(dst_index) != I32
            || builder.func.dfg.value_type(data_offset) != I32
            || builder.func.dfg.value_type(len) != I32
        {
            return Err(wasmtime_environ::WasmError::Unsupported(
                "transactional array.init_data for non-i32 indices is not implemented yet".into(),
            ));
        }
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        let tag = self.expected_transaction_object_value_abi_tag(elem_ty)?;
        let ty = self.module.types[array_type_index].unwrap_module_type_index();
        let element_size = self.array_layout(ty)?.elem_size;
        let pointer_type = self.pointer_type();
        let (data, data_len) = match self.translation.runtime_tdata_map[data_index] {
            Some(runtime_index) => {
                let runtime_index = self.module.runtime_tdata_index(runtime_index);
                (
                    self.load_runtime_data_base(builder, runtime_index),
                    self.load_runtime_data_length_as_pointer(builder, runtime_index),
                )
            }
            None => (
                builder.ins().iconst(pointer_type, 1),
                builder.ins().iconst(pointer_type, 0),
            ),
        };
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tarray_init_data(),
        );
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let data_len = cast_index_value_to_i64(&mut pos, data_len);
        let tag = pos.ins().iconst(I32, i64::from(tag));
        let element_size = pos.ins().iconst(I32, i64::from(element_size));
        let data_index = pos.ins().iconst(I32, i64::from(logical_data_index));
        pos.ins().call(
            callee,
            &[
                vmctx,
                array,
                dst_index,
                data_offset,
                len,
                data,
                data_len,
                tag,
                element_size,
                data_index,
            ],
        );
        Ok(())
    }

    pub fn translate_transaction_tarray_init_elem(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        array: ir::Value,
        dst_index: ir::Value,
        elem_index: TElemIndex,
        elem_offset: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let logical_elem_index = elem_index.as_u32();
        if builder.func.dfg.value_type(dst_index) != I32
            || builder.func.dfg.value_type(elem_offset) != I32
            || builder.func.dfg.value_type(len) != I32
        {
            return Err(wasmtime_environ::WasmError::Unsupported(
                "transactional array.init_elem for non-i32 indices is not implemented yet".into(),
            ));
        }
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        if !matches!(elem_ty, WasmStorageType::Val(WasmValType::Ref(_))) {
            return Err(wasmtime_environ::WasmError::Unsupported(
                "transactional array.init_elem requires reference element type".into(),
            ));
        }

        let pointer_type = self.pointer_type();
        let (elem, elem_len) = match self.translation.passive_telem_map[elem_index] {
            Some(passive_index) => {
                let vmctx = self.vmctx_val(&mut builder.cursor());
                let len_libcall = self
                    .builtin_functions
                    .passive_telem_segment_len(&mut builder.func);
                let base_libcall = self
                    .builtin_functions
                    .passive_telem_segment_base(builder.func);
                let idx = builder.ins().iconst(I32, i64::from(passive_index.as_u32()));
                let len_call = builder.ins().call(len_libcall, &[vmctx, idx]);
                let elem_len = builder.func.dfg.first_result(len_call);
                let base_call = builder.ins().call(base_libcall, &[vmctx, idx]);
                let elem = builder.func.dfg.first_result(base_call);
                (elem, elem_len)
            }
            None => (
                builder.ins().iconst(pointer_type, 1),
                builder.ins().iconst(pointer_type, 0),
            ),
        };
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tarray_init_elem(),
        );
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let elem_len = cast_index_value_to_i64(&mut pos, elem_len);
        let elem_index = pos.ins().iconst(I32, i64::from(logical_elem_index));
        pos.ins().call(
            callee,
            &[
                vmctx,
                array,
                dst_index,
                elem_offset,
                len,
                elem,
                elem_len,
                elem_index,
            ],
        );
        Ok(())
    }

    fn translate_transaction_tarray_record_new(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        elem_ty: WasmStorageType,
        elem: ir::Value,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        self.translate_transaction_tarray_record_new_with_builtin(
            builder,
            BuiltinFunctionIndex::transaction_tarray_new(),
            array_type_index,
            None,
            elem_ty,
            elem,
            len,
        )
    }

    fn translate_transaction_tarray_static_record_new(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        elem_ty: WasmStorageType,
        elem: ir::Value,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        let (tag, low, high) =
            self.translate_transaction_object_value_to_abi_values(builder, elem_ty, elem)?;
        let persistent_element_size =
            self.transaction_persistent_array_element_size(array_type_index)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tarray_static_new(),
        );
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let array_type = pos
            .ins()
            .iconst(I32, i64::try_from(array_type_index.index()).unwrap());
        let persistent_element_size = pos.ins().iconst(I32, i64::from(persistent_element_size));
        let element_is_object_ref = pos.ins().iconst(
            I32,
            if matches!(elem_ty, WasmStorageType::Val(WasmValType::Ref(_))) {
                1
            } else {
                0
            },
        );
        let call = pos.ins().call(
            callee,
            &[
                vmctx,
                array_type,
                persistent_element_size,
                element_is_object_ref,
                len,
                tag,
                low,
                high,
            ],
        );
        Ok(pos.func.dfg.inst_results(call)[0])
    }

    fn translate_transaction_tarray_static_fixed_record_new(
        &mut self,
        builder: &mut FunctionBuilder,
        array_type_index: TypeIndex,
        elems: &[ir::Value],
    ) -> WasmResult<ir::Value> {
        let elem_ty = self.transaction_array_element_type(array_type_index)?;
        let elem_types = vec![elem_ty; elems.len()];
        let elements_ptr =
            self.translate_transaction_object_values_to_stack(builder, &elem_types, elems)?;
        let persistent_element_size =
            self.transaction_persistent_array_element_size(array_type_index)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tarray_static_new_fixed(),
        );
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let array_type = pos
            .ins()
            .iconst(I32, i64::try_from(array_type_index.index()).unwrap());
        let persistent_element_size = pos.ins().iconst(I32, i64::from(persistent_element_size));
        let element_is_object_ref = pos.ins().iconst(
            I32,
            if matches!(elem_ty, WasmStorageType::Val(WasmValType::Ref(_))) {
                1
            } else {
                0
            },
        );
        let element_count = pos.ins().iconst(I32, i64::try_from(elems.len()).unwrap());
        let call = pos.ins().call(
            callee,
            &[
                vmctx,
                array_type,
                persistent_element_size,
                element_is_object_ref,
                element_count,
                elements_ptr,
            ],
        );
        Ok(pos.func.dfg.inst_results(call)[0])
    }

    fn translate_transaction_tarray_fixed_record_new_with_builtin(
        &mut self,
        builder: &mut FunctionBuilder,
        builtin: BuiltinFunctionIndex,
        array_type_index: TypeIndex,
        array_ref: Option<ir::Value>,
        elem_ty: WasmStorageType,
        elems: &[ir::Value],
    ) -> WasmResult<ir::Value> {
        let elem_types = vec![elem_ty; elems.len()];
        let elements_ptr =
            self.translate_transaction_object_values_to_stack(builder, &elem_types, elems)?;
        let persistent_element_size =
            self.transaction_persistent_array_element_size(array_type_index)?;
        let callee = self.builtin_functions.load_builtin(builder.func, builtin);
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let array_type = pos
            .ins()
            .iconst(I32, i64::try_from(array_type_index.index()).unwrap());
        let persistent_element_size = pos.ins().iconst(I32, i64::from(persistent_element_size));
        let element_is_object_ref = pos.ins().iconst(
            I32,
            if matches!(elem_ty, WasmStorageType::Val(WasmValType::Ref(_))) {
                1
            } else {
                0
            },
        );
        let element_count = pos.ins().iconst(I32, i64::try_from(elems.len()).unwrap());
        let mut args = vec![vmctx];
        if let Some(array_ref) = array_ref {
            args.push(array_ref);
            args.push(array_type);
            args.push(persistent_element_size);
            args.push(element_is_object_ref);
        } else {
            args.push(array_type);
        }
        args.push(element_count);
        args.push(elements_ptr);
        let call = pos.ins().call(callee, &args);
        if let Some(array_ref) = array_ref {
            Ok(array_ref)
        } else {
            Ok(pos.func.dfg.inst_results(call)[0])
        }
    }

    fn translate_transaction_tarray_record_new_with_builtin(
        &mut self,
        builder: &mut FunctionBuilder,
        builtin: BuiltinFunctionIndex,
        array_type_index: TypeIndex,
        array_ref: Option<ir::Value>,
        elem_ty: WasmStorageType,
        elem: ir::Value,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        let (tag, low, high) =
            self.translate_transaction_object_value_to_abi_values(builder, elem_ty, elem)?;
        let persistent_element_size =
            self.transaction_persistent_array_element_size(array_type_index)?;
        let callee = self.builtin_functions.load_builtin(builder.func, builtin);
        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let array_type = pos
            .ins()
            .iconst(I32, i64::try_from(array_type_index.index()).unwrap());
        let persistent_element_size = pos.ins().iconst(I32, i64::from(persistent_element_size));
        let element_is_object_ref = pos.ins().iconst(
            I32,
            if matches!(elem_ty, WasmStorageType::Val(WasmValType::Ref(_))) {
                1
            } else {
                0
            },
        );
        let mut args = vec![vmctx];
        if let Some(array_ref) = array_ref {
            args.push(array_ref);
            args.push(array_type);
            args.push(persistent_element_size);
            args.push(element_is_object_ref);
        } else {
            args.push(array_type);
        }
        args.extend([len, tag, low, high]);
        let call = pos.ins().call(callee, &args);
        if let Some(array_ref) = array_ref {
            Ok(array_ref)
        } else {
            Ok(pos.func.dfg.inst_results(call)[0])
        }
    }

    fn transaction_array_element_type(
        &mut self,
        array_type_index: TypeIndex,
    ) -> WasmResult<WasmStorageType> {
        let ty = self.module.types[array_type_index].unwrap_module_type_index();
        let array = self.types.unwrap_array(ty)?;
        self.ensure_transaction_array_element_type_supported(array.0.element_type)
    }

    fn ensure_transaction_array_element_type_supported(
        &self,
        ty: WasmStorageType,
    ) -> WasmResult<WasmStorageType> {
        self.ensure_transaction_struct_field_type_supported(ty)
    }

    pub fn translate_ref_eq(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        lhs: ir::Value,
        rhs: ir::Value,
        lhs_ty: WasmRefType,
        rhs_ty: WasmRefType,
    ) -> WasmResult<ir::Value> {
        // Inspect both operand types so ordinary ref.eq also uses stable
        // identity if validation admits references in the transaction hierarchy.
        #[cfg(feature = "transaction-address-offset")]
        if wasmtime_environ::uses_transaction_offset_abi(self.tunables, WasmValType::Ref(lhs_ty))
            || wasmtime_environ::uses_transaction_offset_abi(self.tunables, WasmValType::Ref(rhs_ty))
        {
            debug_assert!(wasmtime_environ::uses_transaction_offset_abi(
                self.tunables,
                WasmValType::Ref(lhs_ty)
            ));
            debug_assert!(wasmtime_environ::uses_transaction_offset_abi(
                self.tunables,
                WasmValType::Ref(rhs_ty)
            ));
            self.mark_transaction_object_reference(builder, lhs);
            self.mark_transaction_object_reference(builder, rhs);
            let callee = self
                .builtin_functions
                .load_builtin(builder.func, BuiltinFunctionIndex::transaction_ref_eq());
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let call = builder.ins().call(callee, &[vmctx, lhs, rhs]);
            // The normal builtin trampoline checks the u64 unwind sentinel
            // before returning the successful 0/1 result to this caller.
            let result = builder.func.dfg.inst_results(call)[0];
            return Ok(builder.ins().ireduce(I32, result));
        }
        #[cfg(not(feature = "transaction-address-offset"))]
        let _ = (lhs_ty, rhs_ty);
        let eq = builder.ins().icmp(IntCC::Equal, lhs, rhs);
        Ok(builder.ins().uextend(I32, eq))
    }

    pub fn translate_ref_test(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        test_ty: WasmRefType,
        gc_ref: ir::Value,
        gc_ref_ty: WasmRefType,
    ) -> WasmResult<ir::Value> {
        if test_ty.is_transactional_ref() || gc_ref_ty.is_transactional_ref() {
            debug_assert!(test_ty.is_transactional_ref() && gc_ref_ty.is_transactional_ref());
            return self.translate_transaction_tref_test(builder, test_ty, gc_ref, gc_ref_ty);
        }
        gc::translate_ref_test(self, builder, test_ty, gc_ref, gc_ref_ty)
    }

    fn translate_transaction_tref_test(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        test_ty: WasmRefType,
        gc_ref: ir::Value,
        gc_ref_ty: WasmRefType,
    ) -> WasmResult<ir::Value> {
        debug_assert!(test_ty.is_transactional_ref());
        debug_assert!(gc_ref_ty.is_transactional_ref());

        if test_ty.heap_type.is_bottom() {
            return if test_ty.nullable {
                self.translate_ref_is_null(builder.cursor(), gc_ref, gc_ref_ty)
            } else {
                Ok(builder.ins().iconst(I32, 0))
            };
        }
        if test_ty.heap_type.is_top() {
            return if test_ty.nullable {
                Ok(builder.ins().iconst(I32, 1))
            } else {
                let is_null = self.translate_ref_is_null(builder.cursor(), gc_ref, gc_ref_ty)?;
                let zero = builder.ins().iconst(I32, 0);
                let one = builder.ins().iconst(I32, 1);
                Ok(builder.ins().select(is_null, zero, one))
            };
        }
        if test_ty.heap_type == WasmHeapType::I31 {
            let mask = builder
                .ins()
                .iconst(I32, i64::from(wasmtime_environ::I31_DISCRIMINANT));
            let is_i31 = builder.ins().band(gc_ref, mask);
            return if test_ty.nullable {
                let is_null = self.translate_ref_is_null(builder.cursor(), gc_ref, gc_ref_ty)?;
                Ok(builder.ins().bor(is_null, is_i31))
            } else {
                Ok(is_i31)
            };
        }

        if let WasmHeapType::ConcreteFunc(ty) = test_ty.heap_type {
            let non_null = builder.create_block();
            let done = builder.create_block();
            let is_null = self.translate_ref_is_null(builder.cursor(), gc_ref, gc_ref_ty)?;
            let null_result = builder.ins().iconst(I32, test_ty.nullable as i64);
            builder
                .ins()
                .brif(is_null, done, &[null_result.into()], non_null, &[]);
            builder.switch_to_block(non_null);
            let expected_interned_ty = ty.unwrap_module_type_index();
            let expected_shared_ty =
                self.module_interned_to_shared_ty(&mut builder.cursor(), expected_interned_ty);
            let actual_shared_ty = self
                .alias_regions
                .vm_func_ref()
                .type_index()
                .load(&mut builder.cursor(), gc_ref);
            let result = self.is_subtype(
                builder,
                actual_shared_ty,
                expected_shared_ty,
                expected_interned_ty,
            );
            builder.ins().jump(done, &[result.into()]);
            builder.switch_to_block(done);
            let result = builder.append_block_param(done, I32);
            builder.seal_block(non_null);
            builder.seal_block(done);
            return Ok(result);
        }

        let (test_kind, expected_interned_ty) = Self::transaction_tref_test_kind(&test_ty)
            .expect("all non-trivial transactional ref tests must use transaction identities");
        debug_assert_eq!(
            builder.func.dfg.value_type(gc_ref),
            if self.tunables.uses_persistent_offset() {
                I64
            } else {
                I32
            }
        );

        let callee = self
            .builtin_functions
            .load_builtin(builder.func, BuiltinFunctionIndex::transaction_tref_test());
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let test_kind = builder.ins().iconst(I32, i64::from(test_kind));
        let nullable = builder.ins().iconst(I32, i64::from(test_ty.nullable as u8));
        let expected_type = match expected_interned_ty {
            Some(expected_interned_ty) => {
                self.module_interned_to_shared_ty(&mut builder.cursor(), expected_interned_ty)
            }
            None => builder
                .ins()
                .iconst(I32, TRANSACTION_TREF_TEST_EXPECTED_TYPE_NONE),
        };
        let call = builder
            .ins()
            .call(callee, &[vmctx, gc_ref, test_kind, nullable, expected_type]);
        Ok(builder.func.dfg.inst_results(call)[0])
    }

    fn transaction_tref_test_kind(
        test_ty: &WasmRefType,
    ) -> Option<(u32, Option<ModuleInternedTypeIndex>)> {
        match test_ty.heap_type {
            WasmHeapType::Eq => Some((TRANSACTION_TREF_TEST_KIND_EQ, None)),
            WasmHeapType::Struct => Some((TRANSACTION_TREF_TEST_KIND_STRUCT, None)),
            WasmHeapType::ConcreteStruct(index) => Some((
                TRANSACTION_TREF_TEST_KIND_STRUCT,
                Some(index.unwrap_module_type_index()),
            )),
            WasmHeapType::Array => Some((TRANSACTION_TREF_TEST_KIND_ARRAY, None)),
            WasmHeapType::ConcreteArray(index) => Some((
                TRANSACTION_TREF_TEST_KIND_ARRAY,
                Some(index.unwrap_module_type_index()),
            )),
            _ => None,
        }
    }

    pub fn translate_ref_null(
        &mut self,
        mut pos: cranelift_codegen::cursor::FuncCursor,
        ht: WasmHeapType,
    ) -> WasmResult<ir::Value> {
        Ok(match ht.top() {
            WasmHeapTopType::Func => pos.ins().iconst(self.pointer_type(), 0),
            // NB: null GC references don't need to be in stack maps.
            WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => {
                pos.ins().iconst(types::I32, 0)
            }
            WasmHeapTopType::Cont => {
                let zero = pos.ins().iconst(self.pointer_type(), 0);
                stack_switching::fatpointer::construct(self, &mut pos, zero, zero)
            }
        })
    }

    pub fn translate_ref_is_null(
        &mut self,
        mut pos: cranelift_codegen::cursor::FuncCursor,
        value: ir::Value,
        ty: WasmRefType,
    ) -> WasmResult<ir::Value> {
        // If we know the type is not nullable, then we don't actually need to
        // check for null.
        if !ty.nullable {
            return Ok(pos.ins().iconst(ir::types::I32, 0));
        }

        let byte_is_null = match ty.heap_type.top() {
            WasmHeapTopType::Cont => {
                let (_revision, contref) =
                    stack_switching::fatpointer::deconstruct(self, &mut pos, value);
                pos.ins()
                    .icmp_imm_s(cranelift_codegen::ir::condcodes::IntCC::Equal, contref, 0)
            }
            _ => pos
                .ins()
                .icmp_imm_s(cranelift_codegen::ir::condcodes::IntCC::Equal, value, 0),
        };

        Ok(pos.ins().uextend(ir::types::I32, byte_is_null))
    }

    pub fn translate_ref_func(
        &mut self,
        mut pos: cranelift_codegen::cursor::FuncCursor<'_>,
        func_index: FuncIndex,
    ) -> WasmResult<ir::Value> {
        let func_index = pos.ins().iconst(I32, func_index.as_u32() as i64);
        let ref_func = self.builtin_functions.ref_func(&mut pos.func);
        let vmctx = self.vmctx_val(&mut pos);

        let call_inst = pos.ins().call(ref_func, &[vmctx, func_index]);
        Ok(pos.func.dfg.first_result(call_inst))
    }

    pub(crate) fn translate_global_get(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        global_index: GlobalIndex,
    ) -> WasmResult<ir::Value> {
        match self.get_const_value_for_global(global_index) {
            Some(value) => match value {
                GlobalConstValue::I32(x) => Ok(builder.ins().iconst(ir::types::I32, i64::from(x))),
                GlobalConstValue::I64(x) => Ok(builder.ins().iconst(ir::types::I64, x)),
                GlobalConstValue::F32(x) => {
                    Ok(builder.ins().f32const(ir::immediates::Ieee32::with_bits(x)))
                }
                GlobalConstValue::F64(x) => {
                    Ok(builder.ins().f64const(ir::immediates::Ieee64::with_bits(x)))
                }
                GlobalConstValue::V128(x) => {
                    let data = x.to_le_bytes().to_vec().into();
                    let handle = builder.func.dfg.constants.insert(data);
                    Ok(builder.ins().vconst(ir::types::I8X16, handle))
                }
            },
            None => {
                let global_ty = self.module.globals[global_index];
                let wasm_ty = global_ty.wasm_ty;
                let (base, offset) = self.get_global_location(&mut builder.cursor(), global_index);

                if wasm_ty.is_vmgcref_type() {
                    let WasmValType::Ref(ref_ty) = wasm_ty else {
                        unreachable!()
                    };
                    let src = builder.ins().iadd_imm_s(base, i64::from(offset));
                    let region = self.global_alias_region(builder.func, global_index);
                    let mut flags =
                        if global_ty.mutability || gc::gc_compiler(self)?.is_moving_collector() {
                            ir::MemFlagsData::trusted()
                        } else {
                            ir::MemFlagsData::trusted().with_readonly().with_can_move()
                        };
                    flags.set_alias_region(Some(region));
                    gc::gc_compiler(self)?
                        .translate_read_gc_reference(self, builder, ref_ty, src, flags)
                } else {
                    let ty = super::value_type(self.isa, self.tunables, wasm_ty);
                    let mut flags = ir::MemFlagsData::trusted();
                    // Store vector globals in little-endian format to avoid
                    // byte swaps on big-endian platforms since at-rest vectors
                    // should already be in little-endian format anyway.
                    if ty.is_vector() {
                        flags.set_endianness(ir::Endianness::Little);
                    }
                    let region = self.global_alias_region(builder.func, global_index);
                    flags.set_alias_region(Some(region));
                    let value = builder.ins().load(ty, flags, base, offset);
                    Ok(self.transaction_produced_value(builder, value, wasm_ty))
                }
            }
        }
    }

    pub(crate) fn translate_global_set(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        global_index: GlobalIndex,
        val: ir::Value,
    ) -> WasmResult<()> {
        self.emit_global_set(builder, global_index, val, true)
    }

    /// Helper to translate the `global.set` instruction.
    ///
    /// The main difference with `translate_global_set`, the main entrypoint, is
    /// the `initialized` flag to indicate whether the global was previously
    /// initialized to a valid value.
    fn emit_global_set(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        global_index: GlobalIndex,
        val: ir::Value,
        initialized: bool,
    ) -> WasmResult<()> {
        debug_assert!(
            self.get_const_value_for_global(global_index).is_none(),
            "validation checks that Wasm cannot `global.set` constant globals"
        );

        let wasm_ty = self.module.globals[global_index].wasm_ty;
        let (base, offset) = self.get_global_location(&mut builder.cursor(), global_index);

        if wasm_ty.is_vmgcref_type() {
            let WasmValType::Ref(ty) = wasm_ty else {
                unreachable!()
            };
            let offset = builder.ins().iconst(self.pointer_type(), i64::from(offset));
            let src = builder.ins().iadd(base, offset);
            let region = self.global_alias_region(builder.func, global_index);
            let flags = ir::MemFlagsData::trusted().with_alias_region(Some(region));
            let mut gc = gc::gc_compiler(self)?;
            if initialized {
                gc.translate_write_gc_reference(self, builder, ty, src, val, flags)?;
            } else {
                gc.translate_init_gc_reference(self, builder, ty, src, val, flags)?;
            }
        } else {
            let ty = super::value_type(self.isa, self.tunables, wasm_ty);
            let mut flags = ir::MemFlagsData::trusted();
            // Like `global.get`, store globals in little-endian format.
            if ty.is_vector() {
                flags.set_endianness(ir::Endianness::Little);
            }
            let region = self.global_alias_region(builder.func, global_index);
            flags.set_alias_region(Some(region));
            debug_assert_eq!(ty, builder.func.dfg.value_type(val));
            builder.ins().store(flags, val, base, offset);
            self.update_global(builder, global_index, val);
        }
        Ok(())
    }

    pub fn translate_call_indirect<'a>(
        &mut self,
        builder: &'a mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        table_index: TableIndex,
        ty_index: TypeIndex,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<Option<CallRets>> {
        Call::new(builder, self, srcloc).indirect_call(
            TransactionCallTable::Ordinary(table_index),
            ty_index,
            sig_ref,
            callee,
            call_args,
        )
    }

    pub fn translate_transaction_call_indirect<'a>(
        &mut self,
        builder: &'a mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        table: TransactionCallTable,
        ty_index: TypeIndex,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<Option<CallRets>> {
        if matches!(table, TransactionCallTable::Transactional(_)) && !self.is_current_tfunc {
            self.translate_transaction_prepare_ttable_lookup(builder)?;
        }
        Call::new(builder, self, srcloc).indirect_call(table, ty_index, sig_ref, callee, call_args)
    }

    /// A transactional table can only be read while a transaction is active,
    /// but an ordinary function is allowed to use `tcall_indirect` as its
    /// transaction entry point. Start that transaction before the table
    /// lookup and hand ownership to the target; its normal tfunc entry/exit
    /// then owns the commit just as it does for a direct `tcall`.
    fn translate_transaction_prepare_ttable_lookup(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
    ) -> WasmResult<()> {
        let enter = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_enter_tblock(),
        );
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let call = builder.ins().call(enter, &[vmctx]);
        let enter_code = builder.func.dfg.inst_results(call)[0];
        let started = builder.ins().icmp_imm_s(IntCC::Equal, enter_code, 1);
        let handoff = builder.create_block();
        let continuation = builder.create_block();
        builder.ins().brif(started, handoff, &[], continuation, &[]);

        builder.switch_to_block(handoff);
        let transfer = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_transfer_tfunc_ownership(),
        );
        let vmctx = self.vmctx_val(&mut builder.cursor());
        builder.ins().call(transfer, &[vmctx]);
        builder.ins().jump(continuation, &[]);
        builder.seal_block(handoff);

        builder.switch_to_block(continuation);
        builder.seal_block(continuation);
        Ok(())
    }

    /// Returns `None` when the call was lowered to an unconditional trap and so
    /// everything after it is unreachable. See `Call::direct_call`.
    pub fn translate_call<'a>(
        &mut self,
        builder: &'a mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        callee_index: FuncIndex,
        sig_ref: ir::SigRef,
        call_args: &[ir::Value],
    ) -> WasmResult<Reachability<CallRets>> {
        Call::new(builder, self, srcloc).direct_call(callee_index, sig_ref, call_args)
    }

    pub fn translate_transaction_call<'a>(
        &mut self,
        builder: &'a mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        callee_index: FuncIndex,
        sig_ref: ir::SigRef,
        call_args: &[ir::Value],
    ) -> WasmResult<Reachability<CallRets>> {
        Call::new(builder, self, srcloc).direct_call(callee_index, sig_ref, call_args)
    }

    pub fn translate_return_transaction_call(
        &mut self,
        builder: &mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        callee_index: FuncIndex,
        sig_ref: ir::SigRef,
        call_args: &[ir::Value],
    ) -> WasmResult<()> {
        self.translate_transaction_transfer_tail_ownership(builder)?;
        let _ =
            Call::new_tail(builder, self, srcloc).direct_call(callee_index, sig_ref, call_args)?;
        Ok(())
    }

    pub fn translate_return_transaction_call_indirect(
        &mut self,
        builder: &mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        table: TransactionCallTable,
        ty_index: TypeIndex,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<()> {
        Call::new_tail(builder, self, srcloc)
            .transaction_indirect_tail_call(table, ty_index, sig_ref, callee, call_args)
    }

    pub fn translate_return_transaction_call_ref(
        &mut self,
        builder: &mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<()> {
        self.translate_transaction_transfer_tail_ownership(builder)?;
        Call::new_tail(builder, self, srcloc).call_ref(sig_ref, callee, call_args)?;
        Ok(())
    }

    fn translate_transaction_transfer_tail_ownership(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
    ) -> WasmResult<()> {
        self.translate_transaction_transfer_ownership(builder, true)
    }

    fn translate_transaction_transfer_active_ownership(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
    ) -> WasmResult<()> {
        self.translate_transaction_transfer_ownership(builder, false)
    }

    fn translate_transaction_transfer_ownership(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        request_start: bool,
    ) -> WasmResult<()> {
        if !self.transaction_may_be_active_on_return {
            if !request_start {
                return Ok(());
            }
            let callee = self.builtin_functions.load_builtin(
                builder.func,
                BuiltinFunctionIndex::transaction_start_tfunc_tail(),
            );
            let vmctx = self.vmctx_val(&mut builder.cursor());
            builder.ins().call(callee, &[vmctx]);
            return Ok(());
        }

        let began_var = self.ensure_transaction_began_in_function_var(builder);
        let began = builder.use_var(began_var);
        let owns_transaction = builder.ins().icmp_imm_s(IntCC::NotEqual, began, 0);
        let handoff = builder.create_block();
        let continuation = builder.create_block();
        let without_ownership = if request_start {
            builder.create_block()
        } else {
            continuation
        };
        builder
            .ins()
            .brif(owns_transaction, handoff, &[], without_ownership, &[]);

        builder.switch_to_block(handoff);
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_transfer_tfunc_ownership(),
        );
        let vmctx = self.vmctx_val(&mut builder.cursor());
        builder.ins().call(callee, &[vmctx]);
        builder.ins().jump(continuation, &[]);
        builder.seal_block(handoff);
        if request_start {
            builder.switch_to_block(without_ownership);
            builder.seal_block(without_ownership);
            let callee = self.builtin_functions.load_builtin(
                builder.func,
                BuiltinFunctionIndex::transaction_start_tfunc_tail(),
            );
            let vmctx = self.vmctx_val(&mut builder.cursor());
            builder.ins().call(callee, &[vmctx]);
            builder.ins().jump(continuation, &[]);
        }
        builder.switch_to_block(continuation);
        builder.seal_block(continuation);
        Ok(())
    }

    pub fn translate_call_ref<'a>(
        &mut self,
        builder: &'a mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<CallRets> {
        Call::new(builder, self, srcloc).call_ref(sig_ref, callee, call_args)
    }

    pub fn translate_return_call(
        &mut self,
        builder: &mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        callee_index: FuncIndex,
        sig_ref: ir::SigRef,
        call_args: &[ir::Value],
    ) -> WasmResult<()> {
        self.translate_transaction_transfer_active_ownership(builder)?;
        let _ =
            Call::new_tail(builder, self, srcloc).direct_call(callee_index, sig_ref, call_args)?;
        Ok(())
    }

    pub fn translate_return_call_indirect(
        &mut self,
        builder: &mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        table_index: TableIndex,
        ty_index: TypeIndex,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<()> {
        self.translate_transaction_transfer_active_ownership(builder)?;
        Call::new_tail(builder, self, srcloc).indirect_call(
            TransactionCallTable::Ordinary(table_index),
            ty_index,
            sig_ref,
            callee,
            call_args,
        )?;
        Ok(())
    }

    pub fn translate_return_call_ref(
        &mut self,
        builder: &mut FunctionBuilder,
        srcloc: ir::SourceLoc,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<()> {
        self.translate_transaction_transfer_active_ownership(builder)?;
        Call::new_tail(builder, self, srcloc).call_ref(sig_ref, callee, call_args)?;
        Ok(())
    }

    /// Returns two `ir::Value`s, the first of which is the vmctx for the memory
    /// `index` and the second of which is the `DefinedMemoryIndex` for `index`.
    ///
    /// Handles internally whether `index` is an imported memory or not.
    fn memory_vmctx_and_defined_index(
        &mut self,
        pos: &mut FuncCursor,
        index: MemoryIndex,
    ) -> (ir::Value, ir::Value) {
        let cur_vmctx = self.vmctx_val(pos);
        match self.module.defined_memory_index(index) {
            // This is a defined memory, so the vmctx is our own and the defined
            // index is `index` here.
            Some(index) => (cur_vmctx, pos.ins().iconst(I32, i64::from(index.as_u32()))),

            // This is an imported memory, so load the vmctx/defined index from
            // the import definition itself.
            None => {
                let import_off = self.offsets.imported_memories().at(index);
                let vmctx = self
                    .alias_regions
                    .vm_memory_import()
                    .vmctx()
                    .relative_to(import_off)
                    .load(pos, cur_vmctx);
                let index = self
                    .alias_regions
                    .vm_memory_import()
                    .index()
                    .relative_to(import_off)
                    .load(pos, cur_vmctx);
                (vmctx, index)
            }
        }
    }

    /// Resolve a native transactional-memory operand to its runtime instance
    /// and physical defined-memory slot.
    fn tmemory_vmctx_and_defined_index(
        &mut self,
        pos: &mut FuncCursor,
        index: TMemoryIndex,
    ) -> (ir::Value, ir::Value) {
        let cur_vmctx = self.vmctx_val(pos);
        match self.module.defined_tmemory_index(index) {
            Some(index) => {
                let index = self.module.runtime_defined_tmemory_index(index);
                (cur_vmctx, pos.ins().iconst(I32, i64::from(index.as_u32())))
            }
            None => {
                let index = self.module.runtime_imported_tmemory_index(index);
                let import_off = self.offsets.imported_memories().at(index);
                let vmctx = self
                    .alias_regions
                    .vm_memory_import()
                    .vmctx()
                    .relative_to(import_off)
                    .load(pos, cur_vmctx);
                let index = self
                    .alias_regions
                    .vm_memory_import()
                    .index()
                    .relative_to(import_off)
                    .load(pos, cur_vmctx);
                (vmctx, index)
            }
        }
    }

    /// Returns two `ir::Value`s, the first of which is the vmctx for the table
    /// `index` and the second of which is the `DefinedTableIndex` for `index`.
    ///
    /// Handles internally whether `index` is an imported table or not.
    fn table_vmctx_and_defined_index(
        &mut self,
        pos: &mut FuncCursor,
        index: TableIndex,
    ) -> (ir::Value, ir::Value) {
        // NB: the body of this method is similar to
        // `memory_vmctx_and_defined_index` above.
        let cur_vmctx = self.vmctx_val(pos);
        match self.module.defined_table_index(index) {
            Some(index) => (cur_vmctx, pos.ins().iconst(I32, i64::from(index.as_u32()))),
            None => {
                let import_off = self.offsets.imported_tables().at(index);
                let vmctx = self
                    .alias_regions
                    .vm_table_import()
                    .vmctx()
                    .relative_to(import_off)
                    .load(pos, cur_vmctx);
                let index = self
                    .alias_regions
                    .vm_table_import()
                    .index()
                    .relative_to(import_off)
                    .load(pos, cur_vmctx);
                (vmctx, index)
            }
        }
    }

    /// Resolve a native transactional-table operand to its runtime instance
    /// and physical defined-table slot.
    fn ttable_vmctx_and_defined_index(
        &mut self,
        pos: &mut FuncCursor,
        index: TTableIndex,
    ) -> (ir::Value, ir::Value) {
        let cur_vmctx = self.vmctx_val(pos);
        match self.module.defined_ttable_index(index) {
            Some(index) => {
                let index = self.module.runtime_defined_ttable_index(index);
                (cur_vmctx, pos.ins().iconst(I32, i64::from(index.as_u32())))
            }
            None => {
                let index = self.module.runtime_imported_ttable_index(index);
                let import_off = self.offsets.imported_tables().at(index);
                let vmctx = self
                    .alias_regions
                    .vm_table_import()
                    .vmctx()
                    .relative_to(import_off)
                    .load(pos, cur_vmctx);
                let index = self
                    .alias_regions
                    .vm_table_import()
                    .index()
                    .relative_to(import_off)
                    .load(pos, cur_vmctx);
                (vmctx, index)
            }
        }
    }

    pub fn translate_memory_grow(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        index: MemoryIndex,
        val: ir::Value,
    ) -> WasmResult<ir::Value> {
        let mut pos = builder.cursor();
        let memory_grow = self.builtin_functions.memory_grow(&mut pos.func);

        let (memory_vmctx, defined_memory_index) =
            self.memory_vmctx_and_defined_index(&mut pos, index);

        let index_type = self.memory(index).idx_type;
        let cost = self.tunables.operator_cost.variable().memory_grow_per_page;
        let fuel = self.pre_translate_bulk_op(builder, val, cost);
        let mut pos = builder.cursor();
        let val = self.cast_index_to_i64(&mut pos, val, index_type);
        let call_inst = pos
            .ins()
            .call(memory_grow, &[memory_vmctx, val, defined_memory_index]);
        let result = *pos.func.dfg.inst_results(call_inst).first().unwrap();
        let single_byte_pages = match self.memory(index).page_size_log2 {
            16 => false,
            0 => true,
            _ => unreachable!("only page sizes 2**0 and 2**16 are currently valid"),
        };
        let grow_result = self.convert_pointer_to_index_type(
            builder.cursor(),
            result,
            index_type,
            single_byte_pages,
        );

        // Consume fuel and do a fuel/epoch check only when the grow actually
        // succeeded.
        if fuel.is_some() {
            let current_block = builder.current_block().unwrap();
            let success_block = builder.create_block();
            let done_block = builder.create_block();
            builder.insert_block_after(success_block, current_block);
            builder.insert_block_after(done_block, success_block);

            // Flush outstanding fuel before branching.
            if self.tunables.consume_fuel {
                self.fuel_increment_var(builder);
            }
            let failure = builder.ins().iconst(index_type_to_ir_type(index_type), -1);
            let failed = builder.ins().icmp(IntCC::Equal, grow_result, failure);
            builder
                .ins()
                .brif(failed, done_block, &[], success_block, &[]);

            builder.switch_to_block(success_block);
            self.post_translate_bulk_op(builder, fuel)?;
            builder.ins().jump(done_block, &[]);

            builder.switch_to_block(done_block);
            builder.seal_block(success_block);
            builder.seal_block(done_block);
        }

        Ok(grow_result)
    }

    pub(crate) fn translate_transaction_structured_start(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        kind: TransactionControlKind,
        handler: Block,
        result_types: SmallVec<[WasmValType; 4]>,
        control_stack_depth: usize,
    ) -> WasmResult<()> {
        self.transaction_may_be_active_on_return = true;
        let zero = builder.ins().iconst(I8, 0);
        let local_snapshots = if kind == TransactionControlKind::TBlock {
            self.local_types
                .iter()
                .enumerate()
                .filter(|(_, ty)| **ty != types::INVALID)
                .map(|(index, _)| {
                    let local = Variable::from_u32(u32::try_from(index).unwrap());
                    (local, builder.use_var(local))
                })
                .collect()
        } else {
            SmallVec::new()
        };
        let (handler_enabled, started_here) = match kind {
            TransactionControlKind::TBlock => {
                let callee = self.builtin_functions.load_builtin(
                    builder.func,
                    BuiltinFunctionIndex::transaction_enter_tblock(),
                );
                let vmctx = self.vmctx_val(&mut builder.cursor());
                let call = builder.ins().call(callee, &[vmctx]);
                let enter_code = builder.func.dfg.inst_results(call)[0];
                let started = builder.ins().icmp_imm_s(IntCC::Equal, enter_code, 1);

                let began_var = self.ensure_transaction_began_in_function_var(builder);
                let already_began = builder.use_var(began_var);
                let began = builder.ins().bor(already_began, started);
                builder.def_var(began_var, began);
                (started, started)
            }
            TransactionControlKind::TTry => {
                let callee = self
                    .builtin_functions
                    .load_builtin(builder.func, BuiltinFunctionIndex::transaction_active());
                let vmctx = self.vmctx_val(&mut builder.cursor());
                let call = builder.ins().call(callee, &[vmctx]);
                let active = builder.func.dfg.inst_results(call)[0];
                let enabled = builder.ins().icmp_imm_s(IntCC::Equal, active, 0);
                (enabled, zero)
            }
        };

        self.transaction_try_stack.push(TransactionTryFrame {
            kind,
            handler,
            handler_enabled,
            started_here,
            result_types,
            local_snapshots,
            control_stack_depth,
            head_is_reachable: true,
            in_handler: false,
        });
        if kind == TransactionControlKind::TBlock {
            self.translate_transaction_reacquire_permissioned_locals(builder, started_here)?;
        }
        Ok(())
    }

    pub(crate) fn push_unreachable_transaction_control(
        &mut self,
        kind: TransactionControlKind,
        control_stack_depth: usize,
    ) {
        self.transaction_try_stack.push(TransactionTryFrame {
            kind,
            handler: Block::reserved_value(),
            handler_enabled: ir::Value::reserved_value(),
            started_here: ir::Value::reserved_value(),
            result_types: SmallVec::new(),
            local_snapshots: SmallVec::new(),
            control_stack_depth,
            head_is_reachable: false,
            in_handler: false,
        });
    }

    pub(crate) fn transaction_control_is_top(&self) -> bool {
        self.transaction_try_stack
            .last()
            .is_some_and(|frame| frame.control_stack_depth == self.stacks.control_stack.len())
    }

    pub(crate) fn translate_transaction_success_cleanup_at_depth(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        control_stack_depth: usize,
    ) -> WasmResult<()> {
        let (started, result_types) = self
            .transaction_try_stack
            .iter()
            .rev()
            .find(|frame| frame.control_stack_depth == control_stack_depth)
            .map(|frame| (frame.started_here, frame.result_types.clone()))
            .expect("transaction control frame at depth");
        let results = self.stacks.peekn(result_types.len()).to_vec();
        self.translate_transaction_commit_if_started(builder, started, &results, &result_types)
    }

    pub(crate) fn transaction_exit_requires_cleanup(&self, target_control_index: usize) -> bool {
        self.transaction_try_stack
            .iter()
            .any(|frame| !frame.in_handler && frame.control_stack_depth - 1 >= target_control_index)
    }

    pub(crate) fn translate_transaction_cleanup_for_control_exit(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        target_control_index: usize,
        results: &[ir::Value],
        result_types: &[WasmValType],
    ) -> WasmResult<()> {
        debug_assert_eq!(results.len(), result_types.len());
        let owners = self
            .transaction_try_stack
            .iter()
            .rev()
            .filter(|frame| {
                !frame.in_handler && frame.control_stack_depth - 1 >= target_control_index
            })
            .map(|frame| frame.started_here)
            .collect::<SmallVec<[_; 4]>>();
        for started in owners {
            self.translate_transaction_commit_if_started(builder, started, results, result_types)?;
        }
        Ok(())
    }

    fn translate_transaction_commit_if_started(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        started: ir::Value,
        results: &[ir::Value],
        result_types: &[WasmValType],
    ) -> WasmResult<()> {
        debug_assert_eq!(results.len(), result_types.len());
        let commit = builder.create_block();
        let continuation = builder.create_block();
        builder.ins().brif(started, commit, &[], continuation, &[]);

        builder.switch_to_block(commit);
        builder.seal_block(commit);
        for (result, ty) in results.iter().zip(result_types) {
            let WasmValType::Ref(ref_ty) = ty else {
                continue;
            };
            if !ref_ty.is_transactional_ref() {
                continue;
            }
            let builtin = match ref_ty.heap_type.top() {
                WasmHeapTopType::Any => BuiltinFunctionIndex::transaction_preserve_tref_result(),
                WasmHeapTopType::Extern => {
                    BuiltinFunctionIndex::transaction_preserve_textern_result()
                }
                WasmHeapTopType::Func | WasmHeapTopType::Exn | WasmHeapTopType::Cont => continue,
            };
            let callee = self.builtin_functions.load_builtin(builder.func, builtin);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            builder.ins().call(callee, &[vmctx, *result]);
        }
        self.translate_transaction_preserve_locals(builder)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_commit_structured(),
        );
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let call = builder.ins().call(callee, &[vmctx]);
        let status = builder.func.dfg.inst_results(call)[0];
        let conflicted = builder.ins().icmp_imm_s(IntCC::NotEqual, status, 0);
        let conflict = builder.create_block();
        let committed = builder.create_block();
        builder
            .ins()
            .brif(conflicted, conflict, &[], committed, &[]);

        builder.switch_to_block(conflict);
        builder.seal_block(conflict);
        let code = builder.ins().iconst(I32, 0);
        self.translate_transaction_failure_transfer(builder, code)?;

        builder.switch_to_block(committed);
        builder.seal_block(committed);
        self.stacks.reachable = true;
        let began_var = self.ensure_transaction_began_in_function_var(builder);
        let zero = builder.ins().iconst(I8, 0);
        builder.def_var(began_var, zero);
        self.translate_transaction_clear_permissioned_locals(builder)?;
        builder.ins().jump(continuation, &[]);

        builder.switch_to_block(continuation);
        builder.seal_block(continuation);
        Ok(())
    }

    pub(crate) fn translate_transaction_begin_handler(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
    ) -> WasmResult<()> {
        let (kind, local_snapshots) = self
            .transaction_try_stack
            .last()
            .map(|frame| (frame.kind, frame.local_snapshots.clone()))
            .expect("transaction handler frame");
        self.translate_transaction_lifecycle_builtin(
            builder,
            BuiltinFunctionIndex::transaction_ttry_end(),
        )?;
        if kind == TransactionControlKind::TBlock {
            let began_var = self.ensure_transaction_began_in_function_var(builder);
            let zero = builder.ins().iconst(I8, 0);
            builder.def_var(began_var, zero);
            for (local, value) in local_snapshots {
                builder.def_var(local, value);
            }
        }
        self.transaction_try_stack
            .last_mut()
            .expect("transaction handler frame")
            .in_handler = true;
        Ok(())
    }

    fn translate_transaction_preserve_locals(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
    ) -> WasmResult<()> {
        let locals = self
            .transaction_local_refs
            .iter()
            .enumerate()
            .filter_map(|(index, local)| {
                local
                    .filter(|local| local.permission == TransactionRefPermission::None)
                    .map(|local| (Variable::from_u32(u32::try_from(index).unwrap()), local.ty))
            })
            .collect::<SmallVec<[_; 8]>>();
        for (local, ty) in locals {
            let builtin = match ty.heap_type.top() {
                WasmHeapTopType::Any => BuiltinFunctionIndex::transaction_preserve_tref_result(),
                WasmHeapTopType::Extern => {
                    BuiltinFunctionIndex::transaction_preserve_textern_result()
                }
                WasmHeapTopType::Func | WasmHeapTopType::Exn | WasmHeapTopType::Cont => continue,
            };
            let value = builder.use_var(local);
            let callee = self.builtin_functions.load_builtin(builder.func, builtin);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            builder.ins().call(callee, &[vmctx, value]);
        }
        Ok(())
    }

    fn translate_transaction_clear_permissioned_locals(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
    ) -> WasmResult<()> {
        let locals = self
            .transaction_local_refs
            .iter()
            .enumerate()
            .filter_map(|(index, local)| {
                local
                    .filter(|local| local.permission != TransactionRefPermission::None)
                    .map(|local| (Variable::from_u32(u32::try_from(index).unwrap()), local.ty))
            })
            .collect::<SmallVec<[_; 8]>>();
        for (local, ty) in locals {
            let null = self.transaction_default_field_value(
                builder,
                &WasmStorageType::Val(WasmValType::Ref(ty)),
            )?;
            builder.def_var(local, null);
        }
        Ok(())
    }

    fn translate_transaction_reacquire_permissioned_locals(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        started_here: ir::Value,
    ) -> WasmResult<()> {
        let locals = self
            .transaction_local_refs
            .iter()
            .enumerate()
            .filter_map(|(index, local)| {
                local.and_then(|local| match local.permission {
                    TransactionRefPermission::None => None,
                    permission => Some((
                        Variable::from_u32(u32::try_from(index).unwrap()),
                        permission,
                    )),
                })
            })
            .collect::<SmallVec<[_; 8]>>();
        if locals.is_empty() {
            return Ok(());
        }

        let reacquire = builder.create_block();
        let continuation = builder.create_block();
        builder
            .ins()
            .brif(started_here, reacquire, &[], continuation, &[]);

        builder.switch_to_block(reacquire);
        builder.seal_block(reacquire);
        for (local, permission) in locals {
            let value = builder.use_var(local);
            match permission {
                TransactionRefPermission::None => unreachable!(),
                TransactionRefPermission::Read => {
                    self.translate_transaction_tref_cast_read(builder, value)?;
                }
                TransactionRefPermission::Write => {
                    self.translate_transaction_tref_cast_write(builder, value)?;
                }
            }
            self.translate_transaction_branch_if_failure_pending(builder)?;
        }
        builder.ins().jump(continuation, &[]);

        builder.switch_to_block(continuation);
        builder.seal_block(continuation);
        self.stacks.reachable = true;
        Ok(())
    }

    pub fn translate_transaction_fail_with_code(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        code: ir::Value,
    ) -> WasmResult<()> {
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_fail_with_code(),
        );
        let vmctx = self.vmctx_val(&mut builder.cursor());
        builder.ins().call(callee, &[vmctx, code]);
        self.translate_transaction_failure_transfer(builder, code)
    }

    fn translate_transaction_failure_transfer(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        code: ir::Value,
    ) -> WasmResult<()> {
        let targets = self
            .transaction_try_stack
            .iter()
            .rev()
            .filter(|frame| !frame.in_handler && frame.head_is_reachable)
            .map(|frame| (frame.handler, frame.handler_enabled))
            .collect::<Vec<_>>();

        for (handler, enabled) in targets {
            let next = builder.create_block();
            let args = [BlockArg::from(code)];
            builder.ins().brif(enabled, handler, &args, next, &[]);
            builder.switch_to_block(next);
            builder.seal_block(next);
        }

        let returns = self
            .wasm_func_ty
            .results()
            .iter()
            .map(|ty| self.default_wasm_value(builder, *ty))
            .collect::<WasmResult<Vec<_>>>()?;
        builder.ins().return_(&returns);
        self.stacks.reachable = false;
        Ok(())
    }

    pub fn translate_transaction_branch_if_failure_pending(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
    ) -> WasmResult<()> {
        if !self.stacks.reachable {
            return Ok(());
        }

        let vmctx = self.vmctx_val(&mut builder.cursor());
        let pending_callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_failure_pending(),
        );
        let pending_call = builder.ins().call(pending_callee, &[vmctx]);
        let pending = builder.func.dfg.inst_results(pending_call)[0];

        let code_callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_failure_code(),
        );
        let code_call = builder.ins().call(code_callee, &[vmctx]);
        let code = builder.func.dfg.inst_results(code_call)[0];

        let has_failure = builder.ins().icmp_imm_s(IntCC::NotEqual, pending, 0);
        let failure_block = builder.create_block();
        let continue_block = builder.create_block();
        builder
            .ins()
            .brif(has_failure, failure_block, &[], continue_block, &[]);

        builder.switch_to_block(failure_block);
        builder.seal_block(failure_block);
        self.translate_transaction_failure_transfer(builder, code)?;

        builder.switch_to_block(continue_block);
        builder.seal_block(continue_block);
        self.stacks.reachable = true;
        Ok(())
    }

    pub fn translate_transaction_textern_convert_tany(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        raw_ref: ir::Value,
    ) -> WasmResult<ir::Value> {
        self.translate_transaction_ref_conversion(
            builder,
            raw_ref,
            BuiltinFunctionIndex::transaction_textern_convert_tany(),
            WasmValType::Ref(WasmRefType {
                nullable: true,
                heap_type: WasmHeapType::Extern,
                transactional: true,
            }),
        )
    }

    pub fn translate_transaction_tany_convert_textern(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        raw_ref: ir::Value,
    ) -> WasmResult<ir::Value> {
        self.translate_transaction_ref_conversion(
            builder,
            raw_ref,
            BuiltinFunctionIndex::transaction_tany_convert_textern(),
            WasmValType::Ref(WasmRefType {
                nullable: true,
                heap_type: WasmHeapType::Any,
                transactional: true,
            }),
        )
    }

    fn translate_transaction_ref_conversion(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        raw_ref: ir::Value,
        builtin: BuiltinFunctionIndex,
        result_ty: WasmValType,
    ) -> WasmResult<ir::Value> {
        let null = builder.ins().icmp_imm_u(IntCC::Equal, raw_ref, 0);
        let null_block = builder.create_block();
        let convert_block = builder.create_block();
        let continuation = builder.create_block();
        let machine_type = super::value_type(self.isa, self.tunables, result_ty);
        builder.append_block_param(continuation, machine_type);
        builder
            .ins()
            .brif(null, null_block, &[], convert_block, &[]);

        builder.switch_to_block(null_block);
        let null_value = builder.ins().iconst(machine_type, 0);
        builder.ins().jump(continuation, &[null_value.into()]);
        builder.seal_block(null_block);

        builder.switch_to_block(convert_block);
        let callee = self.builtin_functions.load_builtin(builder.func, builtin);
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let call = builder.ins().call(callee, &[vmctx, raw_ref]);
        let raw = builder.func.dfg.inst_results(call)[0];
        let raw = if machine_type == I64 {
            raw
        } else {
            builder.ins().ireduce(machine_type, raw)
        };
        builder.ins().jump(continuation, &[raw.into()]);
        builder.seal_block(convert_block);

        builder.switch_to_block(continuation);
        builder.seal_block(continuation);
        let result = builder.block_params(continuation)[0];
        Ok(self.transaction_produced_value(builder, result, result_ty))
    }

    fn translate_transaction_enter_tfunc(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
    ) -> WasmResult<()> {
        self.transaction_may_be_active_on_return = true;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_enter_tfunc(),
        );
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let call = builder.ins().call(callee, &[vmctx]);
        let enter_code = builder.func.dfg.inst_results(call)[0];
        let skipped = builder.ins().icmp_imm_s(IntCC::Equal, enter_code, 2);
        let skip_block = builder.create_block();
        let continue_block = builder.create_block();
        builder
            .ins()
            .brif(skipped, skip_block, &[], continue_block, &[]);

        builder.switch_to_block(skip_block);
        let returns = self
            .wasm_func_ty
            .results()
            .iter()
            .map(|ty| self.default_wasm_value(builder, *ty))
            .collect::<WasmResult<Vec<_>>>()?;
        builder.ins().return_(&returns);
        builder.seal_block(skip_block);

        builder.switch_to_block(continue_block);
        builder.seal_block(continue_block);
        let began = enter_code;
        let began = builder.ins().ireduce(I8, began);
        let transaction_began_in_function_var =
            self.ensure_transaction_began_in_function_var(builder);
        builder.def_var(transaction_began_in_function_var, began);
        Ok(())
    }

    fn ensure_transaction_began_in_function_var(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
    ) -> Variable {
        if self.transaction_began_in_function_var.is_reserved_value() {
            let var = builder.declare_var(I8);
            let did_not_begin_transaction = builder.ins().iconst(I8, 0);
            builder.def_var(var, did_not_begin_transaction);
            self.transaction_began_in_function_var = var;
        }
        self.transaction_began_in_function_var
    }

    fn default_wasm_value(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        ty: WasmValType,
    ) -> WasmResult<ir::Value> {
        let mut cursor = builder.cursor();
        Ok(match ty {
            WasmValType::I32 => cursor.ins().iconst(I32, 0),
            WasmValType::I64 => cursor.ins().iconst(I64, 0),
            WasmValType::F32 => cursor.ins().f32const(0.0),
            WasmValType::F64 => cursor.ins().f64const(0.0),
            WasmValType::V128 => {
                let c = cursor.func.dfg.constants.insert(vec![0; 16].into());
                cursor.ins().vconst(I8X16, c)
            }
            WasmValType::Ref(_) => {
                let ty = super::value_type(self.isa, self.tunables, ty);
                cursor.ins().iconst(ty, 0)
            }
        })
    }

    pub fn translate_transaction_tglobal_get(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        global: TGlobalIndex,
    ) -> WasmResult<ir::Value> {
        self.ensure_transaction_global(global)?;
        let wasm_ty = self.module.tglobals[global].wasm_ty;
        let result_ty = self.transaction_global_value_type(wasm_ty)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tglobal_get(),
        );

        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let global = pos
            .ins()
            .iconst(I32, i64::try_from(global.index()).unwrap());
        let call = pos.ins().call(callee, &[vmctx, global]);
        let ptr = pos.func.dfg.inst_results(call)[0];

        let region = self.alias_regions.transaction_memory_region(builder.func);
        let flags = MemFlagsData::trusted().with_alias_region(Some(region));
        let result = builder.ins().load(result_ty, flags, ptr, 0);
        Ok(self.transaction_produced_value(builder, result, wasm_ty))
    }

    pub fn translate_transaction_tglobal_set(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        global: TGlobalIndex,
        val: ir::Value,
    ) -> WasmResult<()> {
        self.translate_transaction_tglobal_set_with_builtins(
            builder,
            global,
            val,
            BuiltinFunctionIndex::transaction_tglobal_set(),
            BuiltinFunctionIndex::transaction_tglobal_set_v128(),
        )
    }

    fn translate_transaction_tglobal_startup_set(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        global: TGlobalIndex,
        val: ir::Value,
    ) -> WasmResult<()> {
        self.translate_transaction_tglobal_set_with_builtins(
            builder,
            global,
            val,
            BuiltinFunctionIndex::transaction_tglobal_startup_set(),
            BuiltinFunctionIndex::transaction_tglobal_startup_set_v128(),
        )
    }

    fn translate_transaction_tglobal_set_with_builtins(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        global: TGlobalIndex,
        val: ir::Value,
        scalar_builtin: BuiltinFunctionIndex,
        v128_builtin: BuiltinFunctionIndex,
    ) -> WasmResult<()> {
        self.ensure_transaction_global(global)?;
        let wasm_ty = self.module.tglobals[global].wasm_ty;
        if wasm_ty.is_vmgcref_type() {
            self.needs_gc_heap = true;
        }
        let expected_ty = self.transaction_global_value_type(wasm_ty)?;
        debug_assert_eq!(expected_ty, builder.func.dfg.value_type(val));

        if matches!(wasm_ty, WasmValType::V128) {
            let callee = self
                .builtin_functions
                .load_builtin(builder.func, v128_builtin);
            let slot = builder.create_sized_stack_slot(ir::StackSlotData::new(
                ir::StackSlotKind::ExplicitSlot,
                16,
                4,
            ));
            let ptr = builder.ins().stack_addr(self.pointer_type(), slot, 0);
            let region = self.alias_regions.stack_slot_region(builder.func, slot);
            let flags = MemFlagsData::trusted().with_alias_region(Some(region));
            builder.ins().store(flags, val, ptr, 0);

            let mut pos = builder.cursor();
            let vmctx = self.vmctx_val(&mut pos);
            let global = pos
                .ins()
                .iconst(I32, i64::try_from(global.index()).unwrap());
            pos.ins().call(callee, &[vmctx, global, ptr]);
            return Ok(());
        }

        let callee = self
            .builtin_functions
            .load_builtin(builder.func, scalar_builtin);
        let (tag, value) = self.transaction_global_value_payload(builder, wasm_ty, val)?;

        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);
        let global = pos
            .ins()
            .iconst(I32, i64::try_from(global.index()).unwrap());
        let tag = pos.ins().iconst(I32, i64::from(tag));
        pos.ins().call(callee, &[vmctx, global, tag, value]);
        Ok(())
    }

    fn transaction_global_value_type(&self, ty: WasmValType) -> WasmResult<ir::Type> {
        match ty {
            WasmValType::I32
            | WasmValType::I64
            | WasmValType::F32
            | WasmValType::F64
            | WasmValType::V128
            | WasmValType::Ref(_) => Ok(super::value_type(self.isa, self.tunables, ty)),
        }
    }

    fn transaction_global_value_payload(
        &self,
        builder: &mut FunctionBuilder<'_>,
        ty: WasmValType,
        val: ir::Value,
    ) -> WasmResult<(u32, ir::Value)> {
        match ty {
            WasmValType::I32 => Ok((0, builder.ins().uextend(I64, val))),
            WasmValType::I64 => Ok((1, val)),
            WasmValType::F32 => {
                let bits = builder.ins().bitcast(I32, MemFlagsData::new(), val);
                Ok((2, builder.ins().uextend(I64, bits)))
            }
            WasmValType::F64 => {
                let bits = builder.ins().bitcast(I64, MemFlagsData::new(), val);
                Ok((3, bits))
            }
            WasmValType::V128 => Err(wasmtime_environ::WasmError::Unsupported(
                "transactional global type is not implemented yet".into(),
            )),
            WasmValType::Ref(ref_ty) => match ref_ty.heap_type.top() {
                WasmHeapTopType::Func => {
                    let val_ty = builder.func.dfg.value_type(val);
                    let value = if val_ty == I64 {
                        val
                    } else {
                        debug_assert_eq!(val_ty, self.pointer_type());
                        builder.ins().uextend(I64, val)
                    };
                    Ok((5, value))
                }
                WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => Ok((
                    if ref_ty.is_transactional_ref()
                        && ref_ty.heap_type.top() == WasmHeapTopType::Any
                    {
                        6
                    } else {
                        4
                    },
                    if builder.func.dfg.value_type(val) == I64 {
                        val
                    } else {
                        builder.ins().uextend(I64, val)
                    },
                )),
                WasmHeapTopType::Cont => Err(wasmtime_environ::WasmError::Unsupported(
                    "transactional contref global is not implemented yet".into(),
                )),
            },
        }
    }

    pub fn translate_transaction_tmemory_load(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory: TMemoryIndex,
        addr: ir::Value,
        offset: u64,
        len: u32,
    ) -> WasmResult<ir::Value> {
        self.ensure_transaction_memory(memory)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tmemory_load(),
        );
        let index_type = self.module.tmemories[memory].idx_type;

        let mut pos = builder.cursor();
        let (memory_vmctx, defined_memory_index) =
            self.tmemory_vmctx_and_defined_index(&mut pos, memory);
        let addr = self.cast_index_to_i64(&mut pos, addr, index_type);
        let offset = pos.ins().iconst(I64, offset as i64);
        let len = pos.ins().iconst(I32, i64::from(len));
        let call = pos.ins().call(
            callee,
            &[memory_vmctx, defined_memory_index, addr, offset, len],
        );
        let ptr = pos.func.dfg.inst_results(call)[0];
        Ok(ptr)
    }

    pub fn translate_transaction_tmemory_store(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory: TMemoryIndex,
        addr: ir::Value,
        offset: u64,
        len: u32,
    ) -> WasmResult<ir::Value> {
        self.ensure_transaction_memory(memory)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tmemory_store(),
        );
        let index_type = self.module.tmemories[memory].idx_type;

        let mut pos = builder.cursor();
        let (memory_vmctx, defined_memory_index) =
            self.tmemory_vmctx_and_defined_index(&mut pos, memory);
        let addr = self.cast_index_to_i64(&mut pos, addr, index_type);
        let offset = pos.ins().iconst(I64, offset as i64);
        let len = pos.ins().iconst(I32, i64::from(len));
        let call = pos.ins().call(
            callee,
            &[memory_vmctx, defined_memory_index, addr, offset, len],
        );
        let ptr = pos.func.dfg.inst_results(call)[0];
        Ok(ptr)
    }

    pub fn translate_transaction_tmemory_size(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory: TMemoryIndex,
    ) -> WasmResult<ir::Value> {
        self.ensure_transaction_memory(memory)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tmemory_size(),
        );
        let index_type = self.module.tmemories[memory].idx_type;

        let mut pos = builder.cursor();
        let (memory_vmctx, defined_memory_index) =
            self.tmemory_vmctx_and_defined_index(&mut pos, memory);
        let call = pos
            .ins()
            .call(callee, &[memory_vmctx, defined_memory_index]);
        let pages = pos.func.dfg.inst_results(call)[0];
        let single_byte_pages = match self.module.tmemories[memory].page_size_log2 {
            16 => false,
            0 => true,
            _ => unreachable!("only page sizes 2**0 and 2**16 are currently valid"),
        };
        Ok(self.convert_pointer_to_index_type(
            builder.cursor(),
            pages,
            index_type,
            single_byte_pages,
        ))
    }

    pub fn translate_transaction_tmemory_grow(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory: TMemoryIndex,
        delta: ir::Value,
    ) -> WasmResult<ir::Value> {
        self.ensure_transaction_memory(memory)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tmemory_grow(),
        );
        let index_type = self.module.tmemories[memory].idx_type;

        let mut pos = builder.cursor();
        let (memory_vmctx, defined_memory_index) =
            self.tmemory_vmctx_and_defined_index(&mut pos, memory);
        let delta = self.cast_index_to_i64(&mut pos, delta, index_type);
        let call = pos
            .ins()
            .call(callee, &[memory_vmctx, defined_memory_index, delta]);
        let previous_pages = pos.func.dfg.inst_results(call)[0];
        let single_byte_pages = match self.module.tmemories[memory].page_size_log2 {
            16 => false,
            0 => true,
            _ => unreachable!("only page sizes 2**0 and 2**16 are currently valid"),
        };
        Ok(self.convert_pointer_to_index_type(
            builder.cursor(),
            previous_pages,
            index_type,
            single_byte_pages,
        ))
    }

    pub fn translate_transaction_tmemory_fill(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory: TMemoryIndex,
        dst: ir::Value,
        val: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.ensure_transaction_memory(memory)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tmemory_fill(),
        );
        let index_type = self.module.tmemories[memory].idx_type;

        let mut pos = builder.cursor();
        let (memory_vmctx, defined_memory_index) =
            self.tmemory_vmctx_and_defined_index(&mut pos, memory);
        let dst = self.cast_index_to_i64(&mut pos, dst, index_type);
        let len = self.cast_index_to_i64(&mut pos, len, index_type);
        pos.ins()
            .call(callee, &[memory_vmctx, defined_memory_index, dst, val, len]);
        Ok(())
    }

    pub fn translate_transaction_tmemory_copy(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        dst_memory: TMemoryIndex,
        src_memory: TMemoryIndex,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.ensure_transaction_memory(dst_memory)?;
        self.ensure_transaction_memory(src_memory)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tmemory_copy(),
        );
        let dst_index_type = self.module.tmemories[dst_memory].idx_type;
        let src_index_type = self.module.tmemories[src_memory].idx_type;

        let mut pos = builder.cursor();
        let (dst_vmctx, defined_dst_memory) =
            self.tmemory_vmctx_and_defined_index(&mut pos, dst_memory);
        let (src_vmctx, defined_src_memory) =
            self.tmemory_vmctx_and_defined_index(&mut pos, src_memory);
        let dst = self.cast_index_to_i64(&mut pos, dst, dst_index_type);
        let src = self.cast_index_to_i64(&mut pos, src, src_index_type);
        let len = cast_index_value_to_i64(&mut pos, len);
        pos.ins().call(
            callee,
            &[
                dst_vmctx,
                defined_dst_memory,
                src_vmctx,
                defined_src_memory,
                dst,
                src,
                len,
            ],
        );
        Ok(())
    }

    pub fn translate_transaction_tmemory_init(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory: TMemoryIndex,
        seg_index: TDataIndex,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let logical_data_index = seg_index.as_u32();
        self.ensure_transaction_memory(memory)?;
        if builder.func.dfg.value_type(src) != I32 || builder.func.dfg.value_type(len) != I32 {
            return Err(wasmtime_environ::WasmError::Unsupported(
                "transactional tmemory.init for memory64 is not implemented yet".into(),
            ));
        }
        let pointer_type = self.pointer_type();
        let (data, data_len) = match self.translation.runtime_tdata_map[seg_index] {
            Some(runtime_index) => {
                let runtime_index = self.module.runtime_tdata_index(runtime_index);
                (
                    self.load_runtime_data_base(builder, runtime_index),
                    self.load_runtime_data_length_as_pointer(builder, runtime_index),
                )
            }
            None => (
                builder.ins().iconst(pointer_type, 1),
                builder.ins().iconst(pointer_type, 0),
            ),
        };
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tmemory_init(),
        );
        let index_type = self.module.tmemories[memory].idx_type;

        let mut pos = builder.cursor();
        let (memory_vmctx, defined_memory_index) =
            self.tmemory_vmctx_and_defined_index(&mut pos, memory);
        let dst = self.cast_index_to_i64(&mut pos, dst, index_type);
        let src = self.cast_index_to_i64(&mut pos, src, IndexType::I32);
        let len = self.cast_index_to_i64(&mut pos, len, IndexType::I32);
        let data_len = cast_index_value_to_i64(&mut pos, data_len);
        let data_index = pos.ins().iconst(I32, i64::from(logical_data_index));
        pos.ins().call(
            callee,
            &[
                memory_vmctx,
                defined_memory_index,
                dst,
                src,
                len,
                data,
                data_len,
                data_index,
            ],
        );
        Ok(())
    }

    fn translate_transaction_tmemory_static_init(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory: TMemoryIndex,
        dst: ir::Value,
        data_index: RuntimeTDataIndex,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.ensure_transaction_memory(memory)?;
        let data_index = self.module.runtime_tdata_index(data_index);
        let data = self.load_runtime_data_base(builder, data_index);
        let data_len = self.load_runtime_data_length_as_pointer(builder, data_index);
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_tmemory_static_init(),
        );
        let index_type = self.module.tmemories[memory].idx_type;

        let mut pos = builder.cursor();
        let (memory_vmctx, defined_memory_index) =
            self.tmemory_vmctx_and_defined_index(&mut pos, memory);
        let dst = self.cast_index_to_i64(&mut pos, dst, index_type);
        let len = self.cast_index_to_i64(&mut pos, len, IndexType::I32);
        let data_len = cast_index_value_to_i64(&mut pos, data_len);
        pos.ins().call(
            callee,
            &[memory_vmctx, defined_memory_index, dst, len, data, data_len],
        );
        Ok(())
    }

    pub fn translate_transaction_tdata_drop(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        seg_index: TDataIndex,
    ) -> WasmResult<()> {
        let callee = self
            .builtin_functions
            .load_builtin(builder.func, BuiltinFunctionIndex::transaction_tdata_drop());
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let data = builder.ins().iconst(I32, i64::from(seg_index.as_u32()));
        builder.ins().call(callee, &[vmctx, data]);
        Ok(())
    }

    pub fn translate_transaction_ttable_size(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
    ) -> WasmResult<ir::Value> {
        self.ensure_transaction_table(table_index)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_ttable_size(),
        );
        let index_type = self.module.ttables[table_index].idx_type;

        let mut pos = builder.cursor();
        let (table_vmctx, defined_table_index) =
            self.ttable_vmctx_and_defined_index(&mut pos, table_index);
        let call = pos.ins().call(callee, &[table_vmctx, defined_table_index]);
        let size = pos.func.dfg.inst_results(call)[0];
        Ok(self.convert_pointer_to_index_type(builder.cursor(), size, index_type, false))
    }

    pub fn translate_transaction_ttable_grow(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        delta: ir::Value,
        init_value: ir::Value,
    ) -> WasmResult<ir::Value> {
        self.ensure_transaction_table(table_index)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_ttable_grow(),
        );
        let index_type = self.module.ttables[table_index].idx_type;

        let mut pos = builder.cursor();
        let (table_vmctx, defined_table_index) =
            self.ttable_vmctx_and_defined_index(&mut pos, table_index);
        let delta64 = self.cast_index_to_i64(&mut pos, delta, index_type);
        let ref_top = self.module.ttables[table_index].ref_type.heap_type.top();
        let init_value = match ref_top {
            WasmHeapTopType::Func => init_value,
            WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => {
                if self.pointer_type() == I32 {
                    init_value
                } else {
                    pos.ins().uextend(self.pointer_type(), init_value)
                }
            }
            WasmHeapTopType::Cont => {
                return Err(wasmtime_environ::WasmError::Unsupported(
                    "transactional contref table is not implemented yet".into(),
                ));
            }
        };
        let call = pos.ins().call(
            callee,
            &[table_vmctx, defined_table_index, delta64, init_value],
        );
        let result = pos.func.dfg.inst_results(call)[0];
        Ok(self.convert_pointer_to_index_type(builder.cursor(), result, index_type, false))
    }

    pub fn translate_transaction_ttable_get(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        index: ir::Value,
    ) -> WasmResult<ir::Value> {
        self.ensure_transaction_table(table_index)?;
        let ref_type = self.module.ttables[table_index].ref_type;
        let ref_top = ref_type.heap_type.top();
        let callee = self
            .builtin_functions
            .load_builtin(builder.func, BuiltinFunctionIndex::transaction_ttable_get());
        let index_type = self.module.ttables[table_index].idx_type;

        let mut pos = builder.cursor();
        let (table_vmctx, defined_table_index) =
            self.ttable_vmctx_and_defined_index(&mut pos, table_index);
        let index = self.cast_index_to_i64(&mut pos, index, index_type);
        let call = pos
            .ins()
            .call(callee, &[table_vmctx, defined_table_index, index]);
        let value = pos.func.dfg.inst_results(call)[0];
        if wasmtime_environ::uses_transaction_offset_abi(self.tunables, WasmValType::Ref(ref_type)) {
            debug_assert_eq!(self.pointer_type(), I64);
            builder.declare_value_needs_stack_map(value);
            return Ok(value);
        }
        match ref_top {
            WasmHeapTopType::Func => Ok(value),
            WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => {
                if self.pointer_type() == I32 {
                    Ok(value)
                } else {
                    Ok(pos.ins().ireduce(I32, value))
                }
            }
            WasmHeapTopType::Cont => Err(wasmtime_environ::WasmError::Unsupported(
                "transactional contref table is not implemented yet".into(),
            )),
        }
    }

    pub fn translate_transaction_ttable_set(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        value: ir::Value,
        index: ir::Value,
    ) -> WasmResult<()> {
        self.translate_transaction_ttable_set_with_builtin(
            builder,
            table_index,
            value,
            index,
            BuiltinFunctionIndex::transaction_ttable_set(),
        )
    }

    fn translate_transaction_ttable_startup_set(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        value: ir::Value,
        index: ir::Value,
    ) -> WasmResult<()> {
        self.translate_transaction_ttable_set_with_builtin(
            builder,
            table_index,
            value,
            index,
            BuiltinFunctionIndex::transaction_ttable_startup_set(),
        )
    }

    fn translate_transaction_ttable_set_with_builtin(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        value: ir::Value,
        index: ir::Value,
        builtin: BuiltinFunctionIndex,
    ) -> WasmResult<()> {
        self.ensure_transaction_table(table_index)?;
        let ref_top = self.module.ttables[table_index].ref_type.heap_type.top();
        let callee = self.builtin_functions.load_builtin(builder.func, builtin);
        let index_type = self.module.ttables[table_index].idx_type;

        let mut pos = builder.cursor();
        let (table_vmctx, defined_table_index) =
            self.ttable_vmctx_and_defined_index(&mut pos, table_index);
        let index = self.cast_index_to_i64(&mut pos, index, index_type);
        let value = match ref_top {
            WasmHeapTopType::Func => value,
            WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => {
                if pos.func.dfg.value_type(value) == self.pointer_type() {
                    value
                } else {
                    pos.ins().uextend(self.pointer_type(), value)
                }
            }
            WasmHeapTopType::Cont => {
                return Err(wasmtime_environ::WasmError::Unsupported(
                    "transactional contref table is not implemented yet".into(),
                ));
            }
        };
        if builtin == BuiltinFunctionIndex::transaction_ttable_startup_set() {
            let imported = pos.ins().iconst(
                I32,
                i64::from(self.module.defined_ttable_index(table_index).is_none()),
            );
            pos.ins().call(
                callee,
                &[table_vmctx, defined_table_index, index, value, imported],
            );
        } else {
            pos.ins()
                .call(callee, &[table_vmctx, defined_table_index, index, value]);
        }
        Ok(())
    }

    fn translate_transaction_ttable_startup_check_range(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        start: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.ensure_transaction_table(table_index)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_ttable_startup_check_range(),
        );
        let index_type = self.module.ttables[table_index].idx_type;

        let mut pos = builder.cursor();
        let (table_vmctx, defined_table_index) =
            self.ttable_vmctx_and_defined_index(&mut pos, table_index);
        let start = self.cast_index_to_i64(&mut pos, start, index_type);
        let len = self.cast_index_to_i64(&mut pos, len, index_type);
        pos.ins()
            .call(callee, &[table_vmctx, defined_table_index, start, len]);
        Ok(())
    }

    fn translate_transaction_ttable_startup_fill(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        dest: ir::Value,
        value: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        if !self.tunables.epoch_interruption && !self.tunables.consume_fuel {
            return self.translate_transaction_ttable_startup_fill_uninterruptible(
                builder,
                table_index,
                dest,
                value,
                len,
            );
        }
        self.translate_transaction_ttable_startup_check_range(builder, table_index, dest, len)?;

        let current_block = builder.current_block().unwrap();
        let loop_block = builder.create_block();
        let continue_block = builder.create_block();
        builder.ensure_inserted_block();
        builder.insert_block_after(loop_block, current_block);
        builder.insert_block_after(continue_block, loop_block);

        if self.tunables.consume_fuel {
            self.fuel_increment_var(builder);
        }

        builder.ins().brif(
            len,
            loop_block,
            &[dest.into(), len.into()],
            continue_block,
            &[],
        );

        builder.switch_to_block(loop_block);
        let index_type = builder.func.dfg.value_type(dest);
        let len_type = builder.func.dfg.value_type(len);
        let current = builder.append_block_param(loop_block, index_type);
        let remaining = builder.append_block_param(loop_block, len_type);
        if self.tunables.consume_fuel {
            self.fuel_consumed += 1;
        }
        self.translate_loop_header(builder);
        self.translate_transaction_ttable_startup_set(builder, table_index, value, current)?;
        let next = builder.ins().iadd_imm_s(current, 1);
        let remaining = builder.ins().iadd_imm_s(remaining, -1);
        let done = builder.ins().icmp_imm_s(IntCC::Equal, remaining, 0);
        builder.ins().brif(
            done,
            continue_block,
            &[],
            loop_block,
            &[next.into(), remaining.into()],
        );

        builder.switch_to_block(continue_block);
        builder.seal_block(loop_block);
        builder.seal_block(continue_block);
        Ok(())
    }

    fn translate_transaction_ttable_startup_fill_uninterruptible(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        dest: ir::Value,
        value: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.ensure_transaction_table(table_index)?;
        let ref_top = self.module.ttables[table_index].ref_type.heap_type.top();
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_ttable_startup_fill(),
        );
        let index_type = self.module.ttables[table_index].idx_type;

        let mut pos = builder.cursor();
        let (table_vmctx, defined_table_index) =
            self.ttable_vmctx_and_defined_index(&mut pos, table_index);
        let dest = self.cast_index_to_i64(&mut pos, dest, index_type);
        let len = self.cast_index_to_i64(&mut pos, len, index_type);
        let value = match ref_top {
            WasmHeapTopType::Func => value,
            WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => {
                if pos.func.dfg.value_type(value) == self.pointer_type() {
                    value
                } else {
                    pos.ins().uextend(self.pointer_type(), value)
                }
            }
            WasmHeapTopType::Cont => {
                return Err(wasmtime_environ::WasmError::Unsupported(
                    "transactional contref table is not implemented yet".into(),
                ));
            }
        };
        let imported = pos.ins().iconst(
            I32,
            i64::from(self.module.defined_ttable_index(table_index).is_none()),
        );
        pos.ins().call(
            callee,
            &[table_vmctx, defined_table_index, dest, len, value, imported],
        );
        Ok(())
    }

    pub fn translate_transaction_ttable_fill(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        dest: ir::Value,
        value: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.translate_transaction_ttable_startup_fill(builder, table_index, dest, value, len)
    }

    pub fn translate_transaction_ttable_copy(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        dst_table_index: TTableIndex,
        src_table_index: TTableIndex,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.ensure_transaction_table(dst_table_index)?;
        self.ensure_transaction_table(src_table_index)?;
        self.ensure_transaction_table_funcref(dst_table_index)?;
        self.ensure_transaction_table_funcref(src_table_index)?;
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_ttable_copy(),
        );
        let mut pos = builder.cursor();
        let (dst_vmctx, dst_table) = self.ttable_vmctx_and_defined_index(&mut pos, dst_table_index);
        let (src_vmctx, src_table) = self.ttable_vmctx_and_defined_index(&mut pos, src_table_index);
        if dst_vmctx != src_vmctx {
            return Err(wasmtime_environ::WasmError::Unsupported(
                "ttable.copy across different imported instances is not implemented yet".into(),
            ));
        }
        let dst = cast_index_value_to_i64(&mut pos, dst);
        let src = cast_index_value_to_i64(&mut pos, src);
        let len = cast_index_value_to_i64(&mut pos, len);
        pos.ins()
            .call(callee, &[dst_vmctx, dst_table, src_table, dst, src, len]);
        Ok(())
    }

    pub fn translate_transaction_ttable_init(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        seg_index: TElemIndex,
        table_index: TTableIndex,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.ensure_transaction_table(table_index)?;
        self.ensure_transaction_table_funcref(table_index)?;
        let passive = self.translation.passive_telem_map[seg_index]
            .map(|index| index.as_u32())
            .unwrap_or(u32::MAX);
        let logical = seg_index.as_u32();
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_ttable_init(),
        );
        let mut pos = builder.cursor();
        let (vmctx, table) = self.ttable_vmctx_and_defined_index(&mut pos, table_index);
        let elem = pos.ins().iconst(I32, i64::from(passive));
        let elem_index = pos.ins().iconst(I32, i64::from(logical));
        let dst = cast_index_value_to_i64(&mut pos, dst);
        let src = cast_index_value_to_i64(&mut pos, src);
        let len = cast_index_value_to_i64(&mut pos, len);
        pos.ins()
            .call(callee, &[vmctx, table, elem, elem_index, dst, src, len]);
        Ok(())
    }

    fn translate_transaction_ttable_read_range(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        start: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.translate_transaction_ttable_range(
            builder,
            BuiltinFunctionIndex::transaction_ttable_read_range(),
            table_index,
            start,
            len,
        )
    }

    fn translate_transaction_ttable_write_range(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        table_index: TTableIndex,
        start: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        self.translate_transaction_ttable_range(
            builder,
            BuiltinFunctionIndex::transaction_ttable_write_range(),
            table_index,
            start,
            len,
        )
    }

    fn translate_transaction_ttable_range(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        builtin: BuiltinFunctionIndex,
        table_index: TTableIndex,
        start: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let callee = self.builtin_functions.load_builtin(builder.func, builtin);
        let mut pos = builder.cursor();
        let (table_vmctx, defined_table_index) =
            self.ttable_vmctx_and_defined_index(&mut pos, table_index);
        let start = cast_index_value_to_i64(&mut pos, start);
        let len = cast_index_value_to_i64(&mut pos, len);
        pos.ins()
            .call(callee, &[table_vmctx, defined_table_index, start, len]);
        Ok(())
    }

    fn ensure_transaction_memory(&self, memory: TMemoryIndex) -> WasmResult<()> {
        if self.module.tmemories.is_valid(memory) {
            return Ok(());
        }
        Err(wasmtime_environ::WasmError::InvalidWebAssembly {
            message: "transactional memory operator requires tmemory".into(),
            offset: self.func_body_offset,
        })
    }

    fn ensure_transaction_global(&self, global: TGlobalIndex) -> WasmResult<()> {
        if self.module.tglobals.is_valid(global) {
            return Ok(());
        }
        Err(wasmtime_environ::WasmError::InvalidWebAssembly {
            message: "transactional global operator requires tglobal".into(),
            offset: self.func_body_offset,
        })
    }

    fn ensure_transaction_table(&self, table: TTableIndex) -> WasmResult<()> {
        if self.module.ttables.is_valid(table) {
            return Ok(());
        }
        Err(wasmtime_environ::WasmError::InvalidWebAssembly {
            message: "transactional table operator requires ttable".into(),
            offset: self.func_body_offset,
        })
    }

    fn ensure_transaction_table_funcref(&self, table: TTableIndex) -> WasmResult<()> {
        if matches!(
            self.module.ttables[table].ref_type.heap_type.top(),
            WasmHeapTopType::Func
        ) {
            return Ok(());
        }
        Err(wasmtime_environ::WasmError::Unsupported(
            "transactional table type is not implemented yet".into(),
        ))
    }

    fn translate_transaction_lifecycle_builtin(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        builtin: BuiltinFunctionIndex,
    ) -> WasmResult<()> {
        let callee = self.builtin_functions.load_builtin(builder.func, builtin);
        let vmctx = self.vmctx_val(&mut builder.cursor());
        builder.ins().call(callee, &[vmctx]);
        Ok(())
    }

    /// Loads the size, in bytes, of the memory `index` specified.
    ///
    /// Returns the `ir::Value`, typed as a pointer-width integer, that is the
    /// size in bytes.
    fn memory_size_in_bytes(&mut self, pos: &mut FuncCursor<'_>, index: MemoryIndex) -> ir::Value {
        let vmctx = self.vmctx_val(pos);
        let is_shared = self.module.memories[index].shared;
        if let Some(def_index) = self.module.defined_memory_index(index) {
            if is_shared {
                let mem_ptr = self
                    .alias_regions
                    .vmctx()
                    .memories(def_index)
                    .load(pos, vmctx);
                self.alias_regions
                    .vm_memory_definition()
                    .current_length()
                    .load_atomic(pos, mem_ptr)
            } else {
                // A defined, owned memory's `VMMemoryDefinition` is inlined into
                // the `vmctx` at an absolute offset.
                let owned_index = self.module.owned_memory_index(def_index);
                let vmctx_off = self.offsets.owned_memories().at(owned_index);
                self.alias_regions
                    .vm_memory_definition()
                    .current_length()
                    .relative_to(vmctx_off)
                    .load(pos, vmctx)
            }
        } else {
            let import_off = self.offsets.imported_memories().at(index);
            let mem_ptr = self
                .alias_regions
                .vm_memory_import()
                .from()
                .relative_to(import_off)
                .load(pos, vmctx);
            if is_shared {
                self.alias_regions
                    .vm_memory_definition()
                    .current_length()
                    .load_atomic(pos, mem_ptr)
            } else {
                self.alias_regions
                    .vm_memory_definition()
                    .current_length()
                    .load(pos, mem_ptr)
            }
        }
    }

    pub fn translate_memory_size(
        &mut self,
        mut pos: FuncCursor<'_>,
        index: MemoryIndex,
    ) -> WasmResult<ir::Value> {
        let current_length_in_bytes = self.memory_size_in_bytes(&mut pos, index);

        let page_size_log2 = i64::from(self.module.memories[index].page_size_log2);
        let current_length_in_pages = pos
            .ins()
            .ushr_imm_u(current_length_in_bytes, page_size_log2);
        let single_byte_pages = match page_size_log2 {
            16 => false,
            0 => true,
            _ => unreachable!("only page sizes 2**0 and 2**16 are currently valid"),
        };
        Ok(self.convert_pointer_to_index_type(
            pos,
            current_length_in_pages,
            self.memory(index).idx_type,
            single_byte_pages,
        ))
    }

    pub fn translate_memory_copy(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        src_index: MemoryIndex,
        dst_index: MemoryIndex,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let cost = self.tunables.operator_cost.variable().memory_copy_per_byte;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_copy(builder, dst_index, src_index, dst, src, len)?;
        self.post_translate_bulk_op(builder, fuel)
    }

    /// Perform a raw bulk-memory-like libcall.
    ///
    /// The main purpose of this helper is to handle situations when fuel and
    /// epochs are enabled to break up the copy into a loop of chunks with
    /// preemption checks between them.
    fn raw_bulk_memory_operation(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        op: BulkOp,
    ) -> WasmResult<()> {
        // Fast path: a copy whose byte length is a small compile-time constant is
        // expanded inline (see `emit_inline_memcpy`), skipping the libcall's fixed
        // per-call cost (a wasm/host transition and an indirect call) that
        // dominates tiny copies. Larger or dynamic copies, and all fills, use the
        // libcall below, whose `memmove` amortizes that cost.
        //
        // The bound is empirical: measured on aarch64, inline is ~1.7-2.7x faster
        // than the libcall through 128 bytes and ties by 256 (cost grows with the
        // length, since every chunk is loaded before any is stored).
        const INLINE_COPY_MAX_BYTES: u64 = 128;
        if let BulkOp::MemoryCopy {
            dst,
            src,
            const_len: Some(bytes),
            src_entity,
            dst_entity,
            ..
        } = op
        {
            if bytes <= INLINE_COPY_MAX_BYTES {
                let src_region = self.bulk_copy_alias_region(builder.func, src_entity);
                let dst_region = self.bulk_copy_alias_region(builder.func, dst_entity);
                self.emit_inline_memcpy(builder, dst, src, bytes, src_region, dst_region);
                return Ok(());
            }
        }

        let mut pos = builder.cursor();
        let vmctx = self.vmctx_val(&mut pos);

        // Performs a raw call to the actual libcall, as dictated by the
        // provided `op`.
        match op {
            BulkOp::MemoryCopy { dst, src, len, .. } => {
                let memory_copy = self.builtin_functions.memory_copy(&mut builder.func);
                builder.ins().call(memory_copy, &[vmctx, dst, src, len]);
            }
            BulkOp::MemoryFill { dst, val, len } => {
                let memory_fill = self.builtin_functions.memory_fill(&mut builder.func);
                builder.ins().call(memory_fill, &[vmctx, dst, val, len]);
            }
        }
        Ok(())
    }

    /// Emits a generic "fill" of `entity` from `dst` for `len` elements,
    /// setting everything to `val`.
    ///
    /// This encompasses the implementation of `memory.fill` and `table.fill`
    /// for example, as well as various GC array initialization patterns. The
    /// `dst` and `len` values must be typed appropriately for `entity`. This
    /// will perform a bounds-check before actually executing the operation and
    /// then afterwards will perform the operation.
    ///
    /// Callers must invoke `pre_translate_bulk_op` before calling this method
    /// to properly account for fuel/epoch checks for this bulk operation.
    fn translate_entity_fill(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        entity: impl Into<CheckedEntity>,
        dst: ir::Value,
        val: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let entity = entity.into();
        let idx_type = entity.index_type(self);

        // Bounds check `dst+len` and convert it to a raw heap address.
        let raw_dst_addr = self.translate_entity_bounds_check(builder, entity, dst, len)?;

        // Fit the `len` value to `pointer_type`. Note that at this point it's
        // guaranteed inbounds so there's no loss in precision.
        let len_ptr =
            self.unchecked_cast_wasm_addr_to_native_addr(&mut builder.cursor(), len, idx_type);

        match entity {
            CheckedEntity::Memory(_) => self.raw_bulk_memory_operation(
                builder,
                BulkOp::MemoryFill {
                    dst: raw_dst_addr,
                    val,
                    len: len_ptr,
                },
            ),
            CheckedEntity::Table { .. } | CheckedEntity::Array { .. } => {
                self.emit_raw_array_or_table_fill(builder, entity, raw_dst_addr, val, len_ptr)
            }
            // Not allowed to be written to in wasm.
            CheckedEntity::Data { .. } | CheckedEntity::Elem(_) | CheckedEntity::RuntimeData(_) => {
                unreachable!()
            }
        }
    }

    /// Performs a manual element-by-element fill of `entity`, starting at
    /// `dst_elem_addr`, of `copy_len` elements of the specified `value`.
    ///
    /// This is the implementation of `table.fill` and `array.fill` and other
    /// such array initializations for example. Everything must have already
    /// been bounds-checked prior to calling this method.
    ///
    /// The `dst_elem_addr` and `copy_len` values must have type
    /// `self.pointer_type()`. The `value` argument must have a type appropriate
    /// to store in the entity.
    ///
    /// The translation of the actual write is performed by `emit_elem_write`,
    /// which receives ambient state, then the address to write to, then `value`
    /// again to write.
    fn emit_raw_array_or_table_fill(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        entity: CheckedEntity,
        dst_elem_addr: ir::Value,
        value: ir::Value,
        copy_len: ir::Value,
    ) -> WasmResult<()> {
        let pointer_ty = self.pointer_type();

        assert_eq!(builder.func.dfg.value_type(dst_elem_addr), pointer_ty);
        assert_eq!(builder.func.dfg.value_type(copy_len), pointer_ty);
        let elem_ty = entity.storage_type(self);
        let elem_size = entity.element_size(self, builder.func)?;
        let copy_byte_len = builder.ins().imul_imm_s(copy_len, i64::from(elem_size));
        if let CheckedEntity::Array { .. } = entity {
            self.emit_defensive_array_bounds_check(builder, dst_elem_addr, copy_byte_len)?;
        }

        // If this is a byte array then specialize its fill to use the same
        // libcall as `memory.fill`. This gets us to `memset` on the host which
        // for larger arrays can be a big boost due to the vectorized
        // implementation.
        if entity.allows_memset(self)
            && let Some(value) = self.fill_value_as_memset(builder, elem_ty, value)
        {
            return self.raw_bulk_memory_operation(
                builder,
                BulkOp::MemoryFill {
                    dst: dst_elem_addr,
                    val: value,
                    len: copy_byte_len,
                },
            );
        }

        // Funcref values are intern'd when stored on the GC heap, and the
        // interning can be an expensive operation. Do it once up-front instead
        // of each iteration in this case.
        let (is_pre_interned_funcref, value) = match (entity, elem_ty) {
            (CheckedEntity::Array { .. }, WasmStorageType::Val(WasmValType::Ref(r)))
                if r.heap_type.top() == WasmHeapTopType::Func =>
            {
                (true, gc::intern_func_ref(self, builder, r, value)?)
            }
            _ => (false, value),
        };

        // Loop to fill the elements, emitting the equivalent of the following
        // pseudo-CLIF:
        //
        // current_block:
        //     ...
        //     end_addr = iadd dst_elem_addr, copy_byte_len
        //     empty = icmp_imm eq copy_len, 0
        //     brif empty, continue_block, loop_block(dst_elem_addr)
        //
        // loop_block(elem_addr):
        //     .. write `value` to `elem_addr`
        //     next_elem_addr = iadd elem_addr, elem_size
        //     done = icmp eq next_elem_addr, end_addr
        //     brif done, continue_block, loop_block(next_elem_addr)
        //
        // continue_block:
        //     ...

        let current_block = builder.current_block().unwrap();
        let loop_block = builder.create_block();
        let continue_block = builder.create_block();

        builder.ensure_inserted_block();
        builder.insert_block_after(loop_block, current_block);
        builder.insert_block_after(continue_block, loop_block);

        // Current block: test to see if this is actually an empty copy. If it
        // is then skip over the entire loop, otherwise enter the loop and
        // perform the first ieration.
        let end_addr = builder.ins().iadd(dst_elem_addr, copy_byte_len);
        let empty = builder.ins().icmp_imm_s(IntCC::Equal, copy_len, 0);
        builder.ins().brif(
            empty,
            continue_block,
            &[],
            loop_block,
            &[dst_elem_addr.into()],
        );

        // Loop block: write a single element, increment our destination pointer
        // by the element size, then see if we turn again or exit.
        builder.switch_to_block(loop_block);
        let elem_addr = builder.append_block_param(loop_block, pointer_ty);
        match entity {
            CheckedEntity::Table { table, initialized } => {
                assert!(!is_pre_interned_funcref);
                let region = self.table_alias_region(builder.func, table);
                self.emit_table_set(
                    builder,
                    table,
                    elem_addr,
                    ir::MemFlagsData::trusted().with_alias_region(Some(region)),
                    value,
                    initialized,
                )?
            }
            CheckedEntity::Array { initialized, .. } => {
                if is_pre_interned_funcref {
                    let region = self.alias_regions.gc_heap_region(builder.func);
                    builder.ins().store(
                        ir::MemFlagsData::trusted()
                            .with_endianness(Endianness::Little)
                            .with_alias_region(Some(region)),
                        value,
                        elem_addr,
                        0,
                    );
                } else if initialized {
                    gc::write_field_at_addr(self, builder, elem_ty, elem_addr, value)?
                } else {
                    gc::init_field_at_addr(self, builder, elem_ty, elem_addr, value)?
                }
            }
            _ => unreachable!(),
        }
        let next_elem_addr = builder.ins().iadd_imm_s(elem_addr, i64::from(elem_size));
        let done = builder.ins().icmp(IntCC::Equal, next_elem_addr, end_addr);
        builder.ins().brif(
            done,
            continue_block,
            &[],
            loop_block,
            &[next_elem_addr.into()],
        );

        // Continue...
        builder.switch_to_block(continue_block);
        builder.seal_block(loop_block);
        builder.seal_block(continue_block);
        Ok(())
    }

    /// Tests to see whether `value`, stored as `ty`, can be extracted to a single
    /// byte which can be passed to `memset`, or the host's `memory.fill`, to
    /// satisfy this array initialization request.
    fn fill_value_as_memset(
        &self,
        builder: &mut FunctionBuilder<'_>,
        ty: WasmStorageType,
        value: ir::Value,
    ) -> Option<ir::Value> {
        // If the storage type is `i8`, then no matter the value we can always use
        // `memset` regardless of the upper bits.
        let value_ty = builder.func.dfg.value_type(value);
        if let WasmStorageType::I8 = ty {
            assert_eq!(value_ty, ir::types::I32);
            return Some(value);
        }

        // Otherwise check to see if `value` is a constant whose value we can
        // inspect here.
        let inst = builder.func.dfg.value_def(value).inst()?;
        let bits = match builder.func.dfg.insts[inst] {
            ir::InstructionData::UnaryImm {
                opcode: ir::Opcode::Iconst,
                imm,
            } => imm.bits(),
            ir::InstructionData::UnaryIeee32 {
                opcode: ir::Opcode::F32const,
                imm,
            } => i64::from(imm.bits()),
            ir::InstructionData::UnaryIeee64 {
                opcode: ir::Opcode::F64const,
                imm,
            } => imm.bits().cast_signed(),

            // For other initialization we don't know what the value is, so we
            // can't check if a byte-set is valid, so bail out which will fall back
            // to an element-by-element loop.
            _ => return None,
        };

        let width = match ty {
            // Handled above
            WasmStorageType::I8 => unreachable!(),
            // These are initialized with CLIF-level `i32` values, but we only want
            // to check the lower 2 bytes.
            WasmStorageType::I16 => 2,
            // For everything else the natural CLIF value is what's written so
            // that's the byte width to check.
            WasmStorageType::Val(_) => value_ty.bytes() as usize,
        };
        let bytes = bits.to_le_bytes();
        if bytes[1..width].iter().any(|b| *b != bytes[0]) {
            return None;
        }
        Some(builder.ins().iconst(ir::types::I32, bits & 0xff))
    }

    pub fn translate_memory_fill(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory_index: MemoryIndex,
        dst: ir::Value,
        val: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let cost = self.tunables.operator_cost.variable().memory_fill_per_byte;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_fill(builder, memory_index, dst, val, len)?;
        self.post_translate_bulk_op(builder, fuel)
    }

    pub fn translate_memory_init(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory_index: MemoryIndex,
        seg_index: u32,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let seg_index = DataIndex::from_u32(seg_index);
        let cost = self.tunables.operator_cost.variable().memory_init_per_byte;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_copy(
            builder,
            memory_index,
            CheckedEntity::Data {
                segment: seg_index,
                element_size: 1,
            },
            dst,
            src,
            len,
        )?;
        self.post_translate_bulk_op(builder, fuel)
    }

    pub fn translate_data_drop(&mut self, mut pos: FuncCursor, seg_index: u32) -> WasmResult<()> {
        let seg_index = DataIndex::from_u32(seg_index);

        // Lookup the passive data segment corresponding to this data segment.
        // If this is an active data segment then it already has length 0 so
        // there's nothing to do.
        let runtime_index = match self.translation.runtime_data_map[seg_index] {
            Some(idx) => idx,
            None => return Ok(()),
        };

        // For passive data segments to implement `data.drop` it's a store of
        // the value 0 to the `VMContext`'s slot for this passive data segment.
        let vmctx = self.vmctx_val(&mut pos);
        let new_length = pos.ins().iconst(I32, 0);
        self.alias_regions
            .vmctx()
            .runtime_data_lengths(runtime_index)
            .store(&mut pos, vmctx, new_length);

        Ok(())
    }

    pub fn translate_table_size(&mut self, pos: FuncCursor, table_index: TableIndex) -> ir::Value {
        let table_data = self.get_or_create_table(pos.func, table_index);
        let index_type = index_type_to_ir_type(self.table(table_index).idx_type);
        table_data.bound.bound(pos, index_type)
    }

    /// Copies elements from `src_entity` to `dst_entity`.
    ///
    /// This will perform bounds checks for both entities and raise traps if
    /// anything is out of bounds. Afterwards the actual copy is performed. The
    /// `dst` and `src` parameters are starting offsets, and `len` is the length
    /// of the copy. Both `dst` and `src` have types appropriate to index their
    /// respective entities, and `len` has a type that's the smaller of the two
    /// index types.
    ///
    /// Callers must invoke `pre_translate_bulk_op` before calling this method
    /// to properly account for fuel/epoch checks for this bulk operation.
    fn translate_entity_copy(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        dst_entity: impl Into<CheckedEntity>,
        src_entity: impl Into<CheckedEntity>,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let dst_entity = dst_entity.into();
        let src_entity = src_entity.into();
        let dst_idx_ty = dst_entity.index_type(self);
        let src_idx_ty = src_entity.index_type(self);

        // The length is 32-bit if either is 32-bit, but if they're both 64-bit
        // then it's 64-bit.
        let len_idx_ty = match (src_idx_ty, dst_idx_ty) {
            (IndexType::I32, _) | (_, IndexType::I32) => IndexType::I32,
            (IndexType::I64, IndexType::I64) => IndexType::I64,
        };
        let src_len = if src_idx_ty == len_idx_ty {
            len
        } else {
            assert_eq!(src_idx_ty, IndexType::I64);
            builder.ins().uextend(I64, len)
        };
        let dst_len = if dst_idx_ty == len_idx_ty {
            len
        } else {
            assert_eq!(dst_idx_ty, IndexType::I64);
            builder.ins().uextend(I64, len)
        };

        // Perform a bounds check for the src/dst entities and compute the raw
        // heap addresses at the same time.
        let dst_raw_addr = self.translate_entity_bounds_check(builder, dst_entity, dst, dst_len)?;
        let src_raw_addr = self.translate_entity_bounds_check(builder, src_entity, src, src_len)?;

        // Fit the `len` value to `pointer_type`. Note that at this point it's
        // guaranteed inbounds so there's no loss in precision.
        let len_ptr =
            self.unchecked_cast_wasm_addr_to_native_addr(&mut builder.cursor(), len, len_idx_ty);

        // A constant wasm length lets a small copy be expanded inline. Capture it
        // straight from wasm here (a count of entity elements; for memories an
        // element is a byte) so the fast path only has to recognize an `iconst`,
        // not the casts and `* element_size` multiply applied further down.
        let const_count = Self::value_as_const_int(builder, len);

        match dst_entity {
            // Memories are always a `memcpy`.
            CheckedEntity::Memory(_) => {
                assert!(matches!(
                    src_entity,
                    CheckedEntity::Memory(_)
                        | CheckedEntity::Data { .. }
                        | CheckedEntity::RuntimeData(_)
                ));
                // A memory's elements are bytes, so the element count is already
                // the byte length.
                self.raw_bulk_memory_operation(
                    builder,
                    BulkOp::MemoryCopy {
                        dst: dst_raw_addr,
                        src: src_raw_addr,
                        len: len_ptr,
                        const_len: const_count,
                        src_entity,
                        dst_entity,
                    },
                )
            }

            // Tables/arrays are sometimes a memcpy, sometimes a per-element
            // loop. Delegate further to figure that out.
            CheckedEntity::Table { .. } | CheckedEntity::Array { .. } => self
                .emit_raw_array_or_table_copy(
                    builder,
                    dst_entity,
                    src_entity,
                    dst_raw_addr,
                    src_raw_addr,
                    len_ptr,
                    src,
                    const_count,
                ),

            // Cannot copy into a data or element segment in wasm.
            CheckedEntity::Data { .. } | CheckedEntity::Elem(_) | CheckedEntity::RuntimeData(_) => {
                unreachable!()
            }
        }
    }

    /// Performs a bounds check and raises a trap if `idx+len` is out-of-bounds
    /// for `len`.
    ///
    /// Returns the raw host-native address of `idx+len`.
    fn translate_entity_bounds_check(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        entity: impl Into<CheckedEntity>,
        idx: ir::Value,
        len: ir::Value,
    ) -> WasmResult<ir::Value> {
        let entity = entity.into();
        let pointer_type = self.pointer_type();
        let idx_type = entity.index_type(self);
        let idx_clif_type = index_type_to_ir_type(idx_type);
        assert_eq!(builder.func.dfg.value_type(idx), idx_clif_type);
        assert_eq!(builder.func.dfg.value_type(len), idx_clif_type);

        // Load the entity size, as `pointer_type`.
        let entity_size = match entity {
            CheckedEntity::Memory(i) => self.memory_size_in_bytes(&mut builder.cursor(), i),
            CheckedEntity::Table { table, .. } => {
                let size = self.translate_table_size(builder.cursor(), table);
                self.unchecked_cast_wasm_addr_to_native_addr(&mut builder.cursor(), size, idx_type)
            }
            CheckedEntity::Data { segment, .. } => match self.translation.runtime_data_map[segment]
            {
                Some(i) => self.load_runtime_data_length_as_pointer(builder, i),
                None => builder.ins().iconst(pointer_type, 0),
            },
            CheckedEntity::RuntimeData(i) => self.load_runtime_data_length_as_pointer(builder, i),
            CheckedEntity::Elem(i) => match self.translation.passive_elem_map[i] {
                Some(passive_index) => {
                    let vmctx = self.vmctx_val(&mut builder.cursor());
                    let libcall = self
                        .builtin_functions
                        .passive_elem_segment_len(&mut builder.func);
                    let idx = builder.ins().iconst(I32, i64::from(passive_index.as_u32()));
                    let call = builder.ins().call(libcall, &[vmctx, idx]);
                    builder.func.dfg.first_result(call)
                }
                None => builder.ins().iconst(pointer_type, 0),
            },
            CheckedEntity::Array { array, .. } => {
                let len = self.translate_array_len(builder, array)?;
                self.unchecked_cast_wasm_addr_to_native_addr(&mut builder.cursor(), len, idx_type)
            }
        };
        assert_eq!(builder.func.dfg.value_type(entity_size), pointer_type);

        let trap_code = entity.oob_trap_code();

        // Compute the end index of this operation, casted to the `I64` type.
        //
        // Note that addition can't overflow after extending 32-bits to
        // 64-bits, so no need to check for overflow in the 32-bit index case.
        //
        // Also note that data segments are a little special here where their
        // `idx` offset is in bytes, but the `len` length of the copy is in
        // units of elements. Handle that here by factoring a size into the
        // length.
        let len_factor = match entity {
            CheckedEntity::Data { element_size, .. } => element_size,
            _ => 1,
        };
        let end64 = match idx_type {
            IndexType::I32 => {
                let idx64 = builder.ins().uextend(I64, idx);
                let len64 = builder.ins().uextend(I64, len);
                let len64 = builder.ins().imul_imm_s(len64, i64::from(len_factor));
                builder.ins().iadd(idx64, len64)
            }
            IndexType::I64 => {
                assert_eq!(len_factor, 1); // not possible at this time
                self.uadd_overflow_trap(builder, idx, len, trap_code)
            }
        };

        // Cast the host-pointer width to a 64-bit bit width.
        let entity_size64 = match pointer_type {
            I32 => builder.ins().uextend(I64, entity_size),
            I64 => entity_size,
            _ => unreachable!(),
        };

        // This is the actual bounds check that verifies that this operation is
        // in-bounds. Once control flow gets past here we know that nothing can
        // overflow and everything is in-bounds.
        let inbounds = builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, end64, entity_size64);
        self.trapnz(builder, inbounds, trap_code);

        // Compute the actual raw heap address to return
        let base = match entity {
            CheckedEntity::Memory(i) => {
                let heap = self.get_or_create_heap(builder.func, i);
                // Obtain the vmctx value before borrowing `self.heaps()`.
                let vmctx = self.vmctx_val(&mut builder.cursor());
                let heap = &self.heaps()[heap];
                heap.base.emit(&mut builder.cursor(), vmctx)
            }
            CheckedEntity::Table { table, .. } => {
                let table = self.get_or_create_table(builder.func, table);
                let vmctx = self.vmctx_val(&mut builder.cursor());
                table.base.emit(&mut builder.cursor(), vmctx)
            }
            CheckedEntity::Data { segment, .. } => match self.translation.runtime_data_map[segment]
            {
                Some(runtime_index) => self.load_runtime_data_base(builder, runtime_index),
                // Any address should do for an active data segment, but pick
                // something non-null for now. Note that the length of an active
                // data segment is always 0, so we know that the memcpy, if any,
                // will be 0 elements, so the actual value here doesn't matter.
                None => builder.ins().iconst(pointer_type, 1),
            },
            CheckedEntity::RuntimeData(i) => self.load_runtime_data_base(builder, i),
            // Element segments are quite similar to data segments just above.
            CheckedEntity::Elem(i) => match self.translation.passive_elem_map[i] {
                Some(passive_index) => {
                    let vmctx = self.vmctx_val(&mut builder.cursor());
                    let libcall = self
                        .builtin_functions
                        .passive_elem_segment_base(builder.func);
                    let idx = builder.ins().iconst(I32, i64::from(passive_index.as_u32()));
                    let call = builder.ins().call(libcall, &[vmctx, idx]);
                    builder.func.dfg.first_result(call)
                }

                // Same as active data segments above.
                None => builder.ins().iconst(pointer_type, 1),
            },
            CheckedEntity::Array { array, ty, .. } => {
                let base = self.get_gc_heap_base(builder)?;
                let array = self.unchecked_cast_wasm_addr_to_native_addr(
                    &mut builder.cursor(),
                    array,
                    IndexType::I32,
                );
                let array_base = builder.ins().iadd(base, array);
                let layout = self.array_layout(ty)?;
                builder
                    .ins()
                    .iadd_imm_s(array_base, i64::from(layout.base_size))
            }
        };
        assert_eq!(builder.func.dfg.value_type(base), pointer_type);
        let idx =
            self.unchecked_cast_wasm_addr_to_native_addr(&mut builder.cursor(), idx, idx_type);
        assert_eq!(builder.func.dfg.value_type(idx), pointer_type);

        // Like above data segments are a bit special here -- despite possibly
        // having a >1 element size the `idx` offset is always a byte offset.
        let byte_offset = match entity {
            CheckedEntity::Data { .. } => idx,
            _ => {
                let elem_size = entity.element_size(self, builder.func)?;
                builder.ins().imul_imm_s(idx, i64::from(elem_size))
            }
        };
        Ok(builder.ins().iadd(base, byte_offset))
    }

    fn load_runtime_data_length(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        runtime_index: RuntimeDataIndex,
    ) -> ir::Value {
        let vmctx = self.vmctx_val(&mut builder.cursor());
        self.alias_regions
            .vmctx()
            .runtime_data_lengths(runtime_index)
            .load(&mut builder.cursor(), vmctx)
    }

    fn load_runtime_data_length_as_pointer(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        runtime_index: RuntimeDataIndex,
    ) -> ir::Value {
        let length = self.load_runtime_data_length(builder, runtime_index);
        self.unchecked_cast_wasm_addr_to_native_addr(&mut builder.cursor(), length, IndexType::I32)
    }

    fn load_runtime_data_base(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        runtime_index: RuntimeDataIndex,
    ) -> ir::Value {
        let vmctx = self.vmctx_val(&mut builder.cursor());
        self.alias_regions
            .vmctx()
            .runtime_data_bases(runtime_index)
            .load(&mut builder.cursor(), vmctx)
    }

    pub fn translate_table_copy(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        dst_table_index: TableIndex,
        src_table_index: TableIndex,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .table_copy_per_element;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_copy(
            builder,
            CheckedEntity::Table {
                table: dst_table_index,
                initialized: true,
            },
            CheckedEntity::Table {
                table: src_table_index,
                initialized: true,
            },
            dst,
            src,
            len,
        )?;
        self.post_translate_bulk_op(builder, fuel)
    }

    /// Emits a copy between two WebAssembly table or array entities.
    ///
    /// This will copy from `src_entity` to `dst_entity` and this assumes that
    /// all bounds checks have already passed. Items will be loaded from
    /// `src_elem_addr` and stored to `dst_elem_addr`. The `elem_ty` is the type
    /// being transferred, `one_elem_size` is the byte size of each element,
    /// `copy_len` is the number of elements being copied, and `src_index` is
    /// the first index within `src_entity` being loaded. `const_count` is that
    /// same element count when it is a wasm constant, used to expand small copies
    /// inline.
    ///
    /// All values here have type `self.pointer_type()`, except `src_index`
    /// which is typed appropriately to index `src_entity`.
    ///
    /// The main purpose of this function is to deduce if `memcpy` can be used,
    /// and otherwise this will emit an inline copy loop.
    fn emit_raw_array_or_table_copy(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        dst_entity: CheckedEntity,
        src_entity: CheckedEntity,
        dst_elem_addr: ir::Value,
        src_elem_addr: ir::Value,
        copy_len: ir::Value,
        src_index: ir::Value,
        const_count: Option<u64>,
    ) -> WasmResult<()> {
        let pointer_type = self.pointer_type();
        assert_eq!(builder.func.dfg.value_type(dst_elem_addr), pointer_type);
        assert_eq!(builder.func.dfg.value_type(src_elem_addr), pointer_type);
        assert_eq!(builder.func.dfg.value_type(copy_len), pointer_type);
        assert_eq!(
            builder.func.dfg.value_type(src_index),
            index_type_to_ir_type(src_entity.index_type(self))
        );

        let type_forbids_memcpy = match dst_entity.storage_type(self) {
            // Scalar types can always use a memcpy.
            WasmStorageType::I8
            | WasmStorageType::I16
            | WasmStorageType::Val(
                WasmValType::I32
                | WasmValType::I64
                | WasmValType::F32
                | WasmValType::F64
                | WasmValType::V128,
            ) => false,

            WasmStorageType::Val(WasmValType::Ref(ty)) => match ty.heap_type.top() {
                // These types are represented the same in all locations (e.g.
                // tables and the GC heap), so check to see if it's a `VMGcRef`
                // type. If it is then barriers might be needed, meaning memcpy
                // can't be used.
                //
                // FIXME: should add a method to `GcCompiler` to detect when the
                // compiler doesn't actually need barriers, in which case memcpy
                // is fine.
                WasmHeapTopType::Extern
                | WasmHeapTopType::Any
                | WasmHeapTopType::Exn
                | WasmHeapTopType::Cont => ty.heap_type.is_vmgcref_type_and_not_i31(),

                // `funcref` is stored differently in tables and the GC heap, so
                // futher inspection is necessary of where the copy is
                // happening.
                WasmHeapTopType::Func => match src_entity {
                    // Tables of funcrefs might be lazily initialized which
                    // would mean that memcpy isn't suitable. If lazy init is
                    // disabled though then funcrefs are just pointers so a
                    // memcpy can be used.
                    CheckedEntity::Table { .. } => self.tunables.table_lazy_init,
                    // The GC heap has integers representing funcrefs, so memcpy
                    // is fine.
                    CheckedEntity::Array { .. } => false,
                    // These are stored as `ValRaw`, not native types, so memcpy
                    // can't work.
                    CheckedEntity::Elem(_) => true,
                    // Not possible
                    CheckedEntity::Memory(_)
                    | CheckedEntity::Data { .. }
                    | CheckedEntity::RuntimeData(_) => unreachable!(),
                },
            },
        };

        let dst_element_size = dst_entity.element_size(self, builder.func)?;
        let src_element_size = src_entity.element_size(self, builder.func)?;
        let dst_copy_byte_len = builder
            .ins()
            .imul_imm_s(copy_len, i64::from(dst_element_size));
        let src_copy_byte_len = builder
            .ins()
            .imul_imm_s(copy_len, i64::from(src_element_size));
        if let CheckedEntity::Array { .. } = dst_entity {
            self.emit_defensive_array_bounds_check(builder, dst_elem_addr, dst_copy_byte_len)?;
        }
        if let CheckedEntity::Array { .. } = src_entity {
            self.emit_defensive_array_bounds_check(builder, src_elem_addr, src_copy_byte_len)?;
        }

        // For memcpy, that's easy, just call the intrinsic with the right
        // parameters (or expand it inline; see `raw_bulk_memory_operation`).
        if !type_forbids_memcpy && dst_element_size == src_element_size {
            let const_len = const_count.and_then(|c| c.checked_mul(u64::from(dst_element_size)));
            return self.raw_bulk_memory_operation(
                builder,
                BulkOp::MemoryCopy {
                    dst: dst_elem_addr,
                    src: src_elem_addr,
                    len: dst_copy_byte_len,
                    const_len,
                    src_entity,
                    dst_entity,
                },
            );
        }

        // For other copies, this is a per-element loop. Use the helper to
        // setup the general structure, and then the per-element closures is
        // used to dispatch `other` further.
        self.translate_per_element_copy(
            builder,
            dst_entity,
            src_entity,
            dst_elem_addr,
            src_elem_addr,
            copy_len,
            src_index,
            &|this, builder, dst, src, src_index| {
                let write_ty = dst_entity.storage_type(this);
                let val = match src_entity {
                    // FIXME: ideally this wouldn't redo the bounds check but
                    // it's easier right now to share the internals of
                    // `translate_table_get` which are a bit tricky with
                    // funcrefs.
                    CheckedEntity::Table { table, initialized } => {
                        assert!(initialized);
                        this.translate_table_get(builder, table, src_index)?
                    }
                    CheckedEntity::Array { initialized, .. } => {
                        assert!(initialized);
                        let read_ty = src_entity.storage_type(this);
                        gc::read_field_at_addr(this, builder, read_ty, src, None)?
                    }
                    CheckedEntity::Elem(_) => {
                        let WasmStorageType::Val(WasmValType::Ref(ty)) = write_ty else {
                            unreachable!();
                        };
                        let flags = this.element_segment_memflags(builder.func);

                        if ty.is_transactional_ref() && ty.heap_type.top() == WasmHeapTopType::Any {
                            // Passive elements are ValRaw slots (16-byte stride),
                            // with a selected-width little-endian reference word.
                            let value =
                                builder
                                    .ins()
                                    .load(this.wasm_reference_type(ty).0, flags, src, 0);
                            this.transaction_produced_value(builder, value, WasmValType::Ref(ty))
                        } else {
                            match ty.heap_type.top() {
                                WasmHeapTopType::Func => {
                                    builder.ins().load(this.pointer_type(), flags, src, 0)
                                }
                                WasmHeapTopType::Extern
                                | WasmHeapTopType::Any
                                | WasmHeapTopType::Exn => gc::gc_compiler(this)?
                                    .translate_read_gc_reference(this, builder, ty, src, flags)?,
                                WasmHeapTopType::Cont => {
                                    return Err(wasmtime_environ::WasmError::Unsupported(
                                        "reading of `contref` element segments".to_string(),
                                    ));
                                }
                            }
                        }
                    }
                    CheckedEntity::Memory(_)
                    | CheckedEntity::Data { .. }
                    | CheckedEntity::RuntimeData(_) => unreachable!(),
                };
                match dst_entity {
                    CheckedEntity::Table { table, initialized } => {
                        let region = this.table_alias_region(builder.func, table);
                        this.emit_table_set(
                            builder,
                            table,
                            dst,
                            ir::MemFlagsData::trusted().with_alias_region(Some(region)),
                            val,
                            initialized,
                        )?;
                    }
                    CheckedEntity::Array { initialized, .. } => {
                        if initialized {
                            gc::write_field_at_addr(this, builder, write_ty, dst, val)?
                        } else {
                            gc::init_field_at_addr(this, builder, write_ty, dst, val)?
                        }
                    }
                    CheckedEntity::Memory(_)
                    | CheckedEntity::Data { .. }
                    | CheckedEntity::RuntimeData(_)
                    | CheckedEntity::Elem(_) => unreachable!(),
                }
                Ok(())
            },
        )?;

        Ok(())
    }

    /// If `value` is an `iconst`, return its immediate as a `u64`.
    ///
    /// This deliberately peeks at a single `iconst` and nothing else. Callers
    /// pass the length exactly as it appears in wasm, before the width casts and
    /// `* element_size` multiply that the byte-length computation wraps it in, so
    /// there is no need to (incorrectly) fold those type-changing ops here.
    fn value_as_const_int(builder: &FunctionBuilder<'_>, value: ir::Value) -> Option<u64> {
        let inst = builder.func.dfg.value_def(value).inst()?;
        match builder.func.dfg.insts[inst] {
            ir::InstructionData::UnaryImm {
                opcode: ir::Opcode::Iconst,
                imm,
            } => Some(imm.bits().cast_unsigned()),
            _ => None,
        }
    }

    /// Expand a copy of `bytes` (a small compile-time constant) into inline loads
    /// then stores, avoiding the `memory_copy` libcall.
    ///
    /// The copy is bitwise and element-type agnostic: the byte range is covered
    /// greedily with the widest convenient access (`i8x16` down to `i8`). Every
    /// chunk is loaded before any is stored, so overlapping ranges keep `memmove`
    /// semantics. The caller has already bounds-checked the range.
    fn emit_inline_memcpy(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        dst_addr: ir::Value,
        src_addr: ir::Value,
        bytes: u64,
        src_region: ir::AliasRegion,
        dst_region: ir::AliasRegion,
    ) {
        // `trusted()` (notrap + aligned) is sound: the range is already
        // bounds-checked, and each load feeds only its paired store, so the
        // backend selects unaligned moves regardless of the `aligned` flag.
        // Endianness is pinned to `Little` because Pulley's `v128` load/store
        // only encode the little-endian variant, and matching load/store
        // endianness preserves the destination bytes either way.
        //
        // The loads/stores carry the source/destination entity's alias region
        // so alias analysis keeps them in the same disjoint memory category as
        // the entity's other (region-tagged) accesses; otherwise a region-less
        // load here could be forwarded a stale value across an intervening
        // region-tagged store to the same address.
        let load_flags = ir::MemFlagsData::trusted()
            .with_endianness(Endianness::Little)
            .with_alias_region(Some(src_region));
        let store_flags = ir::MemFlagsData::trusted()
            .with_endianness(Endianness::Little)
            .with_alias_region(Some(dst_region));
        const WIDTHS: &[(u64, ir::Type)] = &[
            (16, ir::types::I8X16),
            (8, ir::types::I64),
            (4, ir::types::I32),
            (2, ir::types::I16),
            (1, ir::types::I8),
        ];
        // 12 covers the worst case under the 128-byte cap: n=127 decomposes into
        // 7×i8x16 + i64 + i32 + i16 + i8 = 11 chunks. Sized so both `SmallVec`s
        // stay inline.
        let mut chunks: SmallVec<[(i32, ir::Type); 12]> = smallvec![];
        let mut offset = 0u64;
        let mut remaining = bytes;
        for &(width, ty) in WIDTHS {
            while remaining >= width {
                chunks.push((i32::try_from(offset).unwrap(), ty));
                offset += width;
                remaining -= width;
            }
        }
        let vals: SmallVec<[ir::Value; 12]> = chunks
            .iter()
            .map(|&(off, ty)| builder.ins().load(ty, load_flags, src_addr, off))
            .collect();
        for (&(off, _), val) in chunks.iter().zip(vals) {
            builder.ins().store(store_flags, val, dst_addr, off);
        }
    }

    /// For bulk operations (copies, fills, etc) this is an extra check layered
    /// on the spec-defined bounds check that the address is in-bounds.
    ///
    /// This is intended to catch heap corruption where the length of the array
    /// is corrupted, for example. The `base` being accessed, plus the
    /// `byte_len` being accessed, must unconditionally be within the bounds of
    /// the GC heap or else the previous bounds check passing and this failing
    /// indicates GC heap corruption.
    ///
    /// This is required right now because GC array copies are done without the
    /// same bounds checks of `array.get` and `array.set`, for example, meaning
    /// that it isn't necessarily caught by the same faulting behavior of the
    /// heap as usual. Additionally copies may happen in the host if `memcpy` or
    /// `memset` is involved, in which case we definitely can't catch signals in
    /// the host.
    fn emit_defensive_array_bounds_check(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        base: ir::Value,
        byte_len: ir::Value,
    ) -> WasmResult<()> {
        let gc_heap_base = self.get_gc_heap_base(builder)?;
        let gc_heap_bound = self.get_gc_heap_bound(builder)?;

        let heap_end = builder.ins().iadd(gc_heap_base, gc_heap_bound);
        let copy_end = builder
            .ins()
            .uadd_overflow_trap(base, byte_len, TRAP_GC_HEAP_CORRUPT);
        let corrupt = builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, copy_end, heap_end);
        self.trapnz(builder, corrupt, TRAP_GC_HEAP_CORRUPT);
        Ok(())
    }

    /// Performs an inline element-by-element copy from `dst_elem_addr` to
    /// `src_elem_addr`.
    ///
    /// The size of one element  is `one_elem_size` and the number of elements
    /// being copied is `copy_len`. The actual implementation of copying a
    /// single element is the `copy_one` closure which receives the `dst`/`src`
    /// pointers to load/store from, as well as the current index.
    ///
    /// All IR values have type `self.pointer_type()`, except `src_index` which
    /// has an appropriate type to index into the entity copied from.
    fn translate_per_element_copy(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        dst_entity: CheckedEntity,
        src_entity: CheckedEntity,
        dst_elem_addr: ir::Value,
        src_elem_addr: ir::Value,
        copy_len: ir::Value,
        src_index: ir::Value,
        copy_one: &dyn Fn(
            &mut Self,
            &mut FunctionBuilder<'_>,
            ir::Value,
            ir::Value,
            ir::Value,
        ) -> WasmResult<()>,
    ) -> WasmResult<()> {
        // This is either a forwards copy or a backwards copy depending on the
        // src/dst pointers. The loop here looks like:
        //
        //  current_block:
        //      ...
        //      brif len, nonempty_block, done_block
        //
        //  nonempty_block:
        //      forward = icmp ult dst_elem_addr, src_elem_addr
        //      brif forward,
        //          forward_block(dst_elem_addr, src_elem_addr, src_index),
        //          backwards_block(dst_end_addr, src_end_addr, src_index + len)
        //
        //  forward_block(dst, src, src_index):
        //      *dst = *src
        //      dst += elem_size
        //      src += elem_size
        //      src_index += 1
        //      done = icmp eq src, src_end_addr
        //      brif done, done_block, forward_block(dst, src, src_index)
        //
        //  backwards_block(dst, src, src_index):
        //      dst -= elem_size
        //      src -= elem_size
        //      src_index -= 1
        //      *dst = *src
        //      done = icmp eq src, src_elem_addr
        //      brif done, done_block, backwards_block(dst, src, src_index)
        //
        //  done_block:
        //      ...
        let current_block = builder.current_block().unwrap();
        let nonempty_block = builder.create_block();
        let forward_block = builder.create_block();
        let backwards_block = builder.create_block();
        let done_block = builder.create_block();

        builder.ensure_inserted_block();
        builder.insert_block_after(nonempty_block, current_block);
        builder.insert_block_after(forward_block, nonempty_block);
        builder.insert_block_after(backwards_block, forward_block);
        builder.insert_block_after(done_block, backwards_block);

        // Terminate `current_block` by testing to see if we're copying any
        // elements at all.
        builder
            .ins()
            .brif(copy_len, nonempty_block, &[], done_block, &[]);

        // In the nonempty_block test to see if this is a forward or backwards
        // copy.
        builder.switch_to_block(nonempty_block);
        let dst_first = builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, dst_elem_addr, src_elem_addr);
        let src_index_ty = builder.func.dfg.value_type(src_index);
        let dst_element_size = dst_entity.element_size(self, builder.func)?;
        let src_element_size = src_entity.element_size(self, builder.func)?;
        let dst_copy_byte_len = builder
            .ins()
            .imul_imm_s(copy_len, i64::from(dst_element_size));
        let src_copy_byte_len = builder
            .ins()
            .imul_imm_s(copy_len, i64::from(src_element_size));
        let dst_end_addr = builder.ins().iadd(dst_elem_addr, dst_copy_byte_len);
        let src_end_addr = builder.ins().iadd(src_elem_addr, src_copy_byte_len);
        let copy_len_as_src_index_ty = match (self.pointer_type(), src_index_ty) {
            (I32, I32) | (I64, I64) => copy_len,
            (I32, I64) => builder.ins().uextend(I64, copy_len),
            (I64, I32) => builder.ins().ireduce(I32, copy_len),
            _ => unreachable!(),
        };
        let end_index = builder.ins().iadd(src_index, copy_len_as_src_index_ty);

        // The per-element loop uses only raw pointers derived from the
        // source and destination array gc-refs. Cranelift's stack-map
        // machinery tracks SSA-value liveness, and raw pointers don't keep
        // their base gc-ref alive, so without intervention the gc-refs are
        // dead in CLIF inside the loop. If a GC fires from a safe point in
        // the loop body (e.g. `force_gc` from the DRC read barrier), sweep
        // can drop the arrays from OASR, free them, and cascade dec-refs
        // through their elements, leaving the rest of the copy reading
        // freed memory. Thread the array gc-refs through the loop's
        // iteration blocks as block params so each iteration's brif gives
        // them a live use and they appear in the stack map at every safe
        // point inside the loop.
        let keepalives: SmallVec<[ir::Value; 2]> = [dst_entity, src_entity]
            .into_iter()
            .filter_map(|e| match e {
                CheckedEntity::Array { array, .. } => Some(array),
                _ => None,
            })
            .collect();

        // Build a brif args list of `fixed` followed by the keepalive values.
        let with_keepalives = |fixed: &[ir::Value]| -> SmallVec<[ir::BlockArg; 5]> {
            fixed
                .iter()
                .chain(&keepalives[..])
                .map(|v| (*v).into())
                .collect()
        };

        // Append one block param per keepalive value to `block`, declare each
        // as needing a stack map, and return the new params.
        let append_keepalive_params =
            |builder: &mut FunctionBuilder<'_>, block: ir::Block| -> SmallVec<[ir::Value; 2]> {
                keepalives
                    .iter()
                    .map(|_| {
                        let v = builder.append_block_param(block, ir::types::I32);
                        builder.declare_value_needs_stack_map(v);
                        v
                    })
                    .collect()
            };

        builder.ins().brif(
            dst_first,
            forward_block,
            &with_keepalives(&[dst_elem_addr, src_elem_addr, src_index])[..],
            backwards_block,
            &with_keepalives(&[dst_end_addr, src_end_addr, end_index])[..],
        );

        // Forward copy -- copy one field, then mutate the current pointers, then
        // check to see if we're done.
        builder.switch_to_block(forward_block);
        let dst_cur = builder.append_block_param(forward_block, self.pointer_type());
        let src_cur = builder.append_block_param(forward_block, self.pointer_type());
        let src_index = builder.append_block_param(forward_block, src_index_ty);
        let forward_keepalives = append_keepalive_params(builder, forward_block);
        copy_one(self, builder, dst_cur, src_cur, src_index)?;
        let dst_next = builder
            .ins()
            .iadd_imm_s(dst_cur, i64::from(dst_element_size));
        let src_next = builder
            .ins()
            .iadd_imm_s(src_cur, i64::from(src_element_size));
        let src_index_next = builder.ins().iadd_imm_s(src_index, 1);
        let done = builder.ins().icmp(IntCC::Equal, src_next, src_end_addr);
        let forward_next_args: SmallVec<[ir::BlockArg; 5]> = [dst_next, src_next, src_index_next]
            .iter()
            .chain(&forward_keepalives[..])
            .map(|v| (*v).into())
            .collect();
        builder
            .ins()
            .brif(done, done_block, &[], forward_block, &forward_next_args[..]);

        // Backwards copy -- update the pointers, then perform a copy, then check
        // to see if we're done.
        builder.switch_to_block(backwards_block);
        let dst_cur = builder.append_block_param(backwards_block, self.pointer_type());
        let src_cur = builder.append_block_param(backwards_block, self.pointer_type());
        let src_index = builder.append_block_param(backwards_block, src_index_ty);
        let backward_keepalives = append_keepalive_params(builder, backwards_block);
        let dst_cur = {
            let size = builder
                .ins()
                .iconst(self.pointer_type(), i64::from(dst_element_size));
            builder.ins().isub(dst_cur, size)
        };
        let src_cur = {
            let size = builder
                .ins()
                .iconst(self.pointer_type(), i64::from(src_element_size));
            builder.ins().isub(src_cur, size)
        };
        let src_index = {
            let one = builder.ins().iconst(src_index_ty, 1);
            builder.ins().isub(src_index, one)
        };
        copy_one(self, builder, dst_cur, src_cur, src_index)?;
        let done = builder.ins().icmp(IntCC::Equal, src_cur, src_elem_addr);
        let backward_next_args: SmallVec<[ir::BlockArg; 5]> = [dst_cur, src_cur, src_index]
            .iter()
            .chain(&backward_keepalives[..])
            .map(|v| (*v).into())
            .collect();
        builder.ins().brif(
            done,
            done_block,
            &[],
            backwards_block,
            &backward_next_args[..],
        );

        builder.switch_to_block(done_block);

        builder.seal_block(nonempty_block);
        builder.seal_block(forward_block);
        builder.seal_block(backwards_block);
        builder.seal_block(done_block);

        Ok(())
    }

    pub fn translate_table_init(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        seg_index: u32,
        table_index: TableIndex,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .table_init_per_element;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_copy(
            builder,
            CheckedEntity::Table {
                table: table_index,
                initialized: true,
            },
            CheckedEntity::Elem(ElemIndex::from_u32(seg_index)),
            dst,
            src,
            len,
        )?;
        self.post_translate_bulk_op(builder, fuel)
    }

    pub fn translate_elem_drop(&mut self, mut pos: FuncCursor, elem_index: u32) -> WasmResult<()> {
        let elem = ElemIndex::from_u32(elem_index);
        if let Some(passive_index) = self.translation.passive_elem_map[elem] {
            let libcall = self
                .builtin_functions
                .passive_elem_segment_drop(&mut pos.func);
            let idx = pos.ins().iconst(I32, i64::from(passive_index.as_u32()));
            let vmctx = self.vmctx_val(&mut pos);
            pos.ins().call(libcall, &[vmctx, idx]);
        }
        Ok(())
    }

    pub fn translate_telem_drop(&mut self, mut pos: FuncCursor, elem_index: u32) -> WasmResult<()> {
        let libcall = self
            .builtin_functions
            .load_builtin(pos.func, BuiltinFunctionIndex::transaction_telem_drop());
        let idx = pos.ins().iconst(I32, i64::from(elem_index));
        let vmctx = self.vmctx_val(&mut pos);
        pos.ins().call(libcall, &[vmctx, idx]);
        Ok(())
    }

    pub fn translate_atomic_wait(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory_index: MemoryIndex,
        _heap: Heap,
        addr: ir::Value,
        expected: ir::Value,
        timeout: ir::Value,
    ) -> WasmResult<ir::Value> {
        let mut pos = builder.cursor();
        let addr = self.cast_index_to_i64(&mut pos, addr, self.memory(memory_index).idx_type);
        let implied_ty = pos.func.dfg.value_type(expected);
        let wait_func = self.get_memory_atomic_wait(&mut pos.func, implied_ty);

        let (memory_vmctx, defined_memory_index) =
            self.memory_vmctx_and_defined_index(&mut pos, memory_index);

        let call_inst = pos.ins().call(
            wait_func,
            &[memory_vmctx, defined_memory_index, addr, expected, timeout],
        );
        let ret = pos.func.dfg.inst_results(call_inst)[0];
        Ok(builder.ins().ireduce(ir::types::I32, ret))
    }

    pub fn translate_atomic_notify(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        memory_index: MemoryIndex,
        _heap: Heap,
        addr: ir::Value,
        count: ir::Value,
    ) -> WasmResult<ir::Value> {
        let mut pos = builder.cursor();
        let addr = self.cast_index_to_i64(&mut pos, addr, self.memory(memory_index).idx_type);
        let atomic_notify = self.builtin_functions.memory_atomic_notify(&mut pos.func);

        let (memory_vmctx, defined_memory_index) =
            self.memory_vmctx_and_defined_index(&mut pos, memory_index);
        let call_inst = pos.ins().call(
            atomic_notify,
            &[memory_vmctx, defined_memory_index, addr, count],
        );
        let ret = pos.func.dfg.inst_results(call_inst)[0];
        Ok(builder.ins().ireduce(ir::types::I32, ret))
    }

    /// Translation prefix before bulk operations such as `memory.copy`.
    ///
    /// Takes a dynamic value `units` for the size of the operation as well as a
    /// `cost_per_unit` configured for this operation.
    ///
    /// If fuel or epochs are enabled, a return value of `Some` indicates that a
    /// fuel/epoch check should be performed if the operation succeeded.  If
    /// fuel is enabled, the return value also indicates how much fuel should be
    /// consumed if the operation succeeds. The return value should be used by
    /// `post_translate_bulk_op` to consume the fuel _after_ the operation has
    /// succeeded to prevent turning OOB traps or grow failures into out-of-fuel
    /// traps.
    ///
    /// For constant small operations the fuel is consumed here (if needed), and
    /// the returned value is `None`.
    ///
    /// If neither fuel nor epochs are enabled this is a noop.
    fn pre_translate_bulk_op(
        &mut self,
        builder: &mut FunctionBuilder,
        units: ir::Value,
        cost_per_unit: u8,
    ) -> Option<DeferredBulkOp> {
        let const_units =
            Self::value_as_const_int(builder, units).map(|c| i64::try_from(c).unwrap_or(i64::MAX));

        // Skip explicit fuel/epoch checks for operations which are
        // subjectively, and statically, considered cheap and consume the fuel
        // now instead of waiting to see if the operation succeeds.
        const SMALL_BULK_OP_COST: i64 = 128;
        if let Some(units) = const_units
            && let Some(cost) = units.checked_mul(i64::from(cost_per_unit))
            && cost <= SMALL_BULK_OP_COST
        {
            if self.tunables.consume_fuel && cost_per_unit > 0 {
                self.fuel_consumed = self.fuel_consumed.saturating_add(cost);
            }
            return None;
        }

        if (self.tunables.consume_fuel || self.tunables.epoch_interruption) && cost_per_unit > 0 {
            Some(DeferredBulkOp {
                units: match const_units {
                    Some(const_units) => DeferredBulkUnits::Const(const_units),
                    None => DeferredBulkUnits::Runtime(units),
                },
                cost_per_unit,
            })
        } else {
            None
        }
    }

    /// Emitted after a bulk operation has completed successfully.
    ///
    /// First consumes the size-proportional fuel deferred by
    /// [`Self::pre_translate_bulk_op`] and then performs the fuel/epoch check
    /// that was likewise deferred from before the operation, retroactively
    /// discovering whether the operation exhausted the fuel budget.
    ///
    /// Note: the fuel charge is emitted as runtime code if the units are
    /// dynamic, but for constant units only `self.fuel_consumed` is updated.
    /// The trailing fuel/epoch check flushes `self.fuel_consumed` before it
    /// runs, so on return `self.fuel_consumed` is zero.
    fn post_translate_bulk_op(
        &mut self,
        builder: &mut FunctionBuilder,
        deferred: Option<DeferredBulkOp>,
    ) -> WasmResult<()> {
        // Charge the deferred size-proportional fuel now that the operation is
        // known to have succeeded.
        let Some(DeferredBulkOp {
            units,
            cost_per_unit,
        }) = deferred
        else {
            return Ok(());
        };
        debug_assert!(
            (self.tunables.consume_fuel || self.tunables.epoch_interruption) && cost_per_unit > 0
        );
        if self.tunables.consume_fuel {
            match units {
                DeferredBulkUnits::Const(units) => {
                    self.fuel_consumed = self
                        .fuel_consumed
                        .saturating_add(units.saturating_mul(i64::from(cost_per_unit)))
                }
                DeferredBulkUnits::Runtime(units) => {
                    self.fuel_increment_var(builder);
                    let fuel_var = builder.use_var(self.fuel_var);
                    let variable = match builder.func.dfg.value_type(units) {
                        ir::types::I32 => {
                            let units64 = builder.ins().uextend(ir::types::I64, units);
                            builder.ins().imul_imm_u(units64, i64::from(cost_per_unit))
                        }
                        ir::types::I64 => {
                            let product = builder.ins().imul_imm_u(units, i64::from(cost_per_unit));
                            let max = builder.ins().iconst(ir::types::I64, i64::MAX);
                            let max_units = builder
                                .ins()
                                .iconst(I64, i64::MAX / i64::from(cost_per_unit));
                            let saturate =
                                builder
                                    .ins()
                                    .icmp(IntCC::UnsignedGreaterThan, units, max_units);
                            builder.ins().select(saturate, max, product)
                        }
                        _ => unreachable!(),
                    };
                    let updated = builder.ins().iadd(fuel_var, variable);
                    builder.def_var(self.fuel_var, updated);
                }
            }
        }

        // Perform the fuel/epoch check that was deferred from before the
        // operation. This isn't a loop header but for fuel/epoch purposes it's
        // the same thing.
        self.translate_loop_header(builder);

        Ok(())
    }

    /// A check covers at most 256 source operators on any guest control-flow
    /// path. Entry, loop headers, and joins restart the static operator count;
    /// the shared runtime budget bounds a segment to 64 such checks. This is
    /// an abstract guest-work bound, not a bound on time spent inside libcalls.
    #[cfg(feature = "transaction")]
    fn transaction_mutator_poll(&mut self, builder: &mut FunctionBuilder) {
        if !matches!(self.key, FuncKey::DefinedWasmFunction(..)) {
            return;
        }
        self.transaction_mutator_ops = 0;
        let store = self.get_vmstore_context_ptr(builder);
        let budget = self
            .alias_regions
            .vm_store_context()
            .transaction_mutator_budget()
            .load(&mut builder.cursor(), store);
        // Treat zero as exhausted too, without wrapping an exhausted budget.
        let exhausted = builder
            .ins()
            .icmp_imm(IntCC::UnsignedLessThanOrEqual, budget, 1);
        let decremented = builder.ins().iadd_imm(budget, -1);
        let zero = builder.ins().iconst(I64, 0);
        let remaining = builder.ins().select(exhausted, zero, decremented);
        self.alias_regions
            .vm_store_context()
            .transaction_mutator_budget()
            .store(&mut builder.cursor(), store, remaining);
        let slow = builder.create_block();
        let next = builder.create_block();
        builder.set_cold_block(slow);
        builder.ins().brif(exhausted, slow, &[], next, &[]);
        builder.seal_block(slow);

        builder.switch_to_block(slow);
        let callee = self.builtin_functions.load_builtin(
            builder.func,
            BuiltinFunctionIndex::transaction_mutator_poll(),
        );
        let vmctx = self.vmctx_val(&mut builder.cursor());
        // No raw reference arguments: live transaction references are spilled
        // and reloaded by the existing independent 64-bit stack-map machinery.
        // The builtin trampoline handles false as a trap; the runtime resets
        // the budget only after the stopped handoff and protected resume.
        builder.ins().call(callee, &[vmctx]);
        builder.ins().jump(next, &[]);
        builder.seal_block(next);
        builder.switch_to_block(next);
    }

    pub fn translate_loop_header(&mut self, builder: &mut FunctionBuilder) {
        #[cfg(feature = "transaction")]
        self.transaction_mutator_poll(builder);

        // Additionally if enabled check how much fuel we have remaining to see
        // if we've run out by this point.
        if self.tunables.consume_fuel {
            self.fuel_check(builder);
        }

        // If we are performing epoch-based interruption, check to see
        // if the epoch counter has changed.
        if self.tunables.epoch_interruption {
            self.epoch_check(builder);
        }
    }

    pub fn before_translate_operator(
        &mut self,
        op: &Operator,
        _operand_types: Option<&[WasmValType]>,
        builder: &mut FunctionBuilder,
    ) -> WasmResult<()> {
        #[cfg(feature = "transaction")]
        if self.is_reachable() && matches!(self.key, FuncKey::DefinedWasmFunction(..)) {
            self.transaction_mutator_ops += 1;
            if self.transaction_mutator_ops >= 256 {
                self.transaction_mutator_poll(builder);
            }
        }
        if self.tunables.consume_fuel {
            self.fuel_before_op(op, builder, self.is_reachable());
        }
        if self.is_reachable() && self.state_slot.is_some() {
            let builtin = self.builtin_functions.patchable_breakpoint(builder.func);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let inst = builder.ins().call(builtin, &[vmctx]);
            let tags = self.debug_tags(builder.srcloc());
            builder.func.debug_tags.set(inst, tags);
        }

        Ok(())
    }

    pub fn after_translate_operator(
        &mut self,
        op: &Operator,
        validator: &FuncValidator<impl WasmModuleResources>,
        builder: &mut FunctionBuilder,
    ) -> WasmResult<()> {
        if self.tunables.consume_fuel && self.is_reachable() {
            self.fuel_after_op(op, builder);
        }
        // A forward branch can skip static periodic checks. Check at every
        // structured join (including joins reached from unreachable source),
        // and at both if arms, so skipped operators cannot extend the bound.
        #[cfg(feature = "transaction")]
        if self.is_reachable() && matches!(op, Operator::End | Operator::Else | Operator::If { .. })
        {
            self.transaction_mutator_poll(builder);
        }
        if self.is_reachable() {
            self.update_state_slot_stack(validator, builder)?;
        }
        Ok(())
    }

    pub fn before_unconditionally_trapping_memory_access(&mut self, builder: &mut FunctionBuilder) {
        if self.tunables.consume_fuel {
            self.fuel_increment_var(builder);
            self.fuel_save_from_var(builder);
        }
    }

    pub fn before_translate_function(&mut self, builder: &mut FunctionBuilder) -> WasmResult<()> {
        if self.is_current_tfunc {
            self.translate_transaction_enter_tfunc(builder)?;
        }
        #[cfg(feature = "transaction")]
        if !self.is_current_tfunc && matches!(self.key, FuncKey::DefinedWasmFunction(..)) {
            self.transaction_may_be_active_on_return = true;
            let callee = self.builtin_functions.load_builtin(
                builder.func,
                BuiltinFunctionIndex::transaction_claim_tfunc_tail(),
            );
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let call = builder.ins().call(callee, &[vmctx]);
            let owner = builder.func.dfg.inst_results(call)[0];
            let began = builder.ins().ireduce(I8, owner);
            let began_var = self.ensure_transaction_began_in_function_var(builder);
            builder.def_var(began_var, began);
        }

        // Claim/enter setup must complete before the independent stopped poll.
        #[cfg(feature = "transaction")]
        self.transaction_mutator_poll(builder);

        // If an explicit stack limit is requested, emit one here at the start
        // of the function.
        if let Some(limit) = self.stack_limit_at_function_entry.take() {
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let limit = limit.emit(&mut builder.cursor(), vmctx);
            let sp = builder.ins().get_stack_pointer(self.pointer_type());
            let overflow = builder.ins().icmp(IntCC::UnsignedLessThan, sp, limit);
            self.conditionally_trap(builder, overflow, ir::TrapCode::STACK_OVERFLOW);
        }

        self.update_state_slot_vmctx(builder);

        // Additionally we initialize `fuel_var` if it will get used.
        if self.tunables.consume_fuel {
            self.fuel_function_entry(builder);
        }

        // Initialize `epoch_var` with the current epoch.
        if self.tunables.epoch_interruption {
            self.epoch_function_entry(builder);
        }

        if self.compiler.wmemcheck {
            let func_name = self.current_func_name(builder);
            if func_name == Some("malloc") {
                self.check_malloc_start(builder);
            } else if func_name == Some("free") {
                self.check_free_start(builder);
            }
        }

        Ok(())
    }

    pub fn after_translate_function(&mut self, builder: &mut FunctionBuilder) -> WasmResult<()> {
        if self.tunables.consume_fuel && self.is_reachable() {
            self.fuel_function_exit(builder);
        }
        self.finish_debug_metadata(builder);
        Ok(())
    }

    pub fn relaxed_simd_deterministic(&self) -> bool {
        self.tunables.relaxed_simd_deterministic
    }

    pub fn has_native_fma(&self) -> bool {
        self.isa.has_native_fma()
    }

    pub fn is_x86(&self) -> bool {
        self.isa.triple().architecture == target_lexicon::Architecture::X86_64
    }

    pub fn translate_cont_bind(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        contobj: ir::Value,
        args: &[ir::Value],
    ) -> ir::Value {
        stack_switching::instructions::translate_cont_bind(self, builder, contobj, args)
    }

    pub fn translate_cont_new(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        func: ir::Value,
        arg_types: &[WasmValType],
        return_types: &[WasmValType],
    ) -> WasmResult<ir::Value> {
        stack_switching::instructions::translate_cont_new(
            self,
            builder,
            func,
            arg_types,
            return_types,
        )
    }

    pub fn translate_resume(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        type_index: u32,
        contobj: ir::Value,
        resume_args: &[ir::Value],
        resumetable: &[(u32, Option<ir::Block>)],
    ) -> WasmResult<Vec<ir::Value>> {
        stack_switching::instructions::translate_resume(
            self,
            builder,
            type_index,
            contobj,
            resume_args,
            resumetable,
        )
    }

    pub fn translate_resume_throw_ref(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        type_index: u32,
        exnref: ir::Value,
        contobj: ir::Value,
        resumetable: &[(u32, Option<ir::Block>)],
    ) -> WasmResult<Vec<ir::Value>> {
        stack_switching::instructions::translate_resume_throw_ref(
            self,
            builder,
            type_index,
            exnref,
            contobj,
            resumetable,
        )
    }

    pub fn translate_resume_throw(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        type_index: u32,
        tag_index: TagIndex,
        exception_args: &[ir::Value],
        contobj: ir::Value,
        resumetable: &[(u32, Option<ir::Block>)],
    ) -> WasmResult<Vec<ir::Value>> {
        stack_switching::instructions::translate_resume_throw(
            self,
            builder,
            type_index,
            tag_index,
            exception_args,
            contobj,
            resumetable,
        )
    }

    pub fn translate_suspend(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        tag_index: u32,
        suspend_args: &[ir::Value],
        tag_return_types: &[ir::Type],
    ) -> WasmResult<Vec<ir::Value>> {
        stack_switching::instructions::translate_suspend(
            self,
            builder,
            tag_index,
            suspend_args,
            tag_return_types,
        )
    }

    /// Translates switch instructions.
    pub fn translate_switch(
        &mut self,
        builder: &mut FunctionBuilder,
        tag_index: u32,
        contobj: ir::Value,
        switch_args: &[ir::Value],
        return_types: &[ir::Type],
    ) -> WasmResult<Vec<ir::Value>> {
        stack_switching::instructions::translate_switch(
            self,
            builder,
            tag_index,
            contobj,
            switch_args,
            return_types,
        )
    }

    pub fn continuation_arguments_from_interned(
        &self,
        index: ModuleInternedTypeIndex,
    ) -> &[WasmValType] {
        self.types[self.types[index].unwrap_cont().unwrap_module_type_index()]
            .unwrap_func()
            .params()
    }

    pub fn continuation_arguments(&self, index: TypeIndex) -> &[WasmValType] {
        let idx = self.module.types[index].unwrap_module_type_index();
        self.types[self.types[idx].unwrap_cont().unwrap_module_type_index()]
            .unwrap_func()
            .params()
    }

    pub fn continuation_returns(&self, index: TypeIndex) -> &[WasmValType] {
        let idx = self.module.types[index].unwrap_module_type_index();
        self.types[self.types[idx].unwrap_cont().unwrap_module_type_index()]
            .unwrap_func()
            .results()
    }

    pub fn tag_params(&self, tag_index: TagIndex) -> &[WasmValType] {
        let idx = self.module.tags[tag_index].signature;
        self.types[idx.unwrap_module_type_index()]
            .unwrap_func()
            .params()
    }

    pub fn tag_returns(&self, tag_index: TagIndex) -> &[WasmValType] {
        let idx = self.module.tags[tag_index].signature;
        self.types[idx.unwrap_module_type_index()]
            .unwrap_func()
            .results()
    }

    pub fn use_blendv_for_relaxed_laneselect(&self, ty: Type) -> bool {
        self.isa.has_blendv_lowering(ty)
    }

    pub fn use_x86_pmulhrsw_for_relaxed_q15mul(&self) -> bool {
        self.isa.has_x86_pmulhrsw_lowering()
    }

    pub fn use_x86_pmaddubsw_for_dot(&self) -> bool {
        self.isa.has_x86_pmaddubsw_lowering()
    }

    pub fn handle_before_return(&mut self, retvals: &[ir::Value], builder: &mut FunctionBuilder) {
        self.translate_transaction_commit_before_return(retvals, builder);

        if self.compiler.wmemcheck {
            let func_name = self.current_func_name(builder);
            if func_name == Some("malloc") {
                self.hook_malloc_exit(builder, retvals);
            } else if func_name == Some("free") {
                self.hook_free_exit(builder);
            }
        }
    }

    fn translate_transaction_commit_before_return(
        &mut self,
        retvals: &[ir::Value],
        builder: &mut FunctionBuilder<'_>,
    ) {
        if !self.transaction_may_be_active_on_return {
            return;
        }

        let transaction_began_in_function_var =
            self.ensure_transaction_began_in_function_var(builder);
        let began = builder.use_var(transaction_began_in_function_var);
        let should_commit = builder.ins().icmp_imm_s(IntCC::NotEqual, began, 0);
        let commit_block = builder.create_block();
        let continuation_block = builder.create_block();
        builder
            .ins()
            .brif(should_commit, commit_block, &[], continuation_block, &[]);

        builder.switch_to_block(commit_block);
        let result_types = self.wasm_func_ty.results();
        debug_assert_eq!(result_types.len(), retvals.len());
        for (result, ty) in retvals.iter().zip(result_types) {
            let WasmValType::Ref(ref_ty) = ty else {
                continue;
            };
            if !ref_ty.is_transactional_ref() {
                continue;
            }
            let builtin = match ref_ty.heap_type.top() {
                WasmHeapTopType::Any => BuiltinFunctionIndex::transaction_preserve_tref_result(),
                WasmHeapTopType::Extern => {
                    BuiltinFunctionIndex::transaction_preserve_textern_result()
                }
                WasmHeapTopType::Func | WasmHeapTopType::Exn | WasmHeapTopType::Cont => continue,
            };
            let callee = self.builtin_functions.load_builtin(builder.func, builtin);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            builder.ins().call(callee, &[vmctx, *result]);
        }
        let callee = self
            .builtin_functions
            .load_builtin(builder.func, BuiltinFunctionIndex::transaction_commit());
        let vmctx = self.vmctx_val(&mut builder.cursor());
        builder.ins().call(callee, &[vmctx]);
        builder.ins().jump(continuation_block, &[]);

        builder.seal_block(commit_block);
        builder.switch_to_block(continuation_block);
        builder.seal_block(continuation_block);
    }

    pub fn before_load(
        &mut self,
        builder: &mut FunctionBuilder,
        val_size: u8,
        addr: ir::Value,
        offset: u64,
    ) {
        if self.compiler.wmemcheck {
            let check_load = self.builtin_functions.check_load(builder.func);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let num_bytes = builder.ins().iconst(I32, val_size as i64);
            let offset_val = builder.ins().iconst(I64, offset as i64);
            builder
                .ins()
                .call(check_load, &[vmctx, num_bytes, addr, offset_val]);
        }
    }

    pub fn before_store(
        &mut self,
        builder: &mut FunctionBuilder,
        val_size: u8,
        addr: ir::Value,
        offset: u64,
    ) {
        if self.compiler.wmemcheck {
            let check_store = self.builtin_functions.check_store(builder.func);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let num_bytes = builder.ins().iconst(I32, val_size as i64);
            let offset_val = builder.ins().iconst(I64, offset as i64);
            builder
                .ins()
                .call(check_store, &[vmctx, num_bytes, addr, offset_val]);
        }
    }

    pub fn update_global(
        &mut self,
        builder: &mut FunctionBuilder,
        global_index: GlobalIndex,
        value: ir::Value,
    ) {
        if self.compiler.wmemcheck {
            if global_index.index() == 0 {
                // We are making the assumption that global 0 is the auxiliary stack pointer.
                let update_stack_pointer =
                    self.builtin_functions.update_stack_pointer(builder.func);
                let vmctx = self.vmctx_val(&mut builder.cursor());
                builder.ins().call(update_stack_pointer, &[vmctx, value]);
            }
        }
    }

    pub fn before_memory_grow(
        &mut self,
        builder: &mut FunctionBuilder,
        num_pages: ir::Value,
        mem_index: MemoryIndex,
    ) {
        if self.compiler.wmemcheck && mem_index.as_u32() == 0 {
            let update_mem_size = self.builtin_functions.update_mem_size(builder.func);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            builder.ins().call(update_mem_size, &[vmctx, num_pages]);
        }
    }

    /// If the ISA has rounding instructions, let Cranelift use them. But if
    /// not, lower to a libcall here, rather than having Cranelift do it. We
    /// can pass our libcall the vmctx pointer, which we use for stack
    /// overflow checking.
    ///
    /// This helper is generic for all rounding instructions below, both for
    /// scalar and simd types. The `clif_round` argument is the CLIF-level
    /// rounding instruction to use if the ISA has the instruction, and the
    /// `round_builtin` helper is used to determine which element-level
    /// rounding operation builtin is used. Note that this handles the case
    /// when `value` is a vector by doing an element-wise libcall invocation.
    fn isa_round(
        &mut self,
        builder: &mut FunctionBuilder,
        value: ir::Value,
        clif_round: fn(FuncInstBuilder<'_, '_>, ir::Value) -> ir::Value,
        round_builtin: fn(&mut BuiltinFunctions, &mut Function) -> ir::FuncRef,
    ) -> ir::Value {
        if self.isa.has_round() {
            return clif_round(builder.ins(), value);
        }

        let vmctx = self.vmctx_val(&mut builder.cursor());
        let round = round_builtin(&mut self.builtin_functions, builder.func);
        let round_one = |builder: &mut FunctionBuilder, value: ir::Value| {
            let call = builder.ins().call(round, &[vmctx, value]);
            *builder.func.dfg.inst_results(call).first().unwrap()
        };

        let ty = builder.func.dfg.value_type(value);
        if !ty.is_vector() {
            return round_one(builder, value);
        }

        assert_eq!(ty.bits(), 128);
        let zero = builder.func.dfg.constants.insert(V128Imm([0; 16]).into());
        let mut result = builder.ins().vconst(ty, zero);
        for i in 0..u8::try_from(ty.lane_count()).unwrap() {
            let element = builder.ins().extractlane(value, i);
            let element_rounded = round_one(builder, element);
            result = builder.ins().insertlane(result, element_rounded, i);
        }
        result
    }

    pub fn ceil_f32(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.ceil(val),
            BuiltinFunctions::ceil_f32,
        )
    }

    pub fn ceil_f64(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.ceil(val),
            BuiltinFunctions::ceil_f64,
        )
    }

    pub fn ceil_f32x4(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.ceil(val),
            BuiltinFunctions::ceil_f32,
        )
    }

    pub fn ceil_f64x2(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.ceil(val),
            BuiltinFunctions::ceil_f64,
        )
    }

    pub fn floor_f32(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.floor(val),
            BuiltinFunctions::floor_f32,
        )
    }

    pub fn floor_f64(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.floor(val),
            BuiltinFunctions::floor_f64,
        )
    }

    pub fn floor_f32x4(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.floor(val),
            BuiltinFunctions::floor_f32,
        )
    }

    pub fn floor_f64x2(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.floor(val),
            BuiltinFunctions::floor_f64,
        )
    }

    pub fn trunc_f32(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.trunc(val),
            BuiltinFunctions::trunc_f32,
        )
    }

    pub fn trunc_f64(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.trunc(val),
            BuiltinFunctions::trunc_f64,
        )
    }

    pub fn trunc_f32x4(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.trunc(val),
            BuiltinFunctions::trunc_f32,
        )
    }

    pub fn trunc_f64x2(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.trunc(val),
            BuiltinFunctions::trunc_f64,
        )
    }

    pub fn nearest_f32(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.nearest(val),
            BuiltinFunctions::nearest_f32,
        )
    }

    pub fn nearest_f64(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.nearest(val),
            BuiltinFunctions::nearest_f64,
        )
    }

    pub fn nearest_f32x4(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.nearest(val),
            BuiltinFunctions::nearest_f32,
        )
    }

    pub fn nearest_f64x2(&mut self, builder: &mut FunctionBuilder, value: ir::Value) -> ir::Value {
        self.isa_round(
            builder,
            value,
            |ins, val| ins.nearest(val),
            BuiltinFunctions::nearest_f64,
        )
    }

    pub fn swizzle(
        &mut self,
        builder: &mut FunctionBuilder,
        a: ir::Value,
        b: ir::Value,
    ) -> ir::Value {
        // On x86, swizzle would typically be compiled to `pshufb`, except
        // that that's not available on CPUs that lack SSSE3. In that case,
        // fall back to a builtin function.
        if !self.is_x86() || self.isa.has_x86_pshufb_lowering() {
            builder.ins().swizzle(a, b)
        } else {
            let swizzle = self.builtin_functions.i8x16_swizzle(builder.func);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let call = builder.ins().call(swizzle, &[vmctx, a, b]);
            *builder.func.dfg.inst_results(call).first().unwrap()
        }
    }

    pub fn relaxed_swizzle(
        &mut self,
        builder: &mut FunctionBuilder,
        a: ir::Value,
        b: ir::Value,
    ) -> ir::Value {
        // As above, fall back to a builtin if we lack SSSE3.
        if !self.is_x86() || self.isa.has_x86_pshufb_lowering() {
            if !self.is_x86() || self.relaxed_simd_deterministic() {
                builder.ins().swizzle(a, b)
            } else {
                builder.ins().x86_pshufb(a, b)
            }
        } else {
            let swizzle = self.builtin_functions.i8x16_swizzle(builder.func);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let call = builder.ins().call(swizzle, &[vmctx, a, b]);
            *builder.func.dfg.inst_results(call).first().unwrap()
        }
    }

    pub fn i8x16_shuffle(
        &mut self,
        builder: &mut FunctionBuilder,
        a: ir::Value,
        b: ir::Value,
        lanes: &[u8; 16],
    ) -> ir::Value {
        // As with swizzle, i8x16.shuffle would also commonly be implemented
        // with pshufb, so if we lack SSSE3, fall back to a builtin.
        if !self.is_x86() || self.isa.has_x86_pshufb_lowering() {
            let lanes = ConstantData::from(&lanes[..]);
            let mask = builder.func.dfg.immediates.push(lanes);
            builder.ins().shuffle(a, b, mask)
        } else {
            let lanes = builder
                .func
                .dfg
                .constants
                .insert(ConstantData::from(&lanes[..]));
            let lanes = builder.ins().vconst(I8X16, lanes);
            let i8x16_shuffle = self.builtin_functions.i8x16_shuffle(builder.func);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let call = builder.ins().call(i8x16_shuffle, &[vmctx, a, b, lanes]);
            *builder.func.dfg.inst_results(call).first().unwrap()
        }
    }

    pub fn fma_f32x4(
        &mut self,
        builder: &mut FunctionBuilder,
        a: ir::Value,
        b: ir::Value,
        c: ir::Value,
    ) -> ir::Value {
        if self.has_native_fma() {
            builder.ins().fma(a, b, c)
        } else if self.relaxed_simd_deterministic() {
            // Deterministic semantics are "fused multiply and add".
            let fma = self.builtin_functions.fma_f32x4(builder.func);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let call = builder.ins().call(fma, &[vmctx, a, b, c]);
            *builder.func.dfg.inst_results(call).first().unwrap()
        } else {
            let mul = builder.ins().fmul(a, b);
            builder.ins().fadd(mul, c)
        }
    }

    pub fn fma_f64x2(
        &mut self,
        builder: &mut FunctionBuilder,
        a: ir::Value,
        b: ir::Value,
        c: ir::Value,
    ) -> ir::Value {
        if self.has_native_fma() {
            builder.ins().fma(a, b, c)
        } else if self.relaxed_simd_deterministic() {
            // Deterministic semantics are "fused multiply and add".
            let fma = self.builtin_functions.fma_f64x2(builder.func);
            let vmctx = self.vmctx_val(&mut builder.cursor());
            let call = builder.ins().call(fma, &[vmctx, a, b, c]);
            *builder.func.dfg.inst_results(call).first().unwrap()
        } else {
            let mul = builder.ins().fmul(a, b);
            builder.ins().fadd(mul, c)
        }
    }

    pub fn isa(&self) -> &dyn TargetIsa {
        &*self.isa
    }

    pub fn translate_sdiv(
        &mut self,
        builder: &mut FunctionBuilder,
        lhs: ir::Value,
        rhs: ir::Value,
    ) -> ir::Value {
        self.guard_signed_divide(builder, lhs, rhs);
        builder.ins().sdiv(lhs, rhs)
    }

    pub fn translate_udiv(
        &mut self,
        builder: &mut FunctionBuilder,
        lhs: ir::Value,
        rhs: ir::Value,
    ) -> ir::Value {
        self.guard_zero_divisor(builder, rhs);
        builder.ins().udiv(lhs, rhs)
    }

    pub fn translate_srem(
        &mut self,
        builder: &mut FunctionBuilder,
        lhs: ir::Value,
        rhs: ir::Value,
    ) -> ir::Value {
        self.guard_zero_divisor(builder, rhs);
        builder.ins().srem(lhs, rhs)
    }

    pub fn translate_urem(
        &mut self,
        builder: &mut FunctionBuilder,
        lhs: ir::Value,
        rhs: ir::Value,
    ) -> ir::Value {
        self.guard_zero_divisor(builder, rhs);
        builder.ins().urem(lhs, rhs)
    }

    pub fn translate_fcvt_to_sint(
        &mut self,
        builder: &mut FunctionBuilder,
        ty: ir::Type,
        val: ir::Value,
    ) -> ir::Value {
        // NB: for now avoid translating this entire instruction to CLIF and
        // just do it in a libcall.
        if !self.clif_instruction_traps_enabled() {
            self.guard_fcvt_to_int(builder, ty, val, true);
        }
        builder.ins().fcvt_to_sint(ty, val)
    }

    pub fn translate_fcvt_to_uint(
        &mut self,
        builder: &mut FunctionBuilder,
        ty: ir::Type,
        val: ir::Value,
    ) -> ir::Value {
        if !self.clif_instruction_traps_enabled() {
            self.guard_fcvt_to_int(builder, ty, val, false);
        }
        builder.ins().fcvt_to_uint(ty, val)
    }

    /// Returns whether it's acceptable to rely on traps in CLIF memory-related
    /// instructions (e.g. loads and stores).
    ///
    /// This is enabled if `signals_based_traps` is `true` since signal handlers
    /// are available, but this is additionally forcibly disabled if Pulley is
    /// being targeted since the Pulley runtime doesn't catch segfaults for
    /// itself.
    pub fn clif_memory_traps_enabled(&self) -> bool {
        self.tunables.signals_based_traps && !self.is_pulley()
    }

    /// Returns whether loads from the null address are allowed as signals of
    /// whether to trap or not.
    pub fn load_from_zero_allowed(&self) -> bool {
        // Pulley allows loads-from-zero and otherwise this is only allowed with
        // traps + spectre mitigations.
        self.is_pulley()
            || (self.clif_memory_traps_enabled() && self.heap_access_spectre_mitigation())
    }

    /// Returns whether the current location is reachable.
    pub fn is_reachable(&self) -> bool {
        self.stacks.reachable()
    }

    /// Generates the body of a `FuncKey::ModuleStartup(..)` function.
    ///
    /// This will perform all initialization of a module before any code in the
    /// module itself starts executing. This will, for example, execute all
    /// constant expressions for global initializers.
    pub fn translate_module_startup(&mut self, builder: &mut FunctionBuilder) -> WasmResult<()> {
        for (i, expr) in self.translation.global_initializers.iter() {
            self.module_initialize_global(builder, *i, expr)?;
        }
        for (i, expr) in self.translation.tglobal_initializers.iter() {
            self.module_initialize_tglobal(builder, *i, expr)?;
        }
        for (i, exprs) in self.translation.passive_elements.iter() {
            self.module_initialize_passive_element(builder, i, exprs)?;
        }
        for (i, exprs) in self.translation.passive_telements.iter() {
            self.module_initialize_passive_telement(builder, i, exprs)?;
        }
        for (i, init) in self.translation.table_initialization.initial_values.iter() {
            match init {
                TableInitialValue::Null => {}
                TableInitialValue::Expr(expr) => {
                    self.module_initialize_table_with_fill(builder, i, expr)?;
                }
            }
        }
        for segment in self.translation.table_initialization.segments.iter() {
            self.module_initialize_table_with_segment(builder, segment)?;
        }
        for (i, init) in self
            .translation
            .t_table_initialization
            .initial_values
            .iter()
        {
            match init {
                TableInitialValue::Null => {}
                TableInitialValue::Expr(expr) => {
                    self.module_initialize_ttable_with_fill(builder, i, expr)?;
                }
            }
        }
        for segment in self.translation.t_table_initialization.segments.iter() {
            self.module_initialize_ttable_with_segment(builder, segment)?;
        }
        match &self.translation.memory_init {
            MemoryInit::Unprocessed(_) => unreachable!(),
            MemoryInit::Processed(segments) => {
                for (memory, offset, data) in segments.iter() {
                    self.module_initialize_memory_segment(builder, *memory, offset, *data)?;
                }
            }
        }
        match &self.translation.t_memory_init {
            TMemoryInit::Unprocessed(_) => unreachable!(),
            TMemoryInit::Processed(segments) => {
                for (memory, offset, data) in segments.iter() {
                    self.module_initialize_tmemory_segment(builder, *memory, offset, *data)?;
                }
            }
        }
        if let Some(i) = self.translation.start_func {
            self.module_start(builder, i)?;
        }
        Ok(())
    }

    /// Initializes all "complicated" globals in a module.
    ///
    /// This will translate the given constant expression and then initialize
    /// the global. Note that this translation is done with the global not
    /// initialized, meaning that GC barriers are slightly tweaked.
    fn module_initialize_global(
        &mut self,
        builder: &mut FunctionBuilder,
        global: DefinedGlobalIndex,
        expr: &ConstExpr,
    ) -> WasmResult<()> {
        let index = self.module.global_index(global);
        let val = self.translate_const_expr(builder, expr)?;
        self.emit_global_set(builder, index, val, false)
    }

    fn module_initialize_tglobal(
        &mut self,
        builder: &mut FunctionBuilder,
        global: DefinedTGlobalIndex,
        expr: &ConstExpr,
    ) -> WasmResult<()> {
        let index = self.module.tglobal_index(global);
        let val = self.translate_const_expr(builder, expr)?;
        self.translate_transaction_tglobal_startup_set(builder, index, val)
    }

    /// Initializes all passive element segments for a module.
    ///
    /// This will execute all constant expressions for all passive element
    /// segments and initialize all `ValRaw` storage on the host. This
    /// implements the semantics of how passive element segments are evaluated
    /// once in a wasm instance.
    fn module_initialize_passive_element(
        &mut self,
        builder: &mut FunctionBuilder,
        elem: PassiveElemIndex,
        exprs: &TableSegmentElements,
    ) -> WasmResult<()> {
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let libcall = self
            .builtin_functions
            .passive_elem_segment_base(builder.func);
        let idx = builder.ins().iconst(I32, i64::from(elem.as_u32()));
        let call = builder.ins().call(libcall, &[vmctx, idx]);
        let base = builder.func.dfg.first_result(call);

        match exprs {
            TableSegmentElements::Functions(indices) => {
                for (i, func) in indices.iter().enumerate() {
                    let func = self.translate_ref_func(builder.cursor(), *func)?;
                    let flags = self.element_segment_memflags(builder.func);
                    builder.ins().store(
                        flags,
                        func,
                        base,
                        i32::try_from(i.checked_mul(16).unwrap()).unwrap(),
                    );
                }
            }
            TableSegmentElements::Expressions { exprs, ty } => {
                for (i, expr) in exprs.iter().enumerate() {
                    let val = self.translate_const_expr(builder, expr)?;

                    let dst = builder
                        .ins()
                        .iadd_imm_s(base, i64::try_from(i.checked_mul(16).unwrap()).unwrap());
                    let flags = self.element_segment_memflags(builder.func);
                    match ty.heap_type.top() {
                        WasmHeapTopType::Extern | WasmHeapTopType::Any | WasmHeapTopType::Exn => {
                            gc::gc_compiler(self)?
                                .translate_init_gc_reference(self, builder, *ty, dst, val, flags)?;
                        }
                        WasmHeapTopType::Func | WasmHeapTopType::Cont => {
                            builder.ins().store(
                                flags,
                                val,
                                base,
                                i32::try_from(i.checked_mul(16).unwrap()).unwrap(),
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn module_initialize_passive_telement(
        &mut self,
        builder: &mut FunctionBuilder,
        elem: wasmtime_environ::PassiveTElemIndex,
        exprs: &TableSegmentElements,
    ) -> WasmResult<()> {
        let vmctx = self.vmctx_val(&mut builder.cursor());
        let libcall = self
            .builtin_functions
            .passive_telem_segment_base(builder.func);
        let idx = builder.ins().iconst(I32, i64::from(elem.as_u32()));
        let call = builder.ins().call(libcall, &[vmctx, idx]);
        let base = builder.func.dfg.first_result(call);
        let flags = self.element_segment_memflags(builder.func);

        match exprs {
            TableSegmentElements::Functions(indices) => {
                for (i, func) in indices.iter().enumerate() {
                    let func = self.translate_ref_func(builder.cursor(), *func)?;
                    builder.ins().store(
                        flags,
                        func,
                        base,
                        i32::try_from(i.checked_mul(16).unwrap()).unwrap(),
                    );
                }
            }
            TableSegmentElements::Expressions { exprs, ty } => {
                for (i, expr) in exprs.iter().enumerate() {
                    let val = self.translate_const_expr(builder, expr)?;
                    let dst = builder
                        .ins()
                        .iadd_imm_s(base, i64::try_from(i.checked_mul(16).unwrap()).unwrap());
                    match ty.heap_type.top() {
                        WasmHeapTopType::Extern | WasmHeapTopType::Any | WasmHeapTopType::Exn => {
                            let ty = WasmStorageType::Val(WasmValType::Ref(*ty));
                            gc::init_field_at_addr(self, builder, ty, dst, val)?;
                        }
                        WasmHeapTopType::Func | WasmHeapTopType::Cont => {
                            builder.ins().store(
                                flags,
                                val,
                                base,
                                i32::try_from(i.checked_mul(16).unwrap()).unwrap(),
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Initializes all tables with non-null initializers.
    ///
    /// This function will morally execute a `table.fill` for the specified
    /// defined table in this module for the result of the constant expression
    /// provided. Note that the fill operation is done on an initialized table
    /// which slightly alters the barriers emitted for GC types.
    fn module_initialize_table_with_fill(
        &mut self,
        builder: &mut FunctionBuilder,
        table: DefinedTableIndex,
        init: &ConstExpr,
    ) -> WasmResult<()> {
        let table = self.module.table_index(table);
        let ty = self.module.tables[table];
        let val = self.translate_const_expr(builder, init)?;
        let dst = builder.ins().iconst(index_type_to_ir_type(ty.idx_type), 0);
        let len = builder.ins().iconst(
            index_type_to_ir_type(ty.idx_type),
            ty.limits.min.cast_signed(),
        );
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .table_fill_per_element;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_fill(
            builder,
            CheckedEntity::Table {
                table,
                initialized: false,
            },
            dst,
            val,
            len,
        )?;
        self.post_translate_bulk_op(builder, fuel)
    }

    /// Executes initialization for an active element segment in a module.
    ///
    /// Note that this isn't done for "precomputed" tables which won't have
    /// initializers present. Additionally note that this doesn't use
    /// `table.init` because the element segment won't actually be present
    /// anywhere at runtime.
    fn module_initialize_table_with_segment(
        &mut self,
        builder: &mut FunctionBuilder,
        segment: &TableSegment,
    ) -> WasmResult<()> {
        let offset = self.translate_const_expr(builder, &segment.offset)?;
        let segment_len = builder.ins().iconst(
            index_type_to_ir_type(self.module.tables[segment.table_index].idx_type),
            i64::try_from(segment.elements.len()).unwrap(),
        );

        self.translate_entity_bounds_check(
            builder,
            CheckedEntity::Table {
                table: segment.table_index,
                initialized: true,
            },
            offset,
            segment_len,
        )?;
        let cost = self
            .tunables
            .operator_cost
            .variable()
            .table_init_per_element;
        let fuel = self.pre_translate_bulk_op(builder, segment_len, cost);

        // Re-use the `table.set` translation for making this a simple function
        // to define. That re-executes the bounds check which is a bit
        // inefficient, but can be optimized in the future.
        match &segment.elements {
            TableSegmentElements::Functions(indices) => {
                for (i, func) in indices.iter().enumerate() {
                    let func = self.translate_ref_func(builder.cursor(), *func)?;
                    let index = builder.ins().iadd_imm_s(offset, i64::try_from(i).unwrap());
                    self.translate_table_set(builder, segment.table_index, func, index)?;
                }
            }
            TableSegmentElements::Expressions { exprs, ty: _ } => {
                for (i, expr) in exprs.iter().enumerate() {
                    let val = self.translate_const_expr(builder, expr)?;
                    let index = builder.ins().iadd_imm_s(offset, i64::try_from(i).unwrap());
                    self.translate_table_set(builder, segment.table_index, val, index)?;
                }
            }
        }
        self.post_translate_bulk_op(builder, fuel)
    }

    fn module_initialize_ttable_with_fill(
        &mut self,
        builder: &mut FunctionBuilder,
        table: DefinedTTableIndex,
        init: &ConstExpr,
    ) -> WasmResult<()> {
        let table = self.module.ttable_index(table);
        let ty = self.module.ttables[table];
        let val = self.translate_const_expr(builder, init)?;
        let dst = builder.ins().iconst(index_type_to_ir_type(ty.idx_type), 0);
        let len = builder.ins().iconst(
            index_type_to_ir_type(ty.idx_type),
            ty.limits.min.cast_signed(),
        );
        self.translate_transaction_ttable_startup_fill(builder, table, dst, val, len)
    }

    fn module_initialize_ttable_with_segment(
        &mut self,
        builder: &mut FunctionBuilder,
        segment: &TTableSegment,
    ) -> WasmResult<()> {
        let offset = self.translate_const_expr(builder, &segment.offset)?;
        let segment_len = builder.ins().iconst(
            index_type_to_ir_type(self.module.ttables[segment.table_index].idx_type),
            i64::try_from(segment.elements.len()).unwrap(),
        );
        self.translate_transaction_ttable_startup_check_range(
            builder,
            segment.table_index,
            offset,
            segment_len,
        )?;
        match &segment.elements {
            TableSegmentElements::Functions(indices) => {
                for (i, func) in indices.iter().enumerate() {
                    let func = self.translate_ref_func(builder.cursor(), *func)?;
                    let index = builder.ins().iadd_imm_s(offset, i64::try_from(i).unwrap());
                    self.translate_transaction_ttable_startup_set(
                        builder,
                        segment.table_index,
                        func,
                        index,
                    )?;
                }
            }
            TableSegmentElements::Expressions { exprs, ty: _ } => {
                for (i, expr) in exprs.iter().enumerate() {
                    let val = self.translate_const_expr(builder, expr)?;
                    let index = builder.ins().iadd_imm_s(offset, i64::try_from(i).unwrap());
                    self.translate_transaction_ttable_startup_set(
                        builder,
                        segment.table_index,
                        val,
                        index,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Peform initialization of an active data segment in a module.
    fn module_initialize_memory_segment(
        &mut self,
        builder: &mut FunctionBuilder,
        memory: MemoryIndex,
        offset: &MemorySegmentOffset,
        data: RuntimeDataIndex,
    ) -> WasmResult<()> {
        let mut end = None;
        let offset = match offset {
            // This is a bit subtle, but the goal here is to make a dynamic
            // deduction to see if this initialization is actually necessary
            // based on state at runtime. With a static initializer the goal is
            // to enable CoW initialization at runtime, but not all hosts have
            // that configured or supported. If it's supported then we shouldn't
            // do anything here, but if it's unsupported then this must actually
            // execute initialization.
            //
            // The host already put the addresses of all data segments into the
            // `VMContext` during `VMContext::initialize_vmctx`, and this reads
            // out the base pointer. If it's null then the host doesn't actually
            // need initialization, so this is skipped, and otherwise it's the
            // actual base pointer that's going to be used.
            MemorySegmentOffset::Static(n) => {
                let current_block = builder.current_block().unwrap();
                let init_block = builder.create_block();
                let end_block = builder.create_block();
                end = Some(end_block);

                builder.ensure_inserted_block();
                builder.insert_block_after(init_block, current_block);
                builder.insert_block_after(end_block, init_block);

                let base = self.load_runtime_data_base(builder, data);
                let null = builder.ins().iconst(self.pointer_type(), 0);
                let is_null = builder.ins().icmp(IntCC::Equal, base, null);
                builder.ins().brif(is_null, end_block, &[], init_block, &[]);
                builder.switch_to_block(init_block);
                builder.seal_block(init_block);
                let ty = index_type_to_ir_type(self.module.memories[memory].idx_type);
                builder.ins().iconst(ty, n.cast_signed())
            }
            MemorySegmentOffset::Expr(expr) => self.translate_const_expr(builder, expr)?,
        };

        let len = self.load_runtime_data_length(builder, data);
        // Model the initialization here as a `memory.init`.
        let start = builder.ins().iconst(I32, 0);
        let cost = self.tunables.operator_cost.variable().memory_init_per_byte;
        let fuel = self.pre_translate_bulk_op(builder, len, cost);
        self.translate_entity_copy(builder, memory, data, offset, start, len)?;
        self.post_translate_bulk_op(builder, fuel)?;

        // Finalize control-flow for the `MemorySegmentOffset::Static` case
        // above.
        if let Some(end) = end {
            builder.ins().jump(end, &[]);
            builder.switch_to_block(end);
            builder.seal_block(end);
        }
        Ok(())
    }

    fn module_initialize_tmemory_segment(
        &mut self,
        builder: &mut FunctionBuilder,
        memory: TMemoryIndex,
        offset: &MemorySegmentOffset,
        data: RuntimeTDataIndex,
    ) -> WasmResult<()> {
        let offset = match offset {
            MemorySegmentOffset::Static(n) => {
                let ty = index_type_to_ir_type(self.module.tmemories[memory].idx_type);
                builder.ins().iconst(ty, n.cast_signed())
            }
            MemorySegmentOffset::Expr(expr) => self.translate_const_expr(builder, expr)?,
        };
        let runtime = self.module.runtime_tdata_index(data);
        let len = self.load_runtime_data_length(builder, runtime);
        self.translate_transaction_tmemory_static_init(builder, memory, offset, data, len)
    }

    /// Translates the final step of module initialization, executing the
    /// `start` function.
    fn module_start(&mut self, builder: &mut FunctionBuilder, func: FuncIndex) -> WasmResult<()> {
        // Manuall manage fuel around the call as the `Call` opcode does for
        // normal wasm to ensure that it's correctly accounted for.
        if self.tunables.consume_fuel {
            self.fuel_consumed += self.tunables.operator_cost.cost(&Operator::Call {
                function_index: func.as_u32(),
            });
            self.fuel_increment_var(builder);
            self.fuel_save_from_var(builder);
        }
        let ty = self.module.functions[func]
            .signature
            .unwrap_module_type_index();
        let sig_ref = self.get_or_create_interned_sig_ref(builder.func, ty);
        match self.translate_call(builder, Default::default(), func, sig_ref, &[])? {
            Reachability::Reachable(_) => {}
            Reachability::Unreachable => return Ok(()),
        }
        if self.tunables.consume_fuel {
            self.fuel_load_into_var(builder);
        }
        Ok(())
    }

    /// Helper function to evaluate `expr` into a value.
    ///
    /// This primarily reuses all the `translate_*` functions elsewhere on this
    /// builder toe deduplicate implementation details.
    fn translate_const_expr(
        &mut self,
        builder: &mut FunctionBuilder,
        expr: &ConstExpr,
    ) -> WasmResult<ir::Value> {
        let mut stack = Vec::new();
        for op in expr.ops() {
            if self.tunables.consume_fuel {
                self.fuel_consumed += self.tunables.operator_cost.cost(&op.to_operator());
            }
            match op {
                ConstOp::I32Const(i) => {
                    stack.push(builder.ins().iconst(I32, i64::from(*i)));
                }
                ConstOp::I64Const(i) => {
                    stack.push(builder.ins().iconst(I64, *i));
                }
                ConstOp::F32Const(i) => {
                    stack.push(builder.ins().f32const(Ieee32::with_bits(*i)));
                }
                ConstOp::F64Const(i) => {
                    stack.push(builder.ins().f64const(Ieee64::with_bits(*i)));
                }
                ConstOp::V128Const(i) => {
                    let data = i.to_le_bytes().to_vec().into();
                    let handle = builder.func.dfg.constants.insert(data);
                    stack.push(builder.ins().vconst(ir::types::I8X16, handle));
                }
                ConstOp::GlobalGet(i) => {
                    stack.push(self.translate_global_get(builder, *i)?);
                }
                ConstOp::TGlobalGet(i) => {
                    stack.push(self.translate_transaction_tglobal_get(builder, *i)?);
                }
                ConstOp::RefI31 => {
                    let val = stack.pop().unwrap();
                    stack.push(self.translate_ref_i31(builder.cursor(), val)?);
                }
                ConstOp::TRefI31 => {
                    let val = stack.pop().unwrap();
                    let raw = self.translate_ref_i31(builder.cursor(), val)?;
                    let raw = if self.tunables.uses_persistent_offset() {
                        builder.ins().uextend(I64, raw)
                    } else {
                        raw
                    };
                    stack.push(raw);
                }
                ConstOp::TRefNull(ty) => {
                    let raw = if self.tunables.uses_persistent_offset()
                        && ty.top() == WasmHeapTopType::Any
                    {
                        builder.ins().iconst(I64, 0)
                    } else {
                        self.translate_ref_null(builder.cursor(), *ty)?
                    };
                    stack.push(raw);
                }
                ConstOp::RefNull(ty) => {
                    stack.push(self.translate_ref_null(builder.cursor(), *ty)?);
                }
                ConstOp::RefFunc(i) | ConstOp::TRefFunc(i) => {
                    stack.push(self.translate_ref_func(builder.cursor(), *i)?);
                }
                ConstOp::I32Add | ConstOp::I64Add => {
                    let b = stack.pop().unwrap();
                    let a = stack.pop().unwrap();
                    stack.push(builder.ins().iadd(a, b));
                }
                ConstOp::I32Sub | ConstOp::I64Sub => {
                    let b = stack.pop().unwrap();
                    let a = stack.pop().unwrap();
                    stack.push(builder.ins().isub(a, b));
                }
                ConstOp::I32Mul | ConstOp::I64Mul => {
                    let b = stack.pop().unwrap();
                    let a = stack.pop().unwrap();
                    stack.push(builder.ins().imul(a, b));
                }
                ConstOp::StructNew { struct_type_index } => {
                    let arity = self.struct_fields_len(*struct_type_index)?;
                    let fields = stack.drain(stack.len() - arity..).collect::<_>();
                    stack.push(self.translate_struct_new(builder, *struct_type_index, fields)?);
                }
                ConstOp::StructNewDefault { struct_type_index } => {
                    stack.push(self.translate_struct_new_default(builder, *struct_type_index)?);
                }
                ConstOp::TStructNew { struct_type_index } => {
                    let arity = self.struct_fields_len(*struct_type_index)?;
                    let fields = stack
                        .drain(stack.len() - arity..)
                        .collect::<StructFieldsVec>();
                    let struct_ref = self.translate_transaction_tstruct_static_record_new(
                        builder,
                        *struct_type_index,
                        &fields,
                    )?;
                    stack.push(struct_ref);
                }
                ConstOp::TStructNewDefault { struct_type_index } => {
                    let field_types = self.transaction_struct_field_types(*struct_type_index)?;
                    let fields = field_types
                        .iter()
                        .map(|ty| self.transaction_default_field_value(builder, ty))
                        .collect::<WasmResult<StructFieldsVec>>()?;
                    let struct_ref = self.translate_transaction_tstruct_static_record_new(
                        builder,
                        *struct_type_index,
                        &fields,
                    )?;
                    stack.push(struct_ref);
                }
                ConstOp::ArrayNew { array_type_index } => {
                    let len = stack.pop().unwrap();
                    let elem = stack.pop().unwrap();
                    stack.push(self.translate_array_new(builder, *array_type_index, elem, len)?);
                }
                ConstOp::ArrayNewDefault { array_type_index } => {
                    let len = stack.pop().unwrap();
                    stack.push(self.translate_array_new_default(
                        builder,
                        *array_type_index,
                        len,
                    )?);
                }
                ConstOp::ArrayNewFixed {
                    array_type_index,
                    array_size,
                } => {
                    let array_size = usize::try_from(*array_size).unwrap();
                    let elems = stack.drain(stack.len() - array_size..).collect::<Vec<_>>();
                    stack.push(self.translate_array_new_fixed(
                        builder,
                        *array_type_index,
                        &elems,
                    )?);
                }
                ConstOp::TArrayNew { array_type_index } => {
                    let len = stack.pop().unwrap();
                    let elem = stack.pop().unwrap();
                    let elem_ty = self.transaction_array_element_type(*array_type_index)?;
                    let array_ref = self.translate_transaction_tarray_static_record_new(
                        builder,
                        *array_type_index,
                        elem_ty,
                        elem,
                        len,
                    )?;
                    stack.push(array_ref);
                }
                ConstOp::TArrayNewDefault { array_type_index } => {
                    let len = stack.pop().unwrap();
                    let elem_ty = self.transaction_array_element_type(*array_type_index)?;
                    let elem = self.transaction_default_field_value(builder, &elem_ty)?;
                    let array_ref = self.translate_transaction_tarray_static_record_new(
                        builder,
                        *array_type_index,
                        elem_ty,
                        elem,
                        len,
                    )?;
                    stack.push(array_ref);
                }
                ConstOp::TArrayNewFixed {
                    array_type_index,
                    array_size,
                } => {
                    let array_size = usize::try_from(*array_size).unwrap();
                    let elems = stack.drain(stack.len() - array_size..).collect::<Vec<_>>();
                    let array_ref = self.translate_transaction_tarray_static_fixed_record_new(
                        builder,
                        *array_type_index,
                        &elems,
                    )?;
                    stack.push(array_ref);
                }
                ConstOp::ExternConvertAny => {}
                ConstOp::AnyConvertExtern => {}
            }
        }
        let ret = stack.pop().unwrap();
        assert!(stack.is_empty());
        Ok(ret)
    }
}

// Helper function to convert an `IndexType` to an `ir::Type`.
//
// Implementing From/Into trait for `IndexType` or `ir::Type` would
// introduce an extra dependency between `wasmtime_types` and `cranelift_codegen`.
fn index_type_to_ir_type(index_type: IndexType) -> ir::Type {
    match index_type {
        IndexType::I32 => I32,
        IndexType::I64 => I64,
    }
}

fn cast_index_value_to_i64(pos: &mut FuncCursor<'_>, value: ir::Value) -> ir::Value {
    match pos.func.dfg.value_type(value) {
        I32 => pos.ins().uextend(I64, value),
        I64 => value,
        ty => unreachable!("wasm table index value has unexpected type {ty}"),
    }
}

/// Deferred bookkeeping for a "large" bulk operation, produced by
/// [`FuncEnvironment::pre_translate_bulk_op`] and consumed by
/// [`FuncEnvironment::post_translate_bulk_op`] once the operation has completed
/// successfully.
///
/// Its presence means a fuel/epoch check must be emitted _after_ the operation
/// rather than before it. Deferring the check means a bulk op that traps or
/// fails is not retroactively billed as running out of fuel; instead a
/// successful op that exhausts the budget is discovered by the check that
/// immediately follows it. The [`DeferredBulkOpCheck::Fuel`] variant
/// additionally carries the size-proportional fuel to charge on success.
#[must_use = "DeferredBulkOpCheck must be passed to post_translate_bulk_op"]
struct DeferredBulkOp {
    /// The number of units (bytes/elements/pages) operated on.
    units: DeferredBulkUnits,
    /// The per-unit fuel cost.
    cost_per_unit: u8,
}

enum DeferredBulkUnits {
    /// A statically-known unit count, already clamped to `i64`.
    Const(i64),
    /// A runtime unit count held in an `ir::Value`.
    Runtime(ir::Value),
}

/// Operations to [`FuncEnvironment::raw_bulk_memory_operation`].
#[derive(Clone)]
enum BulkOp {
    /// A `memory.copy` operation, copying memory from `src` to `dst`.
    ///
    /// All of `dst`, `src`, and `len` must be pre-validated and inbounds. All
    /// must have type `env.pointer_type()`. `const_len`, when set, is the
    /// statically-known byte length (from a constant wasm length); the inline
    /// fast path in `raw_bulk_memory_operation` uses it to expand small copies.
    ///
    /// `src_entity`/`dst_entity` are the source and destination entities,
    /// carried so that the inline fast path can tag its loads/stores with each
    /// entity's alias region (the per-memory or GC-heap region); otherwise a
    /// region-less inline load could be forwarded a stale value across an
    /// intervening region-tagged store to the same address. They are unused on
    /// the libcall path.
    MemoryCopy {
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
        const_len: Option<u64>,
        src_entity: CheckedEntity,
        dst_entity: CheckedEntity,
    },

    /// A `memory.fill` operation, setting all bytes of `dst` to `val`.
    ///
    /// Both of `dst` and `len` must be pre-validated and inbounds. Both must
    /// have type `env.pointer_type()`.
    ///
    /// The `val` field must have type `I32`.
    MemoryFill {
        dst: ir::Value,
        val: ir::Value,
        len: ir::Value,
    },
}

/// A list of entities which can participate in various kinds of bulk operations
/// in wasm.
///
/// These entities are used in `{table,array,memory}.{copy,fill}`, for example,
/// as well as all the other matrix permutations of src/dst/etc. This is here
/// and used as a helper type to help deduplicate various checks around
/// modifications of these entities.
#[derive(Copy, Clone)]
enum CheckedEntity {
    /// A WebAssembly linear memory.
    Memory(MemoryIndex),
    /// A WebAssembly table.
    Table {
        /// The index of the table that's being accessed.
        table: TableIndex,
        /// Whether or not this table has been initialized yet.
        initialized: bool,
    },
    /// A WebAssembly data segment loaded in chunks of `element_size` bytes.
    ///
    /// For `memory.init` this will have `element_size = 1`, but for
    /// `array.init_data` for an `i16` array this'll have `element_size = 2` for
    /// example.
    Data {
        /// The data segment being accessed.
        segment: DataIndex,
        /// The element size of the data segment being accessed, e.g. one byte
        /// or possibly more for array initialization.
        element_size: u32,
    },
    /// A refinement of `Data` above which uses a `RuntimeDataIndex`.
    ///
    /// This isn't reachable from core wasm but is used during module
    /// startup.
    RuntimeData(RuntimeDataIndex),
    /// A WebAssembly passive element segment.
    Elem(ElemIndex),
    /// An `arrayref` with the specified type.
    Array {
        /// The type of this array.
        ty: ModuleInternedTypeIndex,
        /// The `(ref array)` value.
        array: ir::Value,
        /// Whether or not this array is initialized already. For example this
        /// is `false` during `array.new_*` instructions.
        initialized: bool,
    },
}

impl From<MemoryIndex> for CheckedEntity {
    fn from(memory_index: MemoryIndex) -> Self {
        CheckedEntity::Memory(memory_index)
    }
}

impl From<RuntimeDataIndex> for CheckedEntity {
    fn from(runtime_data_index: RuntimeDataIndex) -> Self {
        CheckedEntity::RuntimeData(runtime_data_index)
    }
}

impl CheckedEntity {
    /// Returns the type that's used to index this entity.
    fn index_type(&self, env: &FuncEnvironment) -> IndexType {
        match *self {
            CheckedEntity::Memory(i) => env.memory(i).idx_type,
            CheckedEntity::Table { table, .. } => env.table(table).idx_type,
            CheckedEntity::Data { .. }
            | CheckedEntity::Array { .. }
            | CheckedEntity::Elem(_)
            | CheckedEntity::RuntimeData(_) => IndexType::I32,
        }
    }

    /// Returns the size, in bytes, of an element in this entity.
    fn element_size(
        &self,
        env: &mut FuncEnvironment<'_>,
        func: &mut ir::Function,
    ) -> WasmResult<u32> {
        Ok(match *self {
            CheckedEntity::Memory(_) | CheckedEntity::RuntimeData(_) => 1,
            CheckedEntity::Data { element_size, .. } => element_size,
            CheckedEntity::Table { table, .. } => env.get_or_create_table(func, table).element_size,
            CheckedEntity::Array { ty, .. } => env.array_layout(ty)?.elem_size,
            CheckedEntity::Elem(_) => 16,
        })
    }

    /// Returns the WebAssembly type that's stored within this entity.
    fn storage_type(&self, env: &mut FuncEnvironment<'_>) -> WasmStorageType {
        match *self {
            CheckedEntity::Memory(_)
            | CheckedEntity::Data {
                element_size: 1, ..
            }
            | CheckedEntity::RuntimeData(_) => WasmStorageType::I8,
            CheckedEntity::Table { table, .. } => {
                WasmStorageType::Val(WasmValType::Ref(env.table(table).ref_type))
            }
            CheckedEntity::Array { ty, .. } => {
                let array_ty = env.types.unwrap_array(ty).unwrap();
                array_ty.0.element_type
            }
            // not used at this time.
            CheckedEntity::Data { .. } | CheckedEntity::Elem(_) => unreachable!(),
        }
    }

    /// Returns the trap code to use when an index into this entity is out-of-bounds.
    fn oob_trap_code(&self) -> ir::TrapCode {
        match self {
            CheckedEntity::Memory(_)
            | CheckedEntity::Data { .. }
            | CheckedEntity::RuntimeData(_) => ir::TrapCode::HEAP_OUT_OF_BOUNDS,
            CheckedEntity::Table { .. } | CheckedEntity::Elem(_) => TRAP_TABLE_OUT_OF_BOUNDS,
            CheckedEntity::Array { .. } => TRAP_ARRAY_OUT_OF_BOUNDS,
        }
    }

    /// Returns whether it's safe to use `memset` on this entity for candidate
    /// bit patterns.
    fn allows_memset(&self, env: &FuncEnvironment) -> bool {
        match self {
            CheckedEntity::Memory(_)
            | CheckedEntity::Data { .. }
            | CheckedEntity::RuntimeData(_) => true,
            CheckedEntity::Array { ty, .. } => {
                let array_ty = env.types.unwrap_array(*ty).unwrap();
                // Most GC references need barriers, funcrefs need intern-ing,
                // etc. Disallow memset on all reference types.
                !matches!(
                    array_ty.0.element_type,
                    WasmStorageType::Val(WasmValType::Ref(_))
                )
            }
            CheckedEntity::Elem(_) => false,
            // Tables that are lazily initialized can't be memset because the
            // initialized bit needs to be set when storing values.
            CheckedEntity::Table { .. } => !env.tunables.table_lazy_init,
        }
    }
}
