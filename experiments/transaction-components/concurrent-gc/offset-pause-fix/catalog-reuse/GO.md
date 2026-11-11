# GO: immutable batch-local moving catalog reuse

Actual TLC evidence-v4 matched all 13 expected outcomes: three exhaustive safe configurations (Moving, Trace, standalone Helper), seven injected faults, and three reachability witnesses. Earlier evidence-v1/v2 parse failures and v3 incomplete-state failure are retained and confer no GO. This model is a finite refinement check, not a Rust proof or latency claim.

## Exact implementation scope

Kepler owns transaction/persist/direct_move_graph.rs and vm/memory/tmemory/recovery/control/semantic/direct_move.rs, plus focused regression tests within those modules. No changes to persist/direct_move.rs relocation semantics, persisted format, source authority, general recovery, or global caching.

Add an opaque SemanticDigestBatch<'a> holding copied scope and region_bytes, an immutable borrowed children slice, and Option<Catalog>. Its constructor is INFALLIBLE and performs NO validation. Its digest method calls the SAME Catalog::new on the first digest request, stores only a successful catalog, and then calls the UNCHANGED digest_with_catalog. Subsequent digests use exactly that catalog. No caller may change scope, region bounds or children, expose the cache, or retain it beyond that single local validation invocation.

In validate_moving, instantiate the inert batch after existing validate_current_graph and children construction. Call its digest at the exact old semantic_digest expression, AFTER the existing exact source-reference lookup and native kind check, and BEFORE the same descriptor digest comparison. Leave source matching and all outer epoch/floors/scope/origin/copy-conflict checks unchanged. Leave physical-root validation and its order unchanged. Do not introduce a new source index in this change.

In validate_trace_rebind, instantiate a distinct inert batch after the existing checkpoint, source frontier/body reads and validate_current_graph checks. Call at the old per-source digest expression AFTER its native header parse. Keep entry order and inventory_digest comparison unchanged. Empty loops build no catalog. Preserve the standalone one-shot digest API if still used by tests; no old-format compatibility path is introduced.

Catalog::new still validates scope, every physical reference, duplicate raw keys and overlapping extents in the same order. digest_with_catalog still validates frame, scalar/tag bytes, each child's exact physical key, cached object ID and child version. Reuse must never omit these checks or replace a full descriptor match with an ObjectId-only match.

## Proof interpretation and source obligations

The finite model compares the entire ordered sequence of returned abstract digest values/errors for old per-record construction and lazy reuse. It explores empty/one/two-record loops; null/scalar and physical edges; wrong frame, missing source/kind, missing child and cached identity mismatch; duplicate/overlap/scope/bounds failures. Integration modes retain a preceding full-closure rejection; Helper mode deliberately also checks invalid catalog inputs independently, including lazy error precedence. It models exact semantic components rather than cryptographic SHA collision resistance. It does not prove arbitrary graph sizes or reader concurrency.

Faults demonstrate eager validation reorders errors, skipping validation accepts invalid metadata, dropping child versions changes digests, swapping either scope or children after first use invalidates reuse, bypassing source matching changes errors, and eager empty-loop construction violates laziness. Safe reuse requires immutable owned source bytes and child descriptors throughout this local pass; Rust borrow scope and unchanged validation order are the source obligations. A batch is not a reusable backing/storage observation token.

## Required native verification

Compare one-shot and batch digests for multiple records and object versions; compare exact errors for malformed frame, missing/wrong cached child, duplicate/overlap/bounds/scope metadata. Verify constructor/empty use does no validation and first digest preserves catalog-before-frame ordering. Keep existing full-closure/corruption/source matching tests. Run the unchanged real 8200-root moving test and moving profiles after source review; no smaller root count or timeout-based pass. Sampling showed repeated catalog work, but this GO makes no performance claim.
