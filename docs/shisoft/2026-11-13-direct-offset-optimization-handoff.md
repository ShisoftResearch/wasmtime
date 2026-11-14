# Direct offset optimization handoff

Status: this thread has handed off direct-offset optimization. The measurement
campaign is complete; the next barrier redesign was not implemented at the
measured checkpoint. Another agent is investigating the optimization problem.
Keep the research branch and its worktree intact, and coordinate with that agent
before starting overlapping changes or benchmarks. This handoff and the measured
checkpoint are now merged into the primary transaction branch.

## Where the work lives

Primary checkout: `/home/shisoft/Dropbox/Code/Research/wasmtime`, branch
`transaction`. The research checkpoint through `659b76fab4` was fast-forwarded
into this branch, including accumulated GC/component/offset work and evidence.
Its pre-existing Kotlin/toolchain and transactional-memory growth changes were
restored as uncommitted work; do not reset them or include them in another
commit. They are additional changes beyond the frozen measurement source.

The research branch is retained for the other agent's ongoing optimization.
Do not delete it, remove its worktree or move its branch pointer as cleanup.
Later research commits are not included by this checkpoint merge; merge them
separately when ready.

Current research checkout:
`/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13`

Branch: `research/offset-read-cost-2026-11-13`.
Latest measurement/report commit: `2d92a6b4e4`.
Exact runtime source compiled on the server:
`969209e770b93249c3f44f55bd35e1ad6634f7c4`.
The later changes are measurement tooling, collection fixes and documentation;
they do not implement the proposed new reader.

Start with these artifacts, now also available under the primary checkout's
`docs/shisoft/`. Absolute links retain the research locations used by the study;
the exact measured source remains the frozen Git revision above.

- [Optane report](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/direct-offset-read-cost-optane-2026-11-13/REPORT.md): results, mechanisms, CPU samples, all endpoint cases and qualifications.
- [Aspect ledger](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/direct-offset-read-cost-optane-2026-11-13/ASPECTS.md): 26 measured, combined or unexercised aspects.
- [Evidence and reproduction](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/direct-offset-read-cost-optane-2026-11-13/EVIDENCE.md): raw archive, validation receipts, frozen inputs, scripts and excluded attempts.
- [Registered snapshot results](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/direct-offset-read-cost-optane-2026-11-13/SNAPSHOT.md).
- [Proposed barrier redesign](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/2026-11-13-direct-offset-barrier-redesign.md): bounded model gate and implementation obligations; still a proposal.
- [Integration constraints](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/2026-11-13-offset-barrier-integration-notes.md): existing compiler, ABI, mapping, atomic access and boundary behavior.

The original design-only checkout is
`.worktrees/offset-barrier-redesign-2026-11-13`, branch
`research/offset-barrier-redesign-2026-11-13`, commit `d6ce0f3808`.
The design and model artifacts are also present in the measurement branch.
If a worktree disappears, inspect the named Git branch and recreate an isolated
checkout; the committed artifacts are not dependent on its cache directories.
For example, from the primary repository:

```sh
git show research/offset-read-cost-2026-11-13:docs/shisoft/direct-offset-read-cost-optane-2026-11-13/REPORT.md
```

## What direct offsets currently do

A persistent raw reference contains a byte offset relative to an admitted
storage backing, a 13-bit allocation generation, and low tag bits `10`.
The record is four-byte aligned. Its logical identity is still used for
permissions, staged writes and concurrency-control validation.

Allocation generation distinguishes successive uses of reclaimed storage.
For example, an old `(offset 4096, generation 5)` must not read another object
that later occupies `(4096, 6)`. This is not an MVCC version. Generation checking
is a stale-reference defense, not a substitute for keeping legitimate aliases
valid. Raw-word decoding remains at read entry; storage generation and range
facts are authenticated when resolving/certifying a view. A protected cached
view avoids repeating that storage-metadata traversal on every field.
Generation must not silently wrap into a previously admissible reference.

