# Aspect ledger

Each phase is identified below. Bundled samples and standalone helper estimates do not form an additive wall-time bill. An unseparated or unexercised phase is stated explicitly rather than assigned zero.

| Aspect | Evidence class | Measured evidence | Interpretation |
|---|---|---|---|
| Guest execution and typed result extraction | Sampled combined | Guest/JIT sample bin; empty loop 0.71 ns/iteration | Loop, generated ABI loads/checks and poll checks share guest code; no exact extraction-only ns. |
| Builtin entry, active checks, return ABI and scratch | Sampled combined | 22.1% single / 26.1% MVCC offset fresh scalar CPU samples | Dispatch/context/return marshalling are bundled; both addressing modes pay shared machinery. |
| Transaction/thread/snapshot context | Counted + sampled combined | ActiveCheck and orchestration sample bins | Inlined context, permission, key and result work cannot be given separate exact ns. |
| Permission casts | Measured workload bundle | scalar_cast: 573.08 ns single / 985.35 ns MVCC offsets | This fixture also reloads tglobal each iteration; it does not isolate a cast. |
| Root / live-reference materialization | Counted + sampled | MVCC scalar_cast: 1.0001 scope leases and 1.0157 resolves per field | Logical selected root is converted back to an offset through current source metadata. |
| Staged / own-write priority | Measured endpoint | own_write: 2378.31 ns single / 2830.45 ns MVCC per iteration | Includes staged reads and actual update/commit; not pure lookup latency. |
| Volatile reference fallback | Measured endpoint | volatile: 175.27 ns single / 183.19 ns MVCC offsets | Ordinary volatile-object path; no persistent load claim. |
| Receiver cache and key checks | Counted + sampled combined | 98.44% borrowed hits in scalar run; >8 receiver working set ledger | Cache/key/staged/permission/result orchestration bundle is 27.5% / 27.6% of fresh scalar samples. |
| Actual source permit entry / release | Counted + sampled | UserAdmission, CacheClearWithOwner; cold transaction about 6.4 us | Cold transaction includes all begin/root/cast/read/end work; no entry-only ns is inferred. |
| Fast live admission validation | Standalone protected kernel | 1.06–1.07 ns median | Actual runtime/permit, batch loop and oracle; not full read-barrier cost. |
| Single-version witness fast check | Counted + sampled combined | WitnessCheck/WitnessValid and CC sample group | Atomic witness validation is inlined; not independently timed. |
| Canonical exact-version certification | Counted + sampled | About 1.56% per field precast; 1 per field cast-each single-version | Authority/mutex sample bin includes other version/CC operations; no fabricated capture-only ns. |
| Fixed-snapshot selection and representation | Counted + measured | Fresh table MVCC historical-cache hits vs mapped current after reopen | 35.10 -> 54.27 ns table endpoint is a representation/control contrast, not a causal subtraction. |
| Forward / predecessor chains | Registered-cut native kernel + counts | 64 history: old 21.447 us; current 0.863 us per full selection+read | Direct physical selection on every operation; not every cached Wasm field load. |
| Frame / geometry / block proofs | Standalone kernel + sampled + counted | Frame resolution about 245 ns; ten-block array cases | Resolve includes current frame authentication; large-range proof checks metadata, not all payload bytes. |
| Publication outcome / certificate lookup | Counted + sampled | Old H64: 64 predecessor hops / 65 outcome checks / 66 cert lookups per selection | Not separately timed; included in physical selection kernel. |
| Mapping pin and mapping generation | Counted + sampled | Pin about 1.56% per scalar field; mapping generation counter distinguishes cache creation | No pin on borrowed scalar hits; pin-only wall time remains unseparated. |
| Mapped range / kind / index bounds | Sampled combined + array endpoints | Borrowed projection bounds/result bin; valid array cases | Native projection helper about 45 ns is a different protected path, not bounds-only cost. |
| Scalar tag/canonical decoding | Standalone helper + sampled | Direct 17.02 ns / table encoded 12.22 ns / decoded Rust projection 2.28 ns | Same offset-feature binary; loop/scalar extraction included; estimates are nonadditive. |
| Physical reference decode and child identity | Counted + sampled + reference-heavy workloads | ReferenceDecode, ChildCacheHit/ChildResolve; alias/host-alias ledger | No isolated null/i31 endpoint; reference-heavy workload includes parents/arrays/casts. |
| Poll / cache invalidation / refills | Counted + included endpoint cost | MutatorPoll about 1/64 scalar iterations; borrowed miss about 1.56% | Poll timers are not collected per event; no GC was run at these handoffs. |
| Recovery and first encounter | Measured read endpoint after recovery | Offset MVCC 78.94 ns reopened; first single-read call cohorts separate | Recovery scan/open itself is outside timed read window; no page-cache-cold claim. |
| Read-wrapper allocations / copies | Sampled helpers and source review | Copy/allocation/general helper sample bin retained | No encoded-byte copy is assumed on the borrowed hit; object/result transport still exists. |
| Mixed pending tmemory flush, traps/aborts, host callback reentry | Not exercised as active slow paths | Counter zero or no timed fixture | Empty checks may remain in shared bundles. No zero-cost claim or error-path latency. |
| Concurrent writers/collectors, other CC/storage backends | Outside this measurement scope | One lock-based policy, idle retained collector, file-backed local NVMe | No contention, collector-pause, PMEM/Optane or full component-matrix claim. |
