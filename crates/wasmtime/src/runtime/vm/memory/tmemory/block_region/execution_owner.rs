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
/// Moves whenever a claim publishes owners, so a cached successful
/// `check_storage_execution_owner` stays valid exactly while it is unchanged.
static OWNER_EPOCH: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub(crate) fn owner_epoch() -> u64 {
    OWNER_EPOCH.load(core::sync::atomic::Ordering::SeqCst)
}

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
        let mut changed = false;
        for (key, pin) in proposed {
            retained.entry(key.clone()).or_insert(pin);
            let same = registry
                .get(&key)
                .and_then(Weak::upgrade)
                .is_some_and(|current| Arc::ptr_eq(&current, self));
            if !same {
                registry.insert(key, Arc::downgrade(self));
                changed = true;
            }
        }
        // Only a claim that changes the registry invalidates cached checks;
        // re-claiming what this owner already holds changes nothing.
        if changed {
            OWNER_EPOCH.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        }
        Ok(())
    }

    /// Whether this owner is the registered owner of every key. Positive
    /// answers are cached per thread while the owner epoch is unchanged: a
    /// live owner cannot lose a backing without another claim moving it.
    pub(crate) fn owns_all(self: &Arc<Self>, keys: &[StorageCoordinationKey]) -> Result<bool> {
        type Entry = (Weak<StorageExecutionOwner>, Vec<StorageCoordinationKey>, u64);
        std::thread_local! {
            static OWNED: core::cell::RefCell<Vec<Entry>> = const { core::cell::RefCell::new(Vec::new()) };
        }
        let epoch = owner_epoch();
        let hit = OWNED.with(|owned| {
            owned.borrow().iter().any(|(owner, owned_keys, at)| {
                *at == epoch && core::ptr::eq(owner.as_ptr(), Arc::as_ptr(self)) && owned_keys == keys
            })
        });
        if hit {
            return Ok(true);
        }
        let all = {
            let registry = owners()?;
            keys.iter().all(|key| {
                registry
                    .get(key)
                    .and_then(Weak::upgrade)
                    .is_some_and(|current| Arc::ptr_eq(&current, self))
            })
        };
        if all {
            OWNED.with(|owned| {
                let mut owned = owned.borrow_mut();
                owned.retain(|(owner, _, at)| *at == epoch && owner.strong_count() > 0);
                if owned.len() >= 16 {
                    owned.clear();
                }
                owned.push((Arc::downgrade(self), keys.to_vec(), epoch));
            });
        }
        Ok(all)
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