Updates produce new physical versions. Old offsets can follow forward links;
authenticated shortening can skip intermediate links. MVCC selection also uses
predecessors and visibility metadata. Forward cells are rebuildable hints backed
by durable authority: recovery must not trust their persisted contents.
Live roots, heap edges, host references, workspaces, raw stack roots and retained
E references must remain valid before old storage is retired or reused.

The common scalar read currently follows this route:

```text
Wasm tstruct.get / tarray.get
  -> shared runtime builtin and transaction checks
  -> decode the direct reference
  -> find a receiver in the small cache
  -> check active context, staged priority, read permission and selection key
  -> validate retained source admission
  -> project and decode a tagged value from the selected mapped payload
  -> single-version witness validation or exact-version recertification
  -> Rust value / live ABI conversion and scratch result
  -> Wasm typed result extraction
```

The receiver cache currently has eight entries and uses a linear search.
The staged-object lookup is a `BTreeMap`; read permission is a `BTreeSet`.
These checks still occur on the cached path. Native mapping/payload lifetime
is retained by the segment and its cached view. A warm scalar hit does not
acquire a fresh per-object pin or walk the version chain.

A miss/refill can authenticate frame identity/generation, validate storage
geometry, select a version, pin/certify its payload and install a borrowed view.
Long navigation uses an explicit slower path. A reference-valued result can also
need child identity validation or resolution. Staged and volatile cases retain
their dedicated ordinary-value behavior.

The durable value slot is **20 encoded bytes**. The live scratch
`ObjectValueAbi` is a distinct **24-byte** representation. Avoid conflating them.
Both addressing policies use the shared builtin/scratch ABI today. Existing
reference-result shortcuts can already return a live ABI value directly.

Source entry points in the research checkout:

| Concern | File |
|---|---|
| Reference codec and generation | `crates/wasmtime/src/runtime/transaction/direct_address.rs` |
| Cached/direct read orchestration | `crates/wasmtime/src/runtime/transaction/state/direct_chain_read.rs` |
| Segment lifetime and receiver cache | `crates/wasmtime/src/runtime/transaction/state/direct_mutator.rs` |
| Borrowed payload projection | `crates/wasmtime/src/runtime/transaction/persist/direct_address/user_read/borrowed.rs` |
| Version selection and physical resolution | `crates/wasmtime/src/runtime/transaction/persist/direct_address/user_read.rs` and `user_read/collective.rs` |
| Shared builtin and scratch return | `crates/wasmtime/src/runtime/vm/libcalls.rs` |
| Wasm lowering and typed ABI extraction | `crates/cranelift/src/func_environ.rs` |
| Logical root identity to physical handle | `crates/wasmtime/src/runtime/transaction/state.rs`, `transaction_ref_handle_for_object_id_avoiding` |
| Diagnostics and protected helper kernels | `crates/wasmtime/src/runtime/transaction/read_cost.rs` and `read_cost_snapshot.rs` |

## Verified results and what they mean

The canonical performance host is `shisoft@192.168.89.253` (`shisoft-selene`),
Xeon Platinum 8276M. Native cases use CPU14 and NUMA allocation policy0;
orchestration uses CPU2. CPU70 is the SMT sibling. Private allocations sampled
at readiness are on node0; pre-existing shared code pages can remain on node1.
The existing schedutil governor and SMT settings were not changed.

The actual backend is checked **FileBacked on Optane XFS fsdax**. Effective file
DAX and each case's storage device were verified. This is not the separate
native CLWB/SFENCE backend, cold-media latency or a power-loss experiment.
The local AMD/NVMe study is exploratory; do not pool it with server results.

Fresh scalar reads after 64 setup updates, one initial cast:

| Workload | Offsets ns/read | Table ns/read |
|---|---:|---:|
| Single-version, fixed16 transaction batch, five repetitions | 251.03 | 195.68 |
| MVCC, fixed16 transaction batch, five repetitions | 233.11 | 139.54 |
| Single-version, two-second bare window, three repetitions | 153.42 | 122.24 |
| MVCC, two-second bare window, three repetitions | 141.58 | 81.35 |

