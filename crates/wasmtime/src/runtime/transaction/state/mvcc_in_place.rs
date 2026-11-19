//! Undo + MVCC: the in-place half of one MVCC terminal commit (step 6a of
//! `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`).
//!
//! The commit sequence, driven from `vm/libcalls` (`mvcc_in_place`):
//!
//! 1. prepare, inside the domains-lock window that appends the commit's
//!    pending MVCC versions: register a pre-image `(commit, InHome)` over
//!    `Bytes(before)` for every object written in place, and for every object
//!    with a store chain that the commit publishes out of place, stamped with
//!    the object's newest committed stamp (`MvccPrepareGuard::register_in_place_homes`);
//! 2. before the commit point, after the linear-memory undo images and the
//!    object publications: log each object's undo image, then overwrite the
//!    homes (`install_mvcc_home_values`). The durable undo image always
//!    precedes its home write;
//! 3. commit point; an out-of-place entry is moved to its installed new
//!    record; the coordinator stamps the MVCC commit record (shared by the
//!    store's entries), then each object is published in the store, which
//!    drops the pre-images no snapshot or GC pin needs;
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
            .is_some_and(|homes| homes.entries.iter().any(|entry| entry.update.is_some()));
        #[cfg(not(feature = "transaction-logging-undo"))]
        false
    }

    /// Whether `object` is overwritten in place by this commit (its versions
    /// live in the home version store, not in the MVCC domains). An object
    /// published out of place keeps its domains version as well.
    pub(crate) fn updates_object(&self, object: ObjectId) -> bool {
        #[cfg(feature = "transaction-logging-undo")]
        return self.homes.as_ref().is_some_and(|homes| {
            homes
                .entries
                .iter()
                .any(|entry| entry.id == object && entry.update.is_some())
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
            .field("registered", &self.registered)
            .field("published", &self.published)
            .field("versions_noted", &self.versions_noted)
            .finish_non_exhaustive()
    }
}

/// One object of the commit registered in the home version store, with the
/// progress a retried terminal commit or rollback resumes from.
///
/// `update` is `Some` for an in-place home write. It is `None` for an object
/// that already has a store chain and that this commit publishes out of
/// place: it is registered exactly like an in-place write (finding 1/3 of
/// `InPlaceMvcc.tla`, `FixRegisterOop`), so the store head is always the
/// object's newest version, and its `InHome` entry is moved to the new
/// record once the publication is installed (`relocated`).
#[cfg(feature = "transaction-logging-undo")]
#[derive(Debug)]
pub(crate) struct MvccHomeEntry {
    pub(crate) id: ObjectId,
    pub(crate) update: Option<super::super::object_table::ObjectHomeUpdate>,
    pub(crate) home: super::super::home_versions::HomeLoc,
    pub(crate) before: Arc<[u8]>,
    /// The undo image is durable in the log.
    pub(crate) logged: bool,
    /// The home write began (it may be partial): a rollback restores it.
    pub(crate) write_started: bool,
    pub(crate) written: bool,
    /// Out of place: the entry points at the installed new record.
    pub(crate) relocated: bool,
    /// Rollback restored the home.
    pub(crate) restored: bool,
    /// Rollback removed the pending entry and flipped the pre-image back.
    pub(crate) flipped: bool,
}

#[cfg(feature = "transaction-logging-undo")]
impl MvccHomeEntry {
    fn new(
        id: ObjectId,
        update: Option<super::super::object_table::ObjectHomeUpdate>,
        home: super::super::home_versions::HomeLoc,
        before: Arc<[u8]>,
    ) -> Self {
        Self {
            id,
            update,
            home,
            before,
            logged: false,
            write_started: false,
            written: false,
            relocated: false,
            restored: false,
            flipped: false,
        }
    }
}

#[cfg(feature = "transaction-logging-undo")]
impl MvccInPlaceHomes {
    /// Step 1 (see the module docs), under `prepare`'s domains lock.
    pub(crate) fn register(&mut self, prepare: &mut mvcc::MvccPrepareGuard<'_>) -> Result<()> {
        if self.registered {
            return Ok(());
        }
        let homes = self
            .entries
            .iter()
            .map(|entry| (entry.id, entry.home, entry.before.clone()))
            .collect::<Vec<_>>();
        prepare.register_in_place_homes(&self.store, &homes)?;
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

    /// Build the commit's in-place part: its staged home updates, and the
    /// out-of-place publications of objects that already have a store chain
    /// (registered like in-place writes; `before` is their current record).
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
        let mut entries = updates
            .into_iter()
            .map(|update| {
                let home = super::super::home_versions::HomeLoc {
                    data_record_offset: update.data_record_offset,
                    logical_id: update.logical_id,
                    home_version: update.home_version,
                    record_len: u32::try_from(update.before.len())?,
                };
                let before: Arc<[u8]> = Arc::from(update.before.as_slice());
                Ok(MvccHomeEntry::new(update.object_id, Some(update), home, before))
            })
            .collect::<Result<Vec<_>>>()?;
        for &object in published {
            if store.chain_len(object) == 0 {
                continue;
            }
            if let Some((home, current)) = object_table.current_home_record(object)? {
                entries.push(MvccHomeEntry::new(
                    object,
                    None,
                    home,
                    Arc::from(current.as_slice()),
                ));
            }
        }
        if entries.is_empty() {
            return Ok(MvccTerminalHomes::default());
        }
        self.attach_home_store_source();
        Ok(MvccTerminalHomes {
            homes: Some(MvccInPlaceHomes {
                store,
                entries,
                registered: false,
                published: false,
                versions_noted: false,
            }),
        })
    }
}
