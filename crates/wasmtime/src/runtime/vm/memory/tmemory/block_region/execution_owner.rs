//! Process-local execution ownership of actual storage backings.
//!
//! Runtime state and outstanding source leases retain this token. Duplicated
//! file descriptors keep identities alive without retaining fixed mmap windows.
//! Metadata-only handles do not acquire execution rights by observing a token.
use super::*;
use std::sync::{Mutex, OnceLock, Weak};

#[derive(Debug, Default)]
pub(crate) struct StorageExecutionOwner {
    backings: Mutex<BTreeMap<StorageCoordinationKey, Arc<StorageBackingPin>>>,
}

type Owners = BTreeMap<StorageCoordinationKey, Weak<StorageExecutionOwner>>;
static OWNERS: OnceLock<Mutex<Owners>> = OnceLock::new();

fn owners() -> Result<std::sync::MutexGuard<'static, Owners>> {
    OWNERS
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .map_err(|_| crate::format_err!("storage execution owner registry poisoned"))
}

/// Called under the native admission interlock before mutation starts. Pure
/// mapped reads need no execution rights; mutation through an older ownerless
/// mapping must reject once execution has claimed the same actual backing.
pub(crate) fn check_storage_execution_owner(
    key: &StorageCoordinationKey,
    requested: Option<&Arc<StorageExecutionOwner>>,
) -> Result<()> {
    let current = { owners()?.get(key).and_then(Weak::upgrade) };
    if let Some(current) = current {
        ensure!(
            requested.is_some_and(|owner| Arc::ptr_eq(owner, &current)),
            "storage belongs to another execution runtime; use its shared runtime"
        );
    }
    Ok(())
}

impl StorageExecutionOwner {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Claim all requested physical backings together before execution/recovery
    /// exposure. Missing/coherent partial storage is not repaired by this API.
    /// FD duplication and identity checks finish before coordinator locks.
    pub(crate) fn claim(self: &Arc<Self>, pins: Vec<Arc<StorageBackingPin>>) -> Result<()> {
        ensure!(!pins.is_empty(), "execution claim has no storage backings");
        let mut proposed = BTreeMap::new();
        for pin in pins {
            pin.validate_key()?;
            ensure!(
                proposed.insert(pin.key().clone(), pin).is_none(),
                "execution claim repeats a physical backing"
            );
        }
        let mut retained = self
            .backings
            .lock()
            .map_err(|_| crate::format_err!("storage execution owner poisoned"))?;
        {
            let registry = owners()?;
            if proposed.keys().all(|key| {
                registry
                    .get(key)
                    .and_then(Weak::upgrade)
                    .is_some_and(|current| Arc::ptr_eq(&current, self))
            }) {
                return Ok(());
            }
        }
        let natives = proposed
            .keys()
            .map(|key| append_policy::NativeExclusion::shared(key.clone()))
            .collect::<Result<Vec<_>>>()?;
        let operations = natives
            .iter()
            .map(|native| native.operation_lock())
            .collect::<Result<Vec<_>>>()?;
        for (index, operation) in operations.iter().enumerate() {
            ensure!(
                operations[..index]
                    .iter()
                    .all(|other| !Arc::ptr_eq(other, operation)),
                "execution cohort repeats an operation mutex"
            );
        }
        let mut held_owners = Vec::with_capacity(proposed.len());
        let _operations = operations
            .iter()
            .map(|lock| lock.try_lock().map_err(|_| crate::format_err!("execution ownership claim requires an idle operation lock; claim before opening or recovery")))
            .collect::<Result<Vec<_>>>()?;
        let _native_claims = natives
            .iter()
            .map(|native| native.begin_owner_claim())
            .collect::<Result<Vec<_>>>()?;
        let mut registry = owners()?;
        for key in proposed.keys() {
            if let Some(existing) = registry.get(key).and_then(Weak::upgrade) {
                held_owners.push(existing);
                ensure!(
                    Arc::ptr_eq(held_owners.last().unwrap(), self),
                    "storage belongs to another execution runtime; use its shared runtime"
                );
            }
        }
        // The global mutex makes the complete claim visible together. No I/O
        // or fallible validation follows the first registry publication.
        registry.retain(|_, owner| owner.strong_count() != 0);
        for (key, pin) in proposed {
            retained.entry(key.clone()).or_insert(pin);
            registry.insert(key, Arc::downgrade(self));
        }
        Ok(())
    }

    /// Validate exact ownership for an already authenticated backing, without
    /// granting rights to an independent runtime or changing a claim.
    pub(crate) fn validate(self: &Arc<Self>, key: &StorageCoordinationKey) -> Result<()> {
        let current = { owners()?.get(key).and_then(Weak::upgrade) };
        ensure!(
            current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, self)),
            "storage execution ownership is missing or belongs to another runtime"
        );
        Ok(())
    }
}
