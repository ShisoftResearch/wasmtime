# Panic cleanup GO

16/16 finite TLC outcomes matched in evidence-v5: five safe explorations, seven deliberate faults, four witnesses. Models include active/suspended preexisting callers, newly created work, completed entry transactions, accepted/uncertain authority, a global terminal hold, foreign-Store entry TLS, and cleanup-error quarantine. Earlier evidence is retained: v1 syntax ambiguity corrected, v2 initial ownership model passed, v3 added completed-entry cases and passed, v4 added TLS/error state and exposed an unassigned model variable fixed in v5.

## API and scope

`capture_unwind_checkpoint(&self) -> TransactionUnwindCheckpoint`

`cleanup_new_workspaces_after_unwind(&mut self, checkpoint: &TransactionUnwindCheckpoint, objects: &mut ObjectTable) -> Result<()>`

Checkpoint captures entry active transaction, all preexisting open workspace IDs, and exact entry thread-local transaction. Kepler owns new state/unwind.rs, its module declaration, and the func.rs unwind guard. Parent owns helper regression tests. No GC algorithm or disk format changes.

## Contract

* Run only on Rust unwind. Preserve the original panic. Restore VM entry state before transaction cleanup; borrowed array-call root layout must unwind through its existing RAII, without double-calling an FnOnce callback. Do not invoke returning hooks on unwind.
* Preexisting active AND suspended workspace IDs are protected from cleanup. Only abandon newly created ordinary work, using object-aware active/suspended abort. Capturing active alone or testing current != entry is insufficient.
* Skip cleanup under global terminal_commit_active (including while a retained terminal is temporarily taken), Store recovery/quarantine, and any existing shared cleanup condition that makes ownership uncertain. Per-workspace protection includes retained MVCC terminal and publication CommitAttempted, CommitAcknowledged, RecoveryRequired. Never discard accepted authority, allocations, visibility permits, or relocation guards in order to make GC report nondeferred.
* Restore entry active only if it remains open and restoration does not displace a protected current workspace. A transaction committed during the call must never be recreated with enter_transaction. Restore entry TLS only after successful safe cleanup/restoration; preserve foreign-Store TLS. If the entry transaction completed, do not restore its dead TLS identity. Existing raw-ID reuse is conservatively protected, not evidence of a new owned workspace.
* On cleanup/restoration error, stop and mark existing publication_recovery_required as an unusable-Store quarantine before returning the error to the unwind guard. This creates NO publication or LP and does NOT claim recovery can restore volatile state; it forces Store discard and defers transactional GC. The guard must not replace the original panic or silently permit false quiescence. Source review must verify the chosen flag gates every relevant next-entry/GC path. This is an explicit widening of quarantine use, requiring parent approval/source review.

## Proof limits and native checks

The model uses three workspace identities, stable old-ID protection, abstract successful object-aware abort and snapshot release, and nondeterministic cleanup failure. No progress claim applies to protected authority, ambiguous reused IDs, or failed cleanup. The model does not prove Rust Drop/aliasing/safepoint rules, rollback of installed values, arbitrary callback behavior, or cleanup allocator correctness. Root layout unwinding and no-panic cleanup must be source-audited.

Native tests: existing dynamic/typed host-panic case followed by nondeferred transactional GC; nested active A plus suspended preexisting B preserved; new active/suspended child cleaned; completed entry not recreated; accepted/uncertain/MVCC terminal retained including taken terminal flag; foreign-Store TLS restored; cleanup error quarantines with no false GC progress. Existing ordinary Result-error behavior is not broadened by this patch.
