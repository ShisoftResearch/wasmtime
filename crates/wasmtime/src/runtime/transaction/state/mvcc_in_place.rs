//! In-place homes under MVCC: the in-place half of one MVCC terminal commit
//! (steps 6a and 6b of `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`).
//! Compiled in every MVCC build; empty unless MVCC snapshots read the home
//! version store (`SNAPSHOT_PINS_VERSION_STORE`: Undo and Redo).
//!
//! The commit sequence, driven from `vm/libcalls` (`mvcc_commit_sequence`).
//! Which image an entry registers follows `LoggingScheme::HOMES_AFTER_COMMIT`;
//! the two steps whose effect differs by scheme (writing homes before the
//! commit point, publishing after the record) are the hooks of the scheme's
//! `MvccCommitSequence` impl:
//!
//! 1. prepare, inside the domains-lock window that appends the commit's
//!    pending MVCC versions: register every object written in place (Undo:
//!    a pre-image `(commit, InHome)` over `Bytes(before)`; Redo: a pending
//!    after-image `(commit, Bytes(after))`), and every object with a store
//!    chain that the commit publishes out of place, stamped with the
//!    object's newest committed stamp (`MvccPrepareGuard::register_in_place_homes`);
//! 2. before the commit point, after the linear-memory images and the
//!    object publications: log each object's image (Undo: the undo image,
//!    then the home overwrite, so the durable undo image always precedes its
//!    home write; Redo: the redo image only, `install_mvcc_home_values`);
//! 3. commit point; an out-of-place entry is moved to its installed new
//!    record; the coordinator stamps the MVCC commit record (shared by the
//!    store's entries), then each object is published in the store: Undo
//!    drops the pre-images no snapshot or GC pin needs, Redo installs the
//!    images the pins allow (none of this commit's own while its snapshot is
//!    registered) and the commit's redo chunks are retired, or parked until
//!    its last image is installed or superseded (`DeferredRedoRetirement`);
//! 4. abort before the commit point: Undo restores each written home from its
//!    pre-image (the same durable overwrite recovery would do), then flips
//!    the entry back; Redo wrote no home and drops the pending entries; an
//!    out-of-place entry flips its frozen entry back. Then the domains'
//!    pending versions are removed;
//! 5. commit point attempted with an unknown outcome: nothing is undone; the
//!    Store is quarantined and recovery decides (the RAM store is reset).

use super::*;
use crate::runtime::transaction::home_versions::{HomeLoc, SelectedHomeStore, InstallGroup};

/// The in-place part of an MVCC terminal commit. Empty unless the build's
/// MVCC snapshots read the home version store and the commit registers at
/// least one object in it.
#[derive(Debug, Default)]
pub(crate) struct MvccTerminalHomes {
    pub(crate) homes: Option<MvccInPlaceHomes>,
}

impl MvccTerminalHomes {
    /// Whether the commit overwrites any home in place.
    pub(crate) fn has_updates(&self) -> bool {
        self.homes
            .as_ref()
            .is_some_and(|homes| homes.entries.iter().any(|entry| entry.update.is_some()))
    }

    /// Whether `object` is overwritten in place by this commit (its versions
    /// live in the home version store, not in the MVCC domains). An object
    /// published out of place keeps its domains version as well.
    pub(crate) fn updates_object(&self, object: ObjectId) -> bool {
        self.homes.as_ref().is_some_and(|homes| {
            homes
                .entries
                .iter()
                .any(|entry| entry.id == object && entry.update.is_some())
        })
    }
}

pub(crate) struct MvccInPlaceHomes {
    pub(crate) store: Arc<SelectedHomeStore>,
    pub(crate) entries: Vec<MvccHomeEntry>,
    /// Delayed install: one group for the commit's in-place images; its redo
    /// chunks retire when the last one is installed or superseded.
    pub(crate) group: Option<Arc<InstallGroup>>,
    /// The entries are registered (prepare done).
    pub(crate) registered: bool,
    /// The in-place updates carry the addressing's durable home images
    /// (`HomeAddressing::finalize_home_updates`, after the publications).
    pub(crate) finalized: bool,
    /// The objects were published in the store after the commit record was.
    pub(crate) published: bool,
    /// The slots' local versions were bumped after the commit point.
    pub(crate) versions_noted: bool,
}

