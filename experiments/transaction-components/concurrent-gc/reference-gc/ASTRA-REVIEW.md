# Astra bounded design/source/model review

Design GO: no inherent blocker in a separate synchronous full tracer that reuses
the shared durable coordinator. Generic GcGraph callbacks must validate strict
progress, accounting and End, not just targets. Read every slot before target
deduplication. RetainedGraphView requires source preparation; the existing
one-root-leaf PagedRuntimeGraph is not a ready fulltrace adapter. Shared prepared
frame release should avoid retaining an unnecessary cross-object validation map.

Recovery obligations: fulltrace from all captured roots after partial Roots
imports, no DONE-based pruning, idempotent re-import and exact count before
finish. Imported partial marks cannot grant reclaim authority. Completed recovery
must not require old E bodies that may already have retired. Existing storage
uncertainty/reclamation guarantees remain mandatory.

The shared completed-mark-import boolean is sufficient for Reference and
Parallel's identical partial import protocol; no new wire enum is inherently
needed. Keep distinct checked-storage format tags and update every capture/open/
recover caller. Reference needs an additional recovered interleave rejection.
Reference-only feature gates must expose shared helpers without worker code.
Reject unsupported caller configs before bootstrap, and route Reference through
in-place offsets even in a moving build; reject explicit offset relocation.

Model GO: no error found in fulltrace -> partial Roots imports -> acknowledged
Complete -> shared control -> free, or partial-crash retrace. 22/22 recorded
outcomes matched; current model/checks equal frozen inputs. Addressing is only
an unused label; source/stamp are immutable by construction. I/O faults cover
Root/Edge only, not publication uncertainty. Adapter Yield/budgets and actual
retired backing are not modeled. Failed permit release does not model pending
admission latch. ImportAfterFullTrace checks Import actions; completion closure
independently catches early/partial finish. These are explicit scope limits.
No reviewer edits, TLC reruns or Cargo runs; native integration still needs review.

Accepted capability refinement: no direct design blocker. Scheduler default can
derive None/false from compiled default collector capability; incremental
collectors retain positive Some, and explicit Reference in a multi-collector
build requires a compatible explicit schedule. validate_gc must reject before
root inventory/bootstrap. Source-prepared frame release after each object's End
preserves required validation without retaining an extra per-object cache.
Reference-only compilation and all native recovery call sites still require
qualification; those are not established by the 22-case model.
