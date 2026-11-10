# Isolated policy-store finder

`finder.rs` uses the existing `types.rs` contract. No runtime or engine integration
is implemented here.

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

Validation: a temporary standalone `rustc --edition=2024 --test` harness imports
`types.rs` and `finder.rs` by absolute path. Five unit tests exercise repeated mode
switches, alias-style repeated lookups after updates, explicit refresh, sparse
`u64::MAX` IDs, zero resident entries Off, scan/direct-read counters, stale and
missing descriptors, all six conflict scan permutations for transaction and payload
conflicts at the maximum and superseded older conflicts, deterministic identical duplicates, quiescence,
and scan-failure rollback. All five tests pass. These are fake streaming-source
unit tests, not actual file I/O or Wasmtime integration tests. Parent-owned engine,
log modes, CLI tests, and TLA work are outside this change.
