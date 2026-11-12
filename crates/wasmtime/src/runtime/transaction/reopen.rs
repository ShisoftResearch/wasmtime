use crate::prelude::*;
use crate::runtime::store::InstanceId;
use crate::{Engine, Module, TransactionModuleNamespace, TransactionPersistentCollector};
use alloc::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use wasmtime_environ::VMSharedTypeIndex;
use wasmtime_environ::{
    EngineOrModuleTypeIndex, WasmCompositeInnerType, WasmStorageType, WasmValType,
};

use super::type_layout::TypeLayoutId;
use super::wasmtime_layout::{
    persistent_layout_for_wasmtime_array_type, persistent_layout_for_wasmtime_struct_type,
};
use super::{ObjectTable, PERSISTENT_OBJECT_ABI_SLOT_SIZE, WasmtimePersistentFieldLayout};

#[cfg(feature = "transaction-address-offset")]
const MANIFEST_MAGIC: &[u8] = b"wasmtime-transaction-module-v5-offset-chain64\0";
#[cfg(not(feature = "transaction-address-offset"))]
const MANIFEST_MAGIC: &[u8] = b"wasmtime-transaction-module-v4-object-table\0";
const MODULE_LAYOUT_ID_BASE: u32 = 0x4000_0000;

pub(crate) fn module_fingerprint_bytes(bytecode: &[u8]) -> u64 {
    let mut fingerprint = 0xcbf2_9ce4_8422_2325u64;
    for byte in b"shisoft-transaction-module-v2"
        .iter()
        .chain([2].iter())
        .chain(bytecode)
    {
        fingerprint ^= u64::from(*byte);
        fingerprint = fingerprint.wrapping_mul(0x0000_0001_0000_01b3);
    }
    fingerprint
}

#[derive(Debug)]
pub(crate) struct CheckedModule {
    wasm: Vec<u8>,
    pub(crate) collector: TransactionPersistentCollector,
    pub(crate) instance: Option<InstanceId>,
    pub(crate) ready: bool,
}

impl CheckedModule {
    pub(crate) fn new(
        engine: &Engine,
        module: &Module,
        collector: TransactionPersistentCollector,
    ) -> Result<Self> {
        collector.validate()?;
        ensure!(
            Engine::same(engine, module.engine()),
            "cross-engine persistent module"
        );
        ensure!(
            module.env_module().ttables.is_empty(),
            "checked module storage does not support transactional tables"
        );
        ensure!(
            module.env_module().num_imported_tglobals == 0,
            "checked module storage does not support imported transactional roots"
        );
        for (_, global) in module
            .env_module()
            .tglobals
            .iter()
            .filter(|(_, global)| global.persistent)
        {
            ensure!(
                matches!(global.wasm_ty, WasmValType::Ref(ty)
                    if ty.is_transactional_ref()
                        && (ty.heap_type.top() == wasmtime_environ::WasmHeapTopType::Any
                            || (ty.nullable
                                && ty.heap_type.top() == wasmtime_environ::WasmHeapTopType::Extern))),
                "checked module storage currently supports only transactional object roots"
            );
        }
        let wasm = module
            .wasm_bytecode()
            .context("checked module storage requires retained Wasm bytecode; enable Config::retain_wasm_bytecode(true)")?
            .to_vec();
        Ok(Self {
            wasm,
            collector,
            instance: None,
            ready: false,
        })
    }

    pub(crate) fn namespace(&self) -> TransactionModuleNamespace {
        TransactionModuleNamespace::new(module_fingerprint_bytes(&self.wasm))
    }

    pub(crate) fn validated_storage_paths(
        memory_path: &Path,
        log_path: &Path,
    ) -> Result<(PathBuf, PathBuf)> {
        let resolve = |path: &Path| -> Result<PathBuf> {
            match std::fs::symlink_metadata(path) {
                Ok(metadata) => {
                    ensure!(
                        !metadata.file_type().is_symlink(),
                        "transaction storage paths cannot be symbolic links"
                    );
                    ensure!(
                        metadata.is_file(),
                        "transaction storage path must name a regular file"
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("invalid storage path {}", path.display()));
                }
            }
            ensure!(
                !path.as_os_str().is_empty(),
                "transaction storage path cannot be empty"
            );
            if path.exists() {
                return std::fs::canonicalize(path)
                    .with_context(|| format!("invalid storage path {}", path.display()));
            }
            let name = path
                .file_name()
                .context("transaction storage path must name a file")?;
            let parent = path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            Ok(std::fs::canonicalize(parent)
                .with_context(|| format!("invalid storage parent {}", parent.display()))?
                .join(name))
        };
        let memory = resolve(memory_path)?;
        let log = resolve(log_path)?;
        let manifest = resolve(&Self::manifest_path(log_path))?;
        ensure!(
            memory != log && memory != manifest && log != manifest,
            "transaction storage paths must be distinct"
        );
        Ok((memory, log))
    }

    fn manifest_path(log_path: &Path) -> PathBuf {
        let mut path = log_path.as_os_str().to_os_string();
        path.push(".module");
        PathBuf::from(path)
    }

