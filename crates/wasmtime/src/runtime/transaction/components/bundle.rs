//! The component bundle a transaction state is built from.
//!
//! [`TransactionComponents`] names one implementation of each component the
//! per-Store transaction state holds: its addressing mode, visibility,
//! concurrency-control policy and logging scheme. The state is generic over
//! the bundle (`TransactionStateG<K>`), so code that is generic over the state
//! reads `K::Addressing`, `K::Visibility`, ... instead of the `Selected*`
//! aliases. [`SelectedComponents`] is the bundle of this build:
//! `TransactionState = TransactionStateG<SelectedComponents>`.
//!
//! Each addressing mode names the bundle its hooks run in
//! (`Addressing::Components`), and the bundle names that mode back
//! (`TransactionComponents::Addressing: Addressing<Components = Self>`): an
//! addressing hook takes `TransactionStateG<Self::Components>`, and generic
//! state code can pass itself to `K::Addressing`'s hooks. The mode's commit
//! and recovery staging (`Addressing::Commit`, `Addressing::Recovery`) name
//! the mode back the same way, so their hooks take the state of
//! `<Self::Addressing as Addressing>::Components`. A mode's bundle is
//! [`BuildComponents`] of the mode: the build's selection of every other
//! component. The bundle also bounds its mode by `MutatorAddressing`, the
//! sub-trait generic state code calls, so that code needs no `where` clause.
//! Both modes have one (the object table's hooks are compiled into offset
//! builds too); only the selected mode's bundle is ever instantiated as a
//! Store's state.

use super::super::concurrency::{ConcurrencyControl, SelectedConcurrencyControl};
use super::super::logging::{LoggingScheme, SelectedLoggingScheme};
use super::super::visibility::{SelectedVisibility, Visibility};
use super::super::{Addressing, MutatorAddressing, SelectedAddressing};

/// One implementation of each component of the transaction state. Dispatch
/// through the bundle is static: it is a type, never a value.
///
/// The bundle decides nothing itself; it names which addressing mode,
/// visibility, concurrency-control policy and logging scheme one
/// `TransactionStateG<K>` is built from. The one implementation is
/// [`BuildComponents<A>`]; [`SelectedComponents`] is the bundle of this build
/// (`BuildComponents<SelectedAddressing>`), and `TransactionState` is
/// `TransactionStateG<SelectedComponents>`. Its readers are the state
/// (`state.rs`: the mutator, `ext`, the lock domain and the visibility fields),
/// the mutator hooks generic over the state (`state/mutator.rs`) and the
/// aliases `VisibilityStateOf<K>` and `ReadBackoffOf<K>` (`visibility.rs`).
/// Contract: `Addressing::Components` of `K::Addressing` is `K` itself (the
/// bound below), so a hook of the mode always receives a state of the bundle
/// that names it. M00 0.1.1.
///
/// # Implementing
///
/// Nothing to implement for a new variant of a component: `BuildComponents<A>`
/// is the one implementation, and it names the build's `Selected*` aliases,
/// so a new variant is reached by its alias's `cfg_select!` arm. A new kind
/// of component adds an associated type here (bounded by its trait), the
/// matching `Selected*` in `BuildComponents`, and its part of
/// `TransactionStateG<K>`. Checklist: component manual M00 0.1.1.
pub(crate) trait TransactionComponents:
    'static + Sized + Send + Sync + Default + core::fmt::Debug
{
    /// Persistent addressing: what a reference word names, the per-Store
    /// mutator and the mode's commit and recovery staging
    /// (`Addressing::Commit`, `Addressing::Recovery`). The bound names the
    /// one hook sub-trait that state code generic over the bundle calls
    /// (`MutatorAddressing`, `state/mutator.rs`), so a `K: TransactionComponents`
    /// needs no `where` clause to call it: a bound on an associated type is
    /// implied wherever the trait is.
    type Addressing: Addressing<Components = Self> + MutatorAddressing;
    /// Version visibility: snapshots, and the state only that visibility
    /// keeps (`Visibility::State`, `Visibility::ReadBackoff`). The state holds
    /// a `K::Visibility` runtime handle for new workspaces, the active
    /// workspace's handle and its `Visibility::Snapshot`, and
    /// `VisibilityStateOf<K>`. `BuildComponents` names `SelectedVisibility`:
    /// `SingleVersionVisibility`, or `MvccVisibility` with `transaction-mvcc`.
    type Visibility: Visibility;
    /// The concurrency-control policy of the state's local (unshared) lock
    /// domain, held as `ConcurrencyControlStateG<K::ConcurrencyControl>` in
    /// `TransactionStateG::concurrency`. `Default + Debug` are what that
    /// domain's `Default` and the state's `Debug` need. A shared region's
    /// lock authority does not read it: its shards hold
    /// `ConcurrencyControlState`, the `SelectedConcurrencyControl` domain.
    /// `BuildComponents` names `SelectedConcurrencyControl`.
    type ConcurrencyControl: ConcurrencyControl + Default + core::fmt::Debug;
    /// The durability logging scheme the state's commits follow.
    /// `BuildComponents` names `SelectedLoggingScheme` (`ZeroLogging`,
    /// `UndoLogging` or `RedoLogging`). No code reads it through the bundle
    /// today: the state, the commit drivers and recovery name
    /// `SelectedLoggingScheme` directly, so the two always agree.
    type LoggingScheme: LoggingScheme;
}

/// The bundle of addressing mode `A` and the build's selection of every other
/// component: the one implementation of `TransactionComponents`.
///
/// **Selected by:** `SelectedComponents` (`A = SelectedAddressing`) is the
/// bundle of the build's `TransactionState`. Each compiled addressing mode
/// names its own `BuildComponents` as `Addressing::Components` (offset builds
/// compile both modes); only the selected mode's is a Store's state.
///
/// **Compared with siblings:** it has none. A new variant of a component is
/// reached through that component's `Selected*` alias, not a new bundle:
/// `Visibility` is `SelectedVisibility`, `ConcurrencyControl` is
/// `SelectedConcurrencyControl`, `LoggingScheme` is `SelectedLoggingScheme`;
/// only `Addressing` is the parameter `A`, bounded by
/// `Addressing<Components = Self> + MutatorAddressing`.
///
/// **State:** stateless marker. Its field is a `PhantomData` of `fn() -> A`,
/// so the bundle is `Send + Sync`, `Default` and `Debug` whatever `A` is.
///
/// **Hot path:** none: dispatch through the bundle is resolved at compile
/// time and the type is never a value on any path.
///
/// Manual: M00 0.1.1 (The component bundle of the transaction state).
pub(crate) struct BuildComponents<A>(core::marker::PhantomData<fn() -> A>);

impl<A> Default for BuildComponents<A> {
    fn default() -> Self {
        Self(core::marker::PhantomData)
    }
}

impl<A> core::fmt::Debug for BuildComponents<A> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("BuildComponents")
    }
}

impl<A: Addressing<Components = Self> + MutatorAddressing> TransactionComponents
    for BuildComponents<A>
{
    type Addressing = A;
    type Visibility = SelectedVisibility;
    type ConcurrencyControl = SelectedConcurrencyControl;
    type LoggingScheme = SelectedLoggingScheme;
}

/// The component bundle of this build: `BuildComponents` of
/// `SelectedAddressing` (`PersistentOffset` under
/// `transaction-address-offset`, else `ObjectTableAddressing`), with the
/// other components from their `Selected*` aliases. It has no cfg arms of
/// its own; `TransactionState` is `TransactionStateG<SelectedComponents>`.
pub(crate) type SelectedComponents = BuildComponents<SelectedAddressing>;

