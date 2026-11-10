# Isolated policy-store finder

`finder.rs` dispatches through cfg-gated policy variants using the shared `types.rs`
contract. `finder/indexed.rs` owns the retained-map implementation and is compiled
only with `object-table-indexed`. `finder/scan.rs` owns the stateless scan policy and
is compiled only with `object-table-scan`. `finder/stream_selection.rs` is a shared
constant-space source verification primitive, not a retained inventory or a scan
policy dependency: indexed-only builds use it without compiling `scan.rs`.
Scan-only builds compile neither the indexed policy type nor its `BTreeMap`.
No runtime or engine integration is implemented here.

The parent owns Cargo features, TableMode, callers, and build defaults. The default
profile enables indexed; scan-only uses `--no-default-features --features
logging-undo,object-table-scan`; comparison enables both and permits actual On/Off
switches. No naming or resolver flags are needed for the backend.

**API change:** `ObjectFinder::new(mode: TableMode) -> Result<Self>` rejects an
uncompiled mode. Callers must propagate or handle that result. The finder uses
`TableMode::ensure_compiled()` before construction and before `set_mode` checks
quiescence or performs source I/O; unsupported changes preserve mode, inventory,
and counters. Tests use `TableMode::compiled()` and `default_for_build()`.
Other public finder methods and statistics retain their signatures. The cfg(test)
one-shot refresh-failure hook remains available.

- On owns a `BTreeMap<u64, Candidate>` containing the highest semantic version per
  object. Construction and refresh build and validate a local map before publishing
  it; failures preserve the old mode and descriptors.
- Off owns no table, cache, directory, or object inventory. Construction performs
  no I/O. Each lookup streams the source with constant auxiliary storage, independent
  of object count and maximum ID. Switching Off drops the map; switching On rebuilds
  it, including when On is requested again.
- All operations involving a source reject non-quiescent sources. The embedding
  must keep the source stable throughout each operation, including all scan passes.
- The finder rejects differing transaction/payload records tied at the final highest
  version, regardless of scan order. Identical duplicates choose the lowest offset.
  Off first scans for the requested ID's maximum version, then scans again to
  validate only that version and select its lowest offset. Missing IDs need only
  the first pass. Storage is one maximum scalar and one best candidate, O(1);
  lookup costs at most two full scans, independent of version count. Thus v3A,v4,v3B and
  v3A,v3B,v4 both select v4; conflicts between v4 candidates fail in any order.
  **Source validation obligation:** rejecting conflicting duplicates at ANY accepted
  same-version (including obsolete versions) belongs to ObjectSource. The finder
  does not collect per-object version history. On builds an inventory then checks
  each ID using the same two-pass maximum selection before publishing its local map.
- Both lookup paths call `read_at` for the chosen descriptor and compare the entire
  record, detecting missing or stale locations and mismatched ID/version/tx/payload.
  On construction also validates chosen offsets before publishing.
- **Embedding contract:** initialize On with `refresh` before lookup and refresh On
  after every successful commit or other source change. There is no automatic
  source-change detection; an unrefreshed On map may omit new IDs or retain an older
  still-readable version. Off reads the current quiescent source each time.
- `pub fn stats(&self) -> FinderStats` returns a copy;
  `pub fn reset_stats(&mut self)` returns `()`. Public `FinderStats` has
  `scanned_candidates: u64` and `direct_reads: u64` fields. `stats()` counts candidates delivered by scans and attempted direct reads,
  including failed operations; counts saturate. `reset_stats()` only resets counters.

Validation: a temporary standalone `rustc --edition=2024 -Dwarnings` wrapper
imports the actual `types.rs` and `finder.rs` by absolute path. Both production
smoke builds and unit-test builds pass for indexed-only (logging-zero), scan-only
(logging-undo), and comparison (both finder features). The respective test counts
are 6, 5, and 7. Only the imported types module receives a dead-code allowance;
the finder and all policy modules compile with warnings denied.

Compiled-policy tests cover sparse IDs, updates, refresh, descriptor validation,
conflict permutations, deterministic duplicates, counters, quiescence, and the
one-shot refresh-failure hook. Indexed builds test transactional failed refresh;
comparison adds real repeated switches and failed transitions. Specialized builds
reject disabled construction and mode changes, using a source that panics on any
access (including quiescence checks) to verify early rejection. The fake source's
test-only HashMap models offset-addressed disk records; the Scan policy contains
no map or inventory. These are streaming-source unit tests, not file I/O or
Wasmtime integration tests. Parent-owned engine, log modes, CLI tests, and TLA work
are outside this change.
