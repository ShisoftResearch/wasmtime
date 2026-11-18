use crate::prelude::*;
use crate::runtime::store::InstanceId;
use crate::{
    Engine, Module, TransactionLoggingScheme, TransactionModuleNamespace,
    TransactionPersistentCollector,
};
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
const MANIFEST_MAGIC: &[u8] = b"wasmtime-transaction-module-v7-offset-chain64-health\0";
#[cfg(not(feature = "transaction-address-offset"))]
const MANIFEST_MAGIC: &[u8] = b"wasmtime-transaction-module-v6-object-table-health\0";
/// Byte offset of the recovery-format byte (collector format in bits 0-3,
/// logging scheme in bits 4-5): after the magic and the backend tag.
#[cfg(test)]
pub(crate) const MANIFEST_FORMAT_OFFSET: usize = MANIFEST_MAGIC.len() + 1;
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
    pub(crate) storage_backend: super::storage::PersistentStorageBackend,
    pub(crate) instance: Option<InstanceId>,
    pub(crate) ready: bool,
}

impl CheckedModule {
    /// Manifest recovery-format byte: the collector's format in bits 0-3 and
    /// the compiled logging scheme in bits 4-5 (zero for `Zero`, so existing
    /// manifests stay valid and new Zero manifests are byte-identical).
    pub(crate) fn manifest_format(&self) -> u8 {
        self.collector.recovery_format()
            | <super::SelectedLoggingScheme as super::LoggingScheme>::MANIFEST_BITS
    }

    pub(crate) fn new(
        engine: &Engine,
        module: &Module,
        collector: TransactionPersistentCollector,
    ) -> Result<Self> {
        Self::with_storage_backend(
            engine,
            module,
            collector,
            super::storage::PersistentStorageBackend::FileBacked,
        )
    }

    pub(crate) fn with_storage_backend(
        engine: &Engine,
        module: &Module,
        collector: TransactionPersistentCollector,
        storage_backend: super::storage::PersistentStorageBackend,
    ) -> Result<Self> {
        storage_backend.validate_available()?;
        collector.validate()?;
        <super::SelectedLoggingScheme as super::LoggingScheme>::validate_components(
            super::TransactionBuildComponents::compiled(),
            Some(collector),
        )?;
        ensure!(
            storage_backend == super::storage::PersistentStorageBackend::FileBacked
                || module.env_module().tmemories.is_empty(),
            "native persistent object storage does not support transactional linear memory"
        );
        ensure!(
            Engine::same(engine, module.engine()),
            "cross-engine persistent module"
        );
        // Persistent-offset commits must inventory the live Wasm frames, and
        // guest-debug instrumentation changes the frame slot layout in a way
        // the stack-map inventory cannot describe. Reject at the storage
        // boundary rather than failing at the first commit.
        #[cfg(feature = "transaction-address-offset")]
        ensure!(
            !engine.tunables().debug_guest,
            "transaction-address-offset storage cannot be used with Config::guest_debug: \
             stack roots cannot inventory guest-debug frame slots"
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
            storage_backend,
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
        // Capture once, before creating even the manifest. A missing CXL health
        // counter must not leave a new file or manufacture a baseline on reopen.
        let identity = self.storage_backend.create_recovery_identity(log_path)?;
        let identity_len =
            u32::try_from(identity.len()).context("persistent recovery identity is too large")?;
        let path = Self::manifest_path(log_path);
        let mut manifest = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("failed to create module manifest {}", path.display()))?;
        manifest.write_all(MANIFEST_MAGIC)?;
        manifest.write_all(&[self.storage_backend.tag(), self.manifest_format()])?;
        manifest.write_all(&identity_len.to_le_bytes())?;
        manifest.write_all(&identity)?;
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
        self.verify_manifest_image(&manifest, |identity| {
            self.storage_backend
                .verify_recovery_identity(log_path, identity)
        })
    }

