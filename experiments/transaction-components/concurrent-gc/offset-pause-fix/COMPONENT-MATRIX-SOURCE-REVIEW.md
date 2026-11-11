# All-component plan and harness: source-only GO

2026-11-11. No blocking source/scope defect found in the reviewed plan generator,
Cargo feature selection or compiled-component reporting. This is **not** compiled
qualification, a completed benchmark, or native integration of standalone policies.
No Cargo invocation, native edit or remote command was performed by this lane.

Read and evaluated `gc-comparison/component_matrix.py::plan()` in memory:

- 28 build profiles: seven CC policies, two visibility modes, two address modes.
- 756 unique requested native composition cell IDs: each profile times three
  collectors, three storage paths and three logging choices.
- 168 ordinary native checked-file candidate/media cells; 588 explicitly
  unsupported cells with reasons for absent logging and/or native-PMem adapter.
- Ten workloads per candidate cell and three repetitions: 5,040 planned trials.
  Reference natural scheduling is synchronous; it does not imply interleaving.
- Separate concurrency, logging, offset harness, auxiliary and PMem suites remain
  visible rather than being misrepresented as native cross-product integration.

The seven CC feature names match the actual runtime inventory. Driver dependency
defaults are disabled; per-profile arguments also disable driver defaults and
select one CC. The explicit dependency feature set plus default lock-based CC
equals the runtime default set plus Reference and Parallel features (both set
differences empty). Thus the old baseline root feature closure is preserved.
No missing/conflicting CC build was run in this review.

`main.rs` obtains `TransactionBuildComponents::compiled()` from the linked library
and reports actual CC, visibility and addressing. It does not echo requested
labels as proof. The CC benchmark's existing backend and workload spellings match
the generator. The generator produces plans, never executes measurements.

`ALL-COMPONENTS.md` now names exact capability exclusions: Reference rejects
interleaved/incrementally sliced collection; Parallel is unavailable in an
offset-moving build; Reference does not move direct offsets; Retained supplies
that moving-offset capability. Stable-name table relocation is distinct and is
advertised for all three collectors. Ordinary 168 cells exclude offset-moving
builds; movement is a separate extension with explicit unsupported combinations.

PMem reporting correctly distinguishes file-backed GC on XFS DAX from internal
RequireDaxPmem/X86Clwb paths. `PMEM-RESULTS.md` reports static CLWB/SFENCE evidence
but explicitly false debugger execution witness because GDB was unavailable.
This review does not independently rerun or qualify the parent's hardware results.

The companion JSON hashes the reviewed generator, driver source/manifest, runtime
feature/capability sources and scope documents. Those hashes identify this review,
not a tested executable. Final qualification still needs compiled source-exclusion,
actual per-row components, graph/recovery checks, executable/toolchain/source
hashes and evidence for each requested cell. Final timings must remain serialized.
