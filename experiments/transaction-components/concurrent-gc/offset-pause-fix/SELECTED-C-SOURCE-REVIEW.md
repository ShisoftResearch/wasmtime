# Selected-C closure: source review checkpoint

2026-11-11. **SOURCE GO for native qualification of the nonmoving closure.**
No native edits, tests, builds, benchmarks or commits were performed in this
review lane. Native qualification is coordinated separately by the parent.

## Private preparation claim

`SelectionReplayClaim` has private fields in the selection module. Its only
construction site is the private plan builder, using the selected seal ID and
the exact closed cut from the authenticated carrier contract. The closure has
not constructed a `ValidatedControlBundle` at that point.

`CertifiedStreamStart::from_selection` and `from_bundle` share `from_cut`.
The preparation builder delegates to the same existing certified replay builder,
including scope, resume and physical-index checks. Its finish preserves
`certified_start`, `initial_certified_start`, safe position and the resume-specific
entry position. No raw `from_boundary` substitute loses those flags. The prepared
cursor and its provisional results remain private until the whole closure succeeds.

The claim is not standalone durable authority. A future caller must not expose
it, its prepared cursor or a partial bundle before semantic completion. The
source must remain pinned and the outer preparation stamp must be checked before
every slice and handoff.

## Semantic comparison with the old path

Reviewed `selection.rs`, its `closure`, `plan`, `read` and `protection` children,
the shared certified-start extraction and builder finish. Compared them with
the old `read_selected_legacy`, `validate_floor_bounds`, `build_replay_streams`,
`validate_stream`, `covers_publication`, physical endpoint validation and
`v4::validate_current_authority`.

- Log-only bootstrap precedes any data-header inventory. The synchronous public
  per-publisher query retains its former scope. The F cohort selector checks
  every other publisher first and rejects an unexpected committed head before
  returning global absence or selecting its designated publisher.
- The envelope reader validates the exact selected LP, source scope, fixed
  envelope length, chunk members, wrapper CRC and seal/envelope identities.
  Carrier closure uses the shared ranged carrier reader and staged verifier.
- Contract/cohort/floor coverage, namespace policy, per-scope application counts,
  birth and object allocation bounds are preserved. Root IDs are checked one
  slot at a time. The contract remains private and authenticated before claims
  or binary-search membership are used.
- Plans preserve retained-genesis anchors and sequences, eligible closed replay,
  discharged streams and born-untrimmed admission. Every surviving raw endpoint
  entry, including provisional entries, retains CRC/role/txid validation. PGC
  supersession role/epoch checks are fused into that same entry pass. Required
  successor identity and abandoned data allocation floors remain checked.
- Selected seal and every selected carrier retain current-authority log, txid
  and data sequence protection. Reuse of the already authenticated entry occurs
  within the same pinned source observation; it does not excuse revalidation
  after a source change.
- Certificate ordering uses `(region, serial, input ordinal)`, preserving the
  old stable ordering of equal region/serial entries. All certificates pass
  canonical origin/kind and provenance checks before latest selection.
- Every uncovered application ordinary object origin is joined with full
  publication identity across the cohort. Each certificate binds either that
  exact ordinary origin or the same covered/abandoned boundary rule as before.
  Covered object bodies are not reopened to manufacture proof.
- Final construction moves completed maps and vectors. Temporary canonical,
  ordinary and provenance maps have explicit incremental successful cleanup.

No authority or rejection mismatch was found in this comparison. This is not
an independent exhaustive audit of all shared physical/carrier/commit decoder
internals; those helpers and their fault tests remain separate qualification
dependencies.

## Completed-bundle replay reuse

`preparation_builder` requires a nondischarged eligible plan, exact batch ID and
pointer membership in the supplied complete bundle. Maintenance preparation also
checks exact membership and PGC stream identity. Untrimmed reuse relies on that
bundle's completed physical validation under the unchanged outer stamp/pin;
closed and maintenance-prefix starts retain the shared certified builder.
Contract lookup uses validated sorted keys rather than repeated linear search.

## Rejected audit hypothesis

Initial review suspected that dropping the bootstrap inventory could traverse
an unbounded map. Inspection of `PhysicalInventoryCursor::log_only` disproved
this: its block scan admits only GC_CONTROL and GC_CARRIER owners before
inserting any stream, and log headers must match those owners. The result has
at most two map nodes and no data chunk maps; log vectors contain fixed Copy
entries. This is not an unbounded element-destructor walk. The concern was
retracted to the worker and parent; no artificial cleanup stage is required.

## Limits

Moving/rebind selected-C validation is explicitly still synchronous and uses the
old path. No bounded-work claim is issued for that configuration. The retained
legacy path is a test oracle and an active moving implementation, not a backward
format-compatibility reader.

The original SlicedCut model applies to private staged preparation and stable
handoff; this extraction changes no durable authority. It does not prove codecs,
native test results, allocation time, error cleanup latency or measured pause
reduction. Native differential tests must cover every resume form, required and
empty tails, provisional endpoint corruption, current-authority protection,
cohort publisher selection, conflicting origins, and one-byte/one-work budgets.
Measure aggregate closed windows as well as individual GC call time.