impl core::fmt::Debug for MvccInPlaceHomes {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MvccInPlaceHomes")
            .field("entries", &self.entries)
            .field("group", &self.group)
            .field("registered", &self.registered)
            .field("finalized", &self.finalized)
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
#[derive(Debug)]
pub(crate) struct MvccHomeEntry {
    pub(crate) id: ObjectId,
    pub(crate) update: Option<super::super::object_table::ObjectHomeUpdate>,
    pub(crate) home: HomeLoc,
    /// The record registered in the store: in place, the record the home
    /// holds now (Undo, the pre-image a rollback restores) or will hold
    /// (Redo, the after-image); out of place, the current record.
    pub(crate) image: Arc<[u8]>,
    /// The object's image is durable in the log.
    pub(crate) logged: bool,
    /// The home write began (it may be partial): a rollback restores it.
    /// Never set when homes are written after the commit point (Redo).
    pub(crate) write_started: bool,
    pub(crate) written: bool,
    /// Out of place: the entry points at the installed new record.
    pub(crate) relocated: bool,
    /// Rollback restored the home.
    pub(crate) restored: bool,
    /// Rollback removed the pending entry (and flipped a pre-image back).
    pub(crate) flipped: bool,
}

impl MvccHomeEntry {
    fn new(
        id: ObjectId,
        update: Option<super::super::object_table::ObjectHomeUpdate>,
        home: HomeLoc,
        image: Arc<[u8]>,
    ) -> Self {
        Self {
            id,
            update,
            home,
            image,
            logged: false,
            write_started: false,
            written: false,
            relocated: false,
            restored: false,
            flipped: false,
        }
    }
}

impl MvccInPlaceHomes {
    /// Add the domains shard of every object `register` registers.
    pub(crate) fn add_domain_shards(&self, shards: &mut mvcc::DomainShardSet) {
        for entry in &self.entries {
            shards.insert_object(entry.id);
        }
    }

    /// Step 1 (see the module docs), under `prepare`'s domains shards.
    pub(crate) fn register(&mut self, prepare: &mut mvcc::MvccPrepareGuard<'_>) -> Result<()> {
        if self.registered {
            return Ok(());
        }
        let homes = self
            .entries
            .iter()
            .map(|entry| mvcc::InPlaceRegistration {
                id: entry.id,
                home: entry.home,
                image: entry.image.clone(),
                out_of_place: entry.update.is_none(),
            })
            .collect::<Vec<_>>();
        prepare.register_in_place_homes(&self.store, &homes, self.group.as_ref())?;
        self.registered = true;
        Ok(())
    }

    /// Step 4 for one entry, after a restored home (Undo): remove the pending
    /// entry and flip what it covered back.
    pub(crate) fn abort_entry(
        store: &SelectedHomeStore,
        commit: &Arc<mvcc::CommitRecord>,
        entry: &MvccHomeEntry,
    ) -> Result<()> {
        let aborted = if entry.update.is_some() {
            store.abort_in_place(commit, entry.id)
        } else {
            store.abort_out_of_place(commit, entry.id)
        };
        aborted.map_err(|error| crate::format_err!("in-place home rollback failed: {error}"))
    }
}

impl TransactionState {
    /// The home version store, when this build's MVCC snapshots read it and
    /// this Store's log overwrites object homes in place (a shared,
    /// single-region durable log).
    pub(crate) fn mvcc_in_place_home_store(&self) -> Option<Arc<SelectedHomeStore>> {
        if !super::super::version_store::SNAPSHOT_PINS_VERSION_STORE
            || !self.durable_log.supports_in_place_object_homes()
        {
            return None;
        }
        self.shared_region_runtime
            .as_ref()
            .and_then(|runtime| runtime.home_versions())
            .cloned()
    }

    /// Build the commit's in-place part: its staged home updates, and the
    /// out-of-place publications of objects that already have a store chain
    /// (registered like in-place writes; `image` is their current record).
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
        let after_commit = <super::super::SelectedLoggingScheme as super::super::LoggingScheme>::HOMES_AFTER_COMMIT;
        let in_place = updates.len();
        let mut entries = updates
            .into_iter()
            .map(|update| {
                let image = if after_commit { &update.after } else { &update.before };
                let home = HomeLoc {
                    data_record_offset: update.data_record_offset,
                    logical_id: update.logical_id,
                    home_version: update.home_version,
                    record_len: u32::try_from(image.len())?,
                };
                let image: Arc<[u8]> = Arc::from(image.as_slice());
                Ok(MvccHomeEntry::new(update.object_id, Some(update), home, image))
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
        let group = (after_commit && in_place != 0)
            .then(|| u32::try_from(in_place).map(InstallGroup::new))
            .transpose()?;
        self.attach_home_store_source();
        Ok(MvccTerminalHomes {
            homes: Some(MvccInPlaceHomes {
                store,
                entries,
                group,
                registered: false,
                finalized: false,
                published: false,
                versions_noted: false,
            }),
        })
    }

    /// Delayed install, after `id`'s commit record was stamped: publish it in
    /// `store`, installing what the pins allow through this Store's sink.
    /// Returns whether it succeeded (a failure leaves the image in the store).
    pub(crate) fn publish_in_home_store_installing(
        &mut self,
        store: &SelectedHomeStore,
        id: ObjectId,
    ) -> bool {
        store
            .publish_object_with(id, &mut |home, record| self.install_home_image(home, record))
            .is_ok()
    }

    /// Delayed install, after the commit's objects were published in the
    /// store: retire the commit's redo chunks (memory and objects share one
    /// set) once every object image is installed or superseded, here or at a
    /// later poll of this Store (`defer_redo_retirement`). A commit with no
    /// in-place object image retires right away (its memory images were
    /// installed before the record was stamped).
    pub(crate) fn finish_mvcc_redo_images(
        &mut self,
        stream_id: u32,
        group: Option<Arc<InstallGroup>>,
    ) {
        match group {
            Some(group) if group.remaining() != 0 => self.defer_redo_retirement(stream_id, group),
            _ => self.finish_tmemory_redo_install(stream_id),
        }
    }
}