These include guest loop, wrappers, decoding, polls/refills and transaction
boundaries. They are not physical load latency. Table lookup is amortized by
its receiver/segment cache. Fresh table MVCC reads additionally reuse decoded
historical Rust payloads; recovered table reads use mapped current records.
An encoded-offset versus decoded-table comparison includes that representation
advantage, not only addressing.

The matched fixed/duration control explains why short and sustained windows
must remain separate. Single-version offset stat runs use about 548.54 versus
548.09 cycles/get and 1205.45 versus 1205.45 instructions/get, but cycles/ref-cycles
changes from 0.999 to 1.643. This strongly supports frequency boost as the main
wall-time explanation in this control. No verified GHz value is claimed.
Sustained stat cycles/get are approximately 548 versus 429 for single-version
and 512 versus 312 for MVCC offsets/table: extra CPU work remains.

Important findings:

- Cached scalar reads hit their borrowed view **98.44%** of the time. Refills
  account for about 1.56%. In this fixture, cooperative polls occur about once
  per 64 iterations; that is not a universal per 64-read or wall-time guarantee.
  The implementation budget is 64 poll checks, each covering bounded source
  operators, not a promise about libcall duration.
- Remaining work includes context/staging/permission checks, receiver lookup,
  payload decoding, result construction and shared ABI transport. Inlined work
  remains combined in CPU sample groups; do not invent exact ns for each check.
- Repeated global-get/cast/read is a separate hotspot. Offset MVCC takes
  **2273.53 ns/iteration**, versus **233.11 ns** with the root/cast outside the
  inner loop. Counts show roughly one source lease/frame materialization per
  iteration. It converts logical identity back to a physical handle. The
  difference is not an isolated cast cost.
- The protected fast-admission helper measured **4.65 ns**; it is only one
  primitive, not the whole read barrier. Hot direct encoded decode measured
  **31.18 ns**, table encoded decode **23.49 ns**, and decoded Rust projection
  **9.49 ns** in the same offset-feature binary. Helpers have their own loops,
  guards and batch-frequency behavior and are **nonadditive**.
- At 64 updates, deliberately repeated full physical selection/read measured
  **63.60 us** for a genuine old registered cut and **2.25 us** for the current
  cut. Counters establish 64 versus 0 predecessor hops. Cached field hits avoid
  repeating this selection. The safe selected-record projection helper is not
  the endpoint's cached immutable-view reader.

Validation accepted **723 main cases**, **105 smoke cases**, **two perf pilots**,
**182 snapshot cases** and **48 duration controls**: 1060 accepted native cases.
The 36 profiles contain 121,162 samples with no lost/throttle/unthrottle records.
All 500 checked event rows ran at 100% availability, including pilots/controls;
420 belong to the main hardware campaign. All 12 final binary hashes and 4,453
compile-input hashes were checked. The downloaded archive's 26,436 payload files
were independently verified locally, and all 4,453 source hashes match Git tree
`969209e770b93249c3f44f55bd35e1ad6634f7c4`. Astra's bounded final review found no
blocking claim or methodology issue. This is benchmark qualification, not a new
full-system correctness proof.

## Design status and resumption order

Astra's segment-owned barrier proposal is **not implemented**. Its bounded core
TLA gate passed 48/48 expected outcomes: six exhaustive safe cases, 24 intentional
negative controls and 18 reachability witnesses. The final receipt is
`tests/transaction_gc_tla/offset_direct_barrier/evidence/run-006/checks.json`
in the research branch. This establishes bounded design evidence; it does not
prove native Rust aliasing, OS mappings, arbitrary concurrency, all backends,
full GC correctness or performance parity. New runtime changes need model
checking first where the protocol changes, then native qualification.

If the user resumes, use the existing proposal and the new measurements:

1. Choose one implementation slice and freeze the baseline/source/representation
   controls. Compare against the current optimized object-table path.
