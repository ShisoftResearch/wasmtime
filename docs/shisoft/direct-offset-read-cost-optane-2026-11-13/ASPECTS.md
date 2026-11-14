# Read-cost aspect ledger

Standalone kernels and exclusive samples are nonadditive. Combined or unexercised work is stated explicitly. All quantitative values are in REPORT.md and linked CSV/JSON.

| Aspect | Disposition | Evidence |
|---|---|---|
| Guest loop / result ABI | Sampled combined | Guest and builtin bins; empty-loop endpoint |
| Builtin dispatch / return marshalling | Sampled combined | Exclusive source/function bundle |
| Context / TLS / active transaction | Counted; sampled combined | ActiveCheck plus cached-reader bundle |
| Permissions / casts | Counted; measured bundle | Cast-each also includes repeated tglobal.get |
| Root / reference materialization | Counted; sampled | SourceLease/UserAdmission/FrameResolve in matched cast-each |
| Staged priority / own writes | Measured bundle | Own-write endpoint includes real staged update/commit |
| Volatile fallback | Measured endpoint | Volatile-only objects, separate from mapped payloads |
| Receiver cache / key checks | Counted; sampled combined | BorrowedHit, eviction and >8 receiver cohorts |
| Source permit setup / release | Counted; sampled | Admission/cache-owner counters and cold-transaction bundle |
| Fast live admission | Protected helper | Real permit; batch loop includes its oracle |
| Single-version witness check | Counted; sampled combined | WitnessCheck/WitnessValid, not independent ns |
| Canonical version capture | Counted; sampled combined | CanonicalCapture and CC bundle |
| MVCC visibility / representation | Counted; endpoint control | Decoded fresh table history vs reopened mapped payload |
| Forward / predecessor chains | Protected helper; exact counts | Real old/current cuts, H predecessor hops for old |
| Frame / geometry / block proof | Protected helper; counted; sampled | Resolve plus large-array metadata certification |
| Publication outcomes / certificates | Counted; sampled | Included in full physical selection, no independent ns |
| Mapping pins / generation | Counted; sampled | Refill-only pin versus borrowed scalar hit |
| Bounds / range / layout checks | Sampled combined | Array/struct valid endpoints and selected safe projector |
| Scalar codec / tag validation | Hot helper; sampled | Direct/table encoded and decoded Rust projections |
| Child identity / physical reference decode | Counted; reference-heavy endpoints | Alias, host alias and round-robin bundles |
| Polls / invalidation / refill | Counted; included endpoint | Cooperative handoffs with no active GC |
| Recovery / first encounter | Separate endpoints | Read after reopen; scan/open itself outside timer |
| Read-result copies / allocations | Sampled combined; source review | Generic helpers retained; no borrowed payload-copy assumption |
| Pending tmemory, errors, host reentry | Not exercised as active slow paths | Empty checks can still be in shared bundles |
| Concurrent writers / collectors / other backends | Outside scope | No contention or cold-media/PMEM-flush claim |
| Run duration / frequency-related state | Matched 48-case control | Fixed16/two-second x bare/stat; cycles/ref-cycles with no verified GHz claim |
