# Isolated policy-store finder

`finder.rs` owns one indexed finder using the shared `types.rs` contracts.
`finder/indexed.rs` owns the retained `BTreeMap<u64, Candidate>`.
`object-table-indexed` is required in every valid package build. There is no
scan policy, table-mode enum, or mode-switching API. Persistent storage offset
pointers are not implemented here.

`ObjectFinder::default()` constructs an empty index without I/O. The embedding
must call `refresh` before reading and after every successful commit or source
change. Lookup does not detect new versions automatically: an unrefreshed index
can retain a still-readable older descriptor or omit a new ID. The coordinator
refreshes after each write and blocks reads after any write/refresh failure
until reopen resolves the operation.

`refresh` builds and validates a local map before publishing it. Failures retain
the old descriptors. Source operations require quiescence; the embedding must
keep the source stable throughout each operation, including all scan passes.

Construction chooses the highest semantic version per object. The shared
`finder/stream_selection.rs` primitive makes two constant-space passes to select
and validate the final maximum, independent of input order. Differing transaction
or payload records tied at that version fail; identical duplicates select the
lowest offset. Conflicts at obsolete versions belong to source validation.
Index construction and recovery may scan; live lookups use only the retained
index followed by `read_at` and never scan.

Each chosen descriptor is checked against the entire record: ID, version,
transaction and payload. Missing or inconsistent locations fail both construction
and lookup. This validation preserves the indexed policy independently of any
future addressing implementation.

`stats() -> FinderStats` returns saturating counters for candidates delivered by
scans and attempted direct reads, including failed operations. `reset_stats()`
resets only those counters. The test-only one-shot refresh failure hook remains.

Six finder unit tests run in both default and comparison builds. They cover sparse
IDs and aliases, updates and explicit refresh, direct lookups with a failing scan
source, stale/missing descriptors, conflict permutations, deterministic duplicates,
counters, quiescence and preservation after failed refresh. The fake source's
HashMap models disk records; the production index is a BTreeMap. These tests do
not claim Wasmtime runtime integration or persistent offset-pointer semantics.

See the [current package validation](README.md#current-validation) for full Cargo
and feature-matrix counts. Historical frozen evidence remains unchanged.