2. Establish the offset-only fixed-prefix/publication-decision format and stable
   mapping/atomic-alias contract under the model/native gates. Qualify allocator,
   scanner, copy, publication and recovery behavior before relying on the format.
3. Implement the admitted segment-owned reader and small segment-local selection
   memo. First encounters within its prefix should avoid per-object scopes,
   leases, pins, Arc operations, mapping locks and block-proof cache work. Retain
   dynamic staging/permission/CC checks initially. Bounds, visibility, selection
   and error semantics stay explicit. Keep object-table mode free of an
   offset-only forwarding chain.
4. Address repeated root/reference materialization under a reviewed context,
   staging and invalidation contract. Typed projection/ABI specialization is a
   separate refinement; preserve shared wrappers initially for a fair baseline.
5. Only then consider a JIT fast path or hoisting additional checks. Give both
   policies equivalent representation/ABI controls, as well as actual end-to-end
   comparisons. A failure to match table cost is a failed performance gate.

Do not remove permission, staging, liveness, bounds, generation or semantic
version checks to make a benchmark green. Hoisting needs a proof that the bound
context cannot change undetected. Preserve exact single-version witness
validation and MVCC snapshot semantics, all supported component/collector
combinations, reference identity, recovery and future aliases. Invalidate
memoized native addresses before releasing admission at polls, host calls,
reentry, traps, aborts, publication, workspace changes and mapping refresh.
A generation check cannot replace correct forwarding, root normalization or
retirement of retained E/history. Retain the project's no-backward-compatibility
policy. Original Wasmtime GC remains outside this work's scope.

## Machines and evidence locations

| Location | Purpose |
|---|---|
| Server `/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113/` | Frozen source/parser/compiler, binaries, results and reproduction/analysis scripts |
| Server `/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft/offset-read-cost-i8s6et5f/` | Accepted campaign's owned Optane data and placement witness |
| Local `/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113-mirror/` | Downloaded server evidence and independent verification |
| Local `/home/shisoft/.cache/wasmtime-offset-read-cost-20261113/` | Original local study, server deployment scripts and collection history |
| Research `docs/shisoft/direct-offset-read-cost-optane-2026-11-13/` | Committed canonical report, archive, source/verification receipts and reproduction scripts |

Server campaigns and analysis have completed; no new job is scheduled by this
handoff. `analysis-complete.json` records completion. The user enabled
`kernel.perf_event_paranoid=2` through `/etc/sysctl.d/99-perf.conf`; normal-user
counters, sampling and explicit `--user-callchains` DWARF stacks were validated.
No reboot was performed. Do not change that setting or restart server jobs as
part of another task without a relevant request.

Preserve failure history when reproducing: inherited-affinity launch rejection,
perf 6.8 source-line decoding timeout and the initial kernel-callchain permission
failure are excluded partial attempts. Qualified profiles keep raw IPs/symbols
and offline Rust demangling, with no usable source-line attribution. Source
revisions, parser/compiler/locks, actual storage backend, CPU/NUMA placement,
duration, frequency state and observer overhead all matter. Never overwrite a
finished campaign or reuse its old hashes for a rebuilt binary.

The optional diagnostic features are `transaction-read-cost` and
`transaction-read-counts`. Primary timing builds compile the event counts out.
Do not use their enabled timings as the performance baseline or add helper
kernel times to end-to-end costs. Native ELF/storage images are not inside the
committed archive; their paths/hashes and reconstruction commands are recorded.

Merge preservation backup: `/home/shisoft/.cache/wasmtime-transaction-merge-8h31amlq/`.
It contains the original tracked patch, untracked-file archive, merged-content
expectations and restoration checks. Git backup refs retain the original HEAD
and stashed work. All 23 tracked local changes and 256 formerly untracked files
were verified after restoration; the handoff itself became tracked on merge.

No upstream PR, issue comment or review was opened. Continue new project work
on transaction; leave the research branch/worktree available to its agent.
