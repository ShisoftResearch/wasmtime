# Optane server read-cost measurement

The canonical performance host is `shisoft@192.168.89.253` (`shisoft-selene`),
a two-socket Xeon Platinum 8276M. Use CPU14, NUMA bind0; CPU70 is the SMT sibling.
The orchestrator uses CPU2. Do not run builds during measurements. Serialize all
native benchmark processes and keep timing, counts, hardware and kernels separate.

Runtime source is frozen at `969209e770b93249c3f44f55bd35e1ad6634f7c4`, parser
`048b5f89b4a1801ce24a7c2b470cc15d48d9ec2c`, compiler Rust
`1.100.0-nightly (5db7f4be8 2026-09-01)`. The separate runner patch is
`5911ceafe0` plus `d81bb628ef` (allow child binding outside the orchestrator mask). The runtime reader algorithms remain unchanged by this study.
Source and build output are in
`/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113/` on NVMe.
An isolated copy of the matching compiler leaves the server's default compiler
untouched. Build ten main variants and two snapshot-helper variants on the server.
Keep copied executables immutable; verify hashes before and after use.

Use a fresh owned data directory below
`/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft/offset-read-cost-*`.
Confirm effective file DAX via statx. The actual API is the checked **FileBacked**
backend on Optane XFS fsdax, not the separate native CLWB/SFENCE backend. Read
windows use warm mappings and do not measure cold-media latency or power failure.
Each case records its actual storage device and readiness-gate CPU/NUMA policy.

The user enabled `kernel.perf_event_paranoid=2` and `/etc/sysctl.d/99-perf.conf`.
Normal-user stat, recording and sample decoding were checked. The perf-capable
container was tested during bootstrap only; native benchmark runs use the host.
No global governor, SMT, kernel security or existing jobs are changed by the study.
Keep schedutil and the existing SMT configuration in the host metadata.

Planned native evidence: 105 smoke cases, 380 uninstrumented endpoint runs
(19 cohorts x 4 builds x 5 process repeats), 76 broad mechanism cohorts,
12 matched mechanism cohorts, 120 hardware/profile cases, 63 scalar-helper runs,
72 observer-perturbation runs, and 182 registered-snapshot helper cases.
The two pilot cases are separate from qualified results. All successful native
results must pass value/alias/recovery and denominator/count oracles.

Hardware events run in separate core/memory/cache groups with 100% reported
availability. Record profiles at a 2,000,003-cycle period; require no raw lost,
throttle or unthrottle records. Ordinary cycle samples can skid. Exclusive
source/function bins retain all other/unresolved work; inline checks remain
combined, and no exact additive nanosecond bill is inferred from samples.

Primary endpoint timings compile event counts out. Matched count runs measure
actual mechanisms; separate paired runs quantify their timing perturbation.
Hot helper loops have real runtime guards and opaque inputs; they are standalone
throughput estimates and cannot be added to or subtracted from endpoint times.
A real old/current snapshot registration tests historical chain selection.

The local AMD/NVMe report remains exploratory and is not pooled with these results.


Additional collection fixes are `db38f483a3` (defer source-line symbolization)
and `8955e58f43` (request user-only DWARF callchains explicitly). Perf6.8's
addr2line path timed out on these Rust binaries; raw IPs/symbols are retained
and demangled offline. Source-line attribution is unavailable in the qualified
profiles; inlined checks stay combined. Partial attempts are preserved outside
the qualified hardware campaign.

A further 48-case control compares fixed16 and two-second read windows, each
with and without a cycles/ref-cycles/instructions group, over three alternating
repetitions for all four bare variants. JIT capture is disabled in every
condition while JIT-map configuration stays enabled. No GHz or single causal
explanation is inferred from the frequency-related ratio alone.
