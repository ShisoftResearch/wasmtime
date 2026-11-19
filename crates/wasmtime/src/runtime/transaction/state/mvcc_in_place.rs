//! Undo + MVCC: the in-place half of one MVCC terminal commit (step 6a of
//! `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`).
//!
//! The commit sequence, driven from `vm/libcalls` (`mvcc_in_place`):
//!
//! 1. prepare, inside the domains-lock window that appends the commit's
//!    pending MVCC versions: register a pre-image `(commit, InHome)` over
//!    `Bytes(before)` for every object written in place, stamped with the
//!    object's newest committed stamp (`MvccPrepareGuard::register_in_place_homes`);
//! 2. before the commit point, after the linear-memory undo images and the
//!    object publications: log each object's undo image, then overwrite the
//!    homes (`install_mvcc_home_values`). The durable undo image always
//!    precedes its home write;
//! 3. commit point; the coordinator stamps the MVCC commit record (shared by
//!    the store's entries), then each object is published in the store,
//!    which drops the pre-images no snapshot or GC pin needs;
//! 4. abort before the commit point: restore each written home from its
//!    pre-image (the same durable overwrite recovery would do), then flip
//!    the entry back, then the domains' pending versions are removed;
//! 5. commit point attempted with an unknown outcome: nothing is undone; the
//!    Store is quarantined and recovery decides (the RAM store is reset).

use super::*;

/// The in-place part of an MVCC terminal commit. Empty unless the build is
/// Undo and the commit overwrites at least one home.
#[derive(Debug, Default)]
pub(crate) struct MvccTerminalHomes {
    #[cfg(feature = "transaction-logging-undo")]
    pub(crate) homes: Option<MvccInPlaceHomes>,
}

impl MvccTerminalHomes {
    /// Whether the commit overwrites any home in place.
    pub(crate) fn has_updates(&self) -> bool {
        #[cfg(feature = "transaction-logging-undo")]
        return self
            .homes
            .as_ref()
            .is_some_and(|homes| !homes.entries.is_empty());
        #[cfg(not(feature = "transaction-logging-undo"))]
        false
    }

    /// Whether `object` is overwritten in place by this commit (its versions
    /// live in the home version store, not in the MVCC domains).
    pub(crate) fn updates_object(&self, object: ObjectId) -> bool {
        #[cfg(feature = "transaction-logging-undo")]
        return self.homes.as_ref().is_some_and(|homes| {
            homes
                .entries
                .iter()
                .any(|entry| entry.update.object_id == object)
        });
        #[cfg(not(feature = "transaction-logging-undo"))]
        {
            let _ = object;
            false
        }
    }
}

#[cfg(feature = "transaction-logging-undo")]
pub(crate) struct MvccInPlaceHomes {
    pub(crate) store: Arc<super::super::home_versions::HomeVersionStore>,
    pub(crate) entries: Vec<MvccHomeEntry>,
    /// Objects with a store chain that this commit publishes out of place:
    /// their `InHome` head is frozen at prepare.
    pub(crate) freezes: Vec<(ObjectId, Arc<[u8]>)>,
    /// The pre-images are registered (prepare done).
    pub(crate) registered: bool,
    /// The objects were published in the store after the commit record was.
    pub(crate) published: bool,
    /// The slots' local versions were bumped after the commit point.
    pub(crate) versions_noted: bool,
}

#[cfg(feature = "transaction-logging-undo")]
impl core::fmt::Debug for MvccInPlaceHomes {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MvccInPlaceHomes")
            .field("entries", &self.entries)
            .field("freezes", &self.freezes.len())
            .field("registered", &self.registered)
            .field("published", &self.published)
            .field("versions_noted", &self.versions_noted)
            .finish_non_exhaustive()
    }
}