    pub(crate) fn create_manifest(&self, log_path: &Path) -> Result<()> {
        let path = Self::manifest_path(log_path);
        let mut manifest = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("failed to create module manifest {}", path.display()))?;
        manifest.write_all(MANIFEST_MAGIC)?;
        manifest.write_all(&[self.collector.recovery_format()])?;
        manifest.write_all(&self.wasm)?;
        manifest.sync_all()?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    }

    pub(crate) fn verify_manifest(&self, log_path: &Path) -> Result<()> {
        let path = Self::manifest_path(log_path);
        let manifest = std::fs::read(&path)
            .with_context(|| format!("failed to read module manifest {}", path.display()))?;
        let (&format, wasm) = manifest
            .strip_prefix(MANIFEST_MAGIC)
            .and_then(<[u8]>::split_first)
            .context("invalid persistent module manifest")?;
        let expected = self.collector.recovery_format();
        ensure!(
            format == expected,
            "persistent GC recovery format mismatch: storage uses {format}, selected collector {:?} requires {expected}",
            self.collector
        );
        ensure!(wasm == self.wasm, "persistent module fingerprint mismatch");
        Ok(())
    }

    pub(crate) fn check_instantiation(
        &self,
        module: &Module,
        namespace: Option<TransactionModuleNamespace>,
    ) -> Result<()> {
        ensure!(
            self.ready,
            "transaction storage setup did not complete; discard the store"
        );
        ensure!(
            self.instance.is_none(),
            "checked storage supports one module instance per store"
        );
        ensure!(
            module.wasm_bytecode() == Some(self.wasm.as_slice()),
            "persistent module fingerprint mismatch"
        );
        let namespace =
            namespace.context("checked storage requires a transaction module namespace")?;
        ensure!(
            namespace.get() == module_fingerprint_bytes(&self.wasm),
            "persistent module namespace mismatch"
        );
        Ok(())
    }
}

pub(crate) fn bind_module_types(
    object_table: &mut ObjectTable,
    module: &Module,
    instance: InstanceId,
) -> Result<BTreeMap<VMSharedTypeIndex, TypeLayoutId>> {
    let namespace = instance
        .as_u32()
        .checked_add(1)
        .context("checked module instance namespace overflow")?;
    let mut runtime_layouts = BTreeMap::new();
    let mut module_layouts = BTreeMap::new();
    for (index, ty) in module.env_module().types.iter() {
        let runtime = match *ty {
            EngineOrModuleTypeIndex::Engine(runtime) => runtime,
            EngineOrModuleTypeIndex::Module(index) => module
                .signatures()
                .shared_type(index)
                .context("checked module type is not registered")?,
            EngineOrModuleTypeIndex::RecGroup(_) => {
                bail!("unexpected recgroup-relative module type")
            }
        };
        let subtype = module
            .engine()
            .signatures()
            .borrow(runtime)
            .context("checked module runtime type is not registered")?;
        let candidate = TypeLayoutId::new(
            MODULE_LAYOUT_ID_BASE
                .checked_add(index.as_u32())
                .context("checked module persistent type id overflow")?,
        )
        .context("checked module persistent type id cannot be zero")?;
        let id = runtime_layouts.get(&runtime).copied().unwrap_or(candidate);
        let traces = |ty: WasmStorageType| matches!(ty, WasmStorageType::Val(WasmValType::Ref(_)));
        let layout = match &subtype.composite_type.inner {
            WasmCompositeInnerType::Struct(ty) => {
                let fields = ty
                    .fields
                    .iter()
                    .enumerate()
                    .map(|(index, field)| {
                        let field_index = u32::try_from(index)?;
                        Ok(WasmtimePersistentFieldLayout {
                            field_index,
                            field_offset: field_index
                                .checked_mul(PERSISTENT_OBJECT_ABI_SLOT_SIZE)
                                .context("checked struct layout size overflow")?,
                            value_size: PERSISTENT_OBJECT_ABI_SLOT_SIZE,
                            is_object_ref: traces(field.element_type),
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let body_size = u32::try_from(fields.len())?
                    .checked_mul(PERSISTENT_OBJECT_ABI_SLOT_SIZE)
                    .context("checked struct layout size overflow")?;
                persistent_layout_for_wasmtime_struct_type(id, body_size, &fields)?
            }
            WasmCompositeInnerType::Array(ty) => persistent_layout_for_wasmtime_array_type(
                id,
                PERSISTENT_OBJECT_ABI_SLOT_SIZE,
                traces(ty.0.element_type),
            ),
            _ => continue,
        };
        object_table.register_type_layout(layout)?;
        runtime_layouts.insert(runtime, id);
        module_layouts.insert((namespace, index.as_u32()), id);
        module_layouts.insert((0, runtime.bits()), id);
    }
    for slot in object_table.slots.iter_mut().flatten() {
        if slot.persistent
            && matches!(
                slot.kind,
                super::ObjectKind::Struct | super::ObjectKind::Array
            )
        {
            slot.runtime_type_index = Some(
                runtime_layouts
                    .iter()
                    .find_map(|(runtime, id)| (id.get() == slot.type_layout_id).then_some(*runtime))
                    .context("recovered object type does not belong to the checked module")?,
            );
        }
    }
    object_table.checked_module_layouts = runtime_layouts.clone();
    object_table.checked_module_type_indices = module_layouts;
    Ok(runtime_layouts)
}
