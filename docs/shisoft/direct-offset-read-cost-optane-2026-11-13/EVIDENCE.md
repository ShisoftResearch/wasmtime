# Optane read-cost evidence

Canonical performance host: `shisoft@192.168.89.253`, hostname `shisoft-selene`.
All native runs are on that host; plotting and independent archive/source
verification are local analysis. Local AMD/NVMe timing is exploratory and is
not pooled with these results.

[Raw archive](native-evidence.tar.gz): 32,841,027 bytes;
SHA-256 `4bf8265aa64c3b9206baed3812d666e16d84747d5c367b5e71c28757fbaf0d30`.
It holds 26,436 indexed payload paths. The complete embedded index
is also available as [compressed JSON](native-evidence-index.json.gz).

[Server archive receipt](archive-verification.json) summarizes full gzip CRC,
archive membership and per-path byte/hash verification. The [full server
receipt](server-archive-verification.json.gz) retains every checked member.
[Independent local archive verification](local-archive-verification.json)
rechecks the downloaded archive and all member bytes.

[Native verification](verification.json) records:

- 723 qualified main cases: 380 timings, 76 broad count cohorts, 12 matched count
  cohorts, 120 hardware/profile cases, 63 kernel runs and 72 observer controls.
- 105 main smoke cases and two separate perf pilots.
- 182 snapshot cases: 80 smoke, 70 timing and 32 counter cohorts.
- 48 extra fixed/duration, bare/stat controls.
- All 12 final executable hashes; 4,453 compiled source inputs; 9,817 raw receipt
  hashes; 1,060 CPU/NUMA placements and 988 Optane storage placements.
  The 72 standalone kernels/smoke kernels have no storage backing.
- 500 event rows at 100% availability, including pilots and duration controls.
  The main hardware campaign contributes 420 rows. Its 36 profiles contain
  121,162 samples, with zero lost/throttle/unthrottle records.

[Independent source verification](local-source-verification.json) compares every
one of the server's 4,453 recorded compile inputs against local Git source tree
`969209e770b93249c3f44f55bd35e1ad6634f7c4`. All match. Parser revision is
`048b5f89b4a1801ce24a7c2b470cc15d48d9ec2c`; Rust is
`1.100.0-nightly (5db7f4be8 2026-09-01)`. The compiler is an isolated copy on the
server; its default toolchain is unchanged. [build.json](build.json) and
[sources-sha256.json](sources-sha256.json) preserve exact commands and hashes.
Runner-only commits are `5911ceafe0`, `d81bb628ef`, `db38f483a3` and `8955e58f43`;
each campaign also snapshots its runner and hashes its inputs.

The archive preserves commands, stdout/stderr, perf counters and data, raw and
demangled leaf samples, user stacks, JIT maps/code/disassembly, source inventories,
lock/input snapshots, build logs, validation/analysis scripts and failure trails.
Qualified profiles use ordinary user cycle samples; source-line decoding is
unavailable and inlined checks remain combined. Inclusive user stacks are separate
from exclusive leaf shares. No exact additive stage-cost bill is inferred.

Native ELF/object files, Cargo targets, compiler/parser/source trees and input
source tarballs are excluded. Their hashes and revisions remain available.
Executables remain under the server cache's `build-v5/bin/` and
`snapshot-v1/build-v2/`. Sparse persistent images are also excluded; native create,
update, oracle and reopen commands are retained. Snapshot images remain in the
fresh owned Optane data directory recorded in campaign-start.json.

The actual backend is checked **FileBacked on Optane XFS fsdax**. Effective file
DAX was verified with statx at the exact data location; each storage case matches
that device. This is not the separate CLWB/SFENCE backend or a cold-media or
power-loss experiment. CPU14 and private allocation policy use NUMA0, with CPU2
for orchestration. Existing shared code pages can remain on NUMA1; raw numa_maps
preserve this distinction. No host governor or SMT configuration was changed.

The user set `kernel.perf_event_paranoid=2` persistently. Basic normal-user
counters, sampling and explicit user-only DWARF stacks were validated.
[perf-configuration.json](perf-configuration.json) records the sole matching boot
setting and makes clear that no reboot was performed. A perf-capable container
was only a bootstrap access probe; qualified benchmarks run directly as the
normal host user.

Developmental attempts are kept outside qualified campaign coverage:
`development-placement-v1` contains the rejected inherited CPU affinity launch;
`development-perf-script-v1` contains the source-line decoder timeout;
`development-user-callchains-v1` contains the initial kernel-callchain permission
failure. The latter two retain their partial hardware receipts and native output.
They are excluded from the 120-case hardware result. Fixes affect collection,
not reader semantics; the existing primary timings were retained unchanged.

The [reproduction scripts](reproduction/scripts-sha256.json) preserve actual
orchestration, validation, packaging and report generation. They identify this
study's absolute paths and guarded fresh-directory preconditions. Reproduce in a
new owned workspace with the frozen source/compiler/parser/locks, rebuild all
variants, regenerate manifests and use fresh data/result paths. Do not relabel old
hashes or overwrite a finished campaign. See [PROTOCOL.md](PROTOCOL.md) and
[the project host policy](../../../experiments/transaction-components/offset-read-cost/MEASUREMENT-POLICY.md).

Astra's bounded methodology review accepted separate timing/count/profile/kernel
measurements, the duration/ref-cycle control, explicit representation caveats,
offline symbol attribution and exclusion of failed attempts. It is not a proof
of exact inline-phase costs or all concurrency/GC correctness properties.