/// One object overwritten in place, with the progress a retried terminal
/// commit or rollback resumes from.
#[cfg(feature = "transaction-logging-undo")]
#[derive(Debug)]
pub(crate) struct MvccHomeEntry {
    pub(crate) update: super::super::object_table::ObjectHomeUpdate,
    pub(crate) home: super::super::home_versions::HomeLoc,
    pub(crate) before: Arc<[u8]>,
    /// The undo image is durable in the log.
    pub(crate) logged: bool,
    /// The home write began (it may be partial): a rollback restores it.
    pub(crate) write_started: bool,
    pub(crate) written: bool,
    /// Rollback restored the home.
    pub(crate) restored: bool,
    /// Rollback removed the pending entry and flipped the pre-image back.
    pub(crate) flipped: bool,
}

#[cfg(feature = "transaction-logging-undo")]
impl MvccInPlaceHomes {
    fn new(
        store: Arc<super::super::home_versions::HomeVersionStore>,
        updates: Vec<super::super::object_table::ObjectHomeUpdate>,
        freezes: Vec<(ObjectId, Arc<[u8]>)>,
    ) -> Result<Self> {
        let entries = updates
            .into_iter()
            .map(|update| {
                let home = super::super::home_versions::HomeLoc {
                    data_record_offset: update.data_record_offset,
                    logical_id: update.logical_id,
                    home_version: update.home_version,
                    record_len: u32::try_from(update.before.len())?,
                };
                let before: Arc<[u8]> = Arc::from(update.before.as_slice());
                Ok(MvccHomeEntry {
                    update,
                    home,
                    before,
                    logged: false,
                    write_started: false,
                    written: false,
                    restored: false,
                    flipped: false,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            store,
            entries,
            freezes,
            registered: false,
            published: false,
            versions_noted: false,
        })
    }

    /// Step 1 (see the module docs), under `prepare`'s domains lock.
    pub(crate) fn register(&mut self, prepare: &mut mvcc::MvccPrepareGuard<'_>) -> Result<()> {
        if self.registered {
            return Ok(());
        }
        let homes = self
            .entries
            .iter()
            .map(|entry| (entry.update.object_id, entry.home, entry.before.clone()))
            .collect::<Vec<_>>();
        prepare.register_in_place_homes(&self.store, &homes, &self.freezes)?;
        self.registered = true;
        Ok(())
    }
}

#[cfg(feature = "transaction-logging-undo")]
impl TransactionState {
    /// Undo + MVCC: the home version store, when this Store's log overwrites
    /// object homes in place (a shared, single-region durable log).
    pub(crate) fn mvcc_in_place_home_store(
        &self,
    ) -> Option<Arc<super::super::home_versions::HomeVersionStore>> {
        if !self.durable_log.supports_in_place_object_homes() {
            return None;
        }
        self.shared_region_runtime
            .as_ref()
            .and_then(|runtime| runtime.home_versions())
            .cloned()
    }

    /// Build the commit's in-place part from its staged home updates, and
    /// collect the out-of-place publications of objects that already have a
    /// store chain (their heads are frozen at prepare).
    pub(super) fn mvcc_terminal_homes(
        &self,
        object_table: &ObjectTable,
        updates: Vec<super::super::object_table::ObjectHomeUpdate>,
        published: &[ObjectId],
    ) -> Result<MvccTerminalHomes> {
        let Some(store) = self.mvcc_in_place_home_store() else {
            ensure!(
                updates.is_empty(),
                "in-place home updates were staged without a home version store"
            );
            return Ok(MvccTerminalHomes::default());
        };
        let mut freezes = Vec::new();
        for &object in published {
            if store.chain_len(object) == 0 {
                continue;
            }
            if let Some(current) = object_table.current_home_record_bytes(object)? {
                freezes.push((object, Arc::from(current.as_slice())));
            }
        }
        if updates.is_empty() && freezes.is_empty() {
            return Ok(MvccTerminalHomes::default());
        }
        self.attach_home_store_source();
        Ok(MvccTerminalHomes {
            homes: Some(MvccInPlaceHomes::new(store, updates, freezes)?),
        })
    }
}