    // Pure manifest validation shared by the real backend verifier and parser
    // tests. Production always supplies the selected backend's strict verifier;
    // no test health source is installed in a runtime or storage backend.
    fn verify_manifest_image(
        &self,
        manifest: &[u8],
        verify_identity: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let (&backend, payload) = manifest
            .strip_prefix(MANIFEST_MAGIC)
            .and_then(<[u8]>::split_first)
            .context("invalid persistent module manifest")?;
        ensure!(
            backend == self.storage_backend.tag(),
            "persistent storage backend mismatch: storage uses {backend}, selected backend {:?}",
            self.storage_backend
        );
        let (&format, payload) = payload
            .split_first()
            .context("invalid persistent module manifest")?;
        let logging = <super::SelectedLoggingScheme as super::LoggingScheme>::KIND;
        let stored_logging = TransactionLoggingScheme::from_manifest_bits(format)?;
        ensure!(
            stored_logging == logging,
            "persistent logging scheme mismatch: storage uses {stored_logging:?}, this build uses {logging:?}"
        );
        let format = format & !TransactionLoggingScheme::MANIFEST_MASK;
        let expected = self.collector.recovery_format();
        ensure!(
            format == expected,
            "persistent GC recovery format mismatch: storage uses {format}, selected collector {:?} requires {expected}",
            self.collector
        );
        let length = payload
            .get(..4)
            .context("truncated persistent recovery identity length")?;
        let length = usize::try_from(u32::from_le_bytes(length.try_into().unwrap()))
            .context("persistent recovery identity length overflow")?;
        let payload = &payload[4..];
        let identity = payload
            .get(..length)
            .context("truncated persistent recovery identity")?;
        let wasm = &payload[length..];
        ensure!(wasm == self.wasm, "persistent module fingerprint mismatch");
        // Backend type and manifest/module structure have already been checked.
        // Health verification is read-only and must succeed before any log open,
        // repair, pending-cohort adoption, or transition to ready.
        verify_identity(identity)?;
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

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use crate::runtime::transaction::storage::PersistentStorageBackend;

    fn checked() -> CheckedModule {
        // A parser fixture only: no fake health implementation or mapped backend.
        CheckedModule {
            wasm: b"exact-wasm-fixture".to_vec(),
            collector: TransactionPersistentCollector::default(),
            storage_backend: PersistentStorageBackend::CxlPmem,
            instance: None,
            ready: false,
        }
    }
    fn image(checked: &CheckedModule, baseline: &[u8]) -> Vec<u8> {
        let mut bytes = MANIFEST_MAGIC.to_vec();
        bytes.extend([
            checked.storage_backend.tag(),
            checked.manifest_format(),
        ]);
        bytes.extend(u32::try_from(baseline.len()).unwrap().to_le_bytes());
        bytes.extend(baseline);
        bytes.extend(&checked.wasm);
        bytes
    }
    #[test]
    fn recovery_identity_lengths_and_module_binding_reject_before_health() {
        let checked = checked();
        let valid = image(&checked, b"saved-device-and-counts");
        let length_at = MANIFEST_MAGIC.len() + 2;
        let mut cases = Vec::new();
        cases.push(valid[..length_at + 3].to_vec());
        let mut too_long = valid.clone();
        too_long[length_at..length_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        cases.push(too_long);
        let mut too_short = valid.clone();
        too_short[length_at..length_at + 4].copy_from_slice(&0u32.to_le_bytes());
        cases.push(too_short);
        let mut truncated = valid.clone();
        truncated.pop();
        cases.push(truncated);
        for bytes in cases {
            assert!(
                checked
                    .verify_manifest_image(&bytes, |_| panic!(
                        "invalid manifest reached health query"
                    ))
                    .is_err()
            );
        }
        assert!(!checked.ready);
    }
    #[test]
    fn backend_mismatch_rejects_before_health_even_with_unusable_identity() {
        let checked = checked();
        let mut bytes = image(&checked, &[]);
        bytes[MANIFEST_MAGIC.len()] = PersistentStorageBackend::FileBacked.tag();
        let error = checked
            .verify_manifest_image(&bytes, |_| panic!("wrong backend reached health query"))
            .unwrap_err();
        assert!(error.to_string().contains("storage backend mismatch"));
    }
    #[test]
    fn saved_baseline_is_forwarded_unchanged_and_health_errors_are_fail_closed() {
        let checked = checked();
        let baseline = b"namespace-uuid/device-ids/dsc=7";
        let bytes = image(&checked, baseline);
        let original = bytes.clone();
        checked
            .verify_manifest_image(&bytes, |saved| {
                ensure!(saved == baseline, "saved recovery identity changed");
                Ok(())
            })
            .unwrap();
        // Exercise the manifest/health boundary. Actual DSC decoding and device
        // comparison are tested by the native topology owner, not faked here.
        for failure in ["dirty shutdown count changed", "health count unavailable"] {
            let error = checked
                .verify_manifest_image(&bytes, |saved| {
                    assert_eq!(saved, baseline);
                    bail!("{failure}")
                })
                .unwrap_err();
            assert!(error.to_string().contains(failure));
            assert_eq!(bytes, original);
            assert!(!checked.ready);
        }
    }
}
