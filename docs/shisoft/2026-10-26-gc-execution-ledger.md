# Persistent GC execution ledger

Objective: implement every milestone in the
[completion plan](2026-10-26-persistent-gc-completion-plan.md).
Status: revised scan-based prototype plan completed; see the final checkpoint below.
Earlier entries preserve the state and failures at their respective checkpoints.

## Current acceptance contract

Use the revised [completion plan](2026-10-26-persistent-gc-completion-plan.md):
fully resident object table, scan recovery, no object-table cache/radix directory,
and no newly imposed default GC/recovery buffer caps or spilling. Correctness
and measurements come first. Earlier cache/radix/bounded-memory reports below
are historical evidence; they are not current acceptance requirements.

## Baseline preservation

The preceding coupled implementation, protocol models, regression tests, and
validation reports are saved in commit
`cf7cb4c83d73cc1b9a76b108ad6498144b297bf9`.
Subsequent work uses branch `persistent-gc-completion-2026-10-26` in
`.worktrees/persistent-gc`.

A separate clean checkout at `.worktrees/persistent-gc-baseline-verify` verifies
that commit without relying on later edits. Cargo uses the existing shared
target directory; dependencies come from the local offline Cargo cache.

| Fresh baseline check | Evidence | Result |
| --- | --- | --- |
| Default library suite | `/tmp/transaction-gc-completion-baseline-default.log` | 1,395 passed; zero failed; nine ignored; 71.76 seconds |
| MVCC library suite | `/tmp/transaction-gc-completion-baseline-mvcc.log` | 1,534 passed; zero failed; nine ignored; 74.95 seconds |
| Existing formal models | `/tmp/transaction-gc-completion-baseline-tlc/report.json` | All 51 expected outcomes matched; current model/config hashes verified |

The durable [baseline evidence artifact](gc-evidence/2026-10-26-baseline.json)
records source/tool hashes, test summaries, commands, tool versions, and the
clean-checkout check. This closes baseline preservation/reproduction; milestone
1's full resource accounting remains in progress.

## Requirement tracking

The evidence column must point to executed checks, measurements, or implemented
code. A design or passing narrow test alone cannot close a broader requirement.

| Plan milestone | Required completion evidence | Current status |
| --- | --- | --- |
| 1. Preserve and measure baseline | Saved commits and clean-checkout verification; actual allocation/write ledgers | Complete; baseline evidence below and final memory/write reports |
| 2. Scan recovery authority | Recover after source/history retirement without a durable lookup map | Complete; control-retirement, resume/reuse and final reopen evidence |
| 3. Resident table and lifetimes | Fully resident sparse table; obsolete record reuse; stable IDs, aliases and floors | Complete; retention regression and 160 final same-Store rounds |
| 4. Sustained reclamation | Dependency-aware retirement; capacity refusal; physical generation reuse | Complete; 240 final larger file/multi rounds plus earlier qualification |
| 5. Resumable cleaner | Main-log progress batches; large-record range copies; multiple regions and faults | Complete; durable protocol checkpoints and final default/MVCC suites |
| 6. Efficiency | Actual primitive writes, allocation/overlap and scan costs; measured redundant synchronization removal | Complete within the explicitly reported metrics; memory/write reports and raw phase timings |
| 7. Qualification | Full suites and realistic recovery/resource matrix with source binding | Complete; final completion evidence, with ignored counts and measured scope explicit |

## Execution rules

- Keep quiescent admission and existing identity/version guarantees throughout.
- All persistent GC records remain in the existing main-log durability path.
- Run new protocol gates before dependent implementation. Keep source hashes,
  expected negative controls, and actual execution evidence.
- Commit coherent verified increments. Existing upstream contribution policy
  remains in force; work here does not publish upstream contributions.
- Report unsupported measurements explicitly. File-size growth is not the same
  measurement as bytes written, and a cache reservation is not measured RSS.
- Keep the full seven-milestone objective active until requirement-by-requirement
  verification proves it complete.

## Instrumented baseline and incremental-directory verification

Commit `13a7ea3b952df7eca088624dd7b0574b6908a81b` adds the file-backed
I/O observer and deterministic measurement harness. A clean detached checkout
passed 1,397 default and 1,536 MVCC library tests (zero failures; ten ignored
in each configuration). Both measurement runs completed 36 GC rows and twelve
whole-scenario summaries. The [instrumented baseline artifact](gc-evidence/2026-10-26-instrumented-baseline.json)
records exact commands, hashes, storage location, and results.

The six measured scenarios cover unchanged heaps, few updates, root removal,
churn, large root sets, and large arrays, at sizes 32 and 128 for three rounds.
Sparse numeric identities are covered by directory correctness tests, not by
this public harness. The observer counts successful mapping writes and requested
flush coverage; those are not device-write bytes. Process RSS/high-water values
include application and JIT state and do not establish component memory bounds.
Live/obsolete/pinned byte classification and component peak accounting remain
open requirements for subsequent milestones.

The independent incremental-directory formal gate passed all 24 expected
outcomes before dependent runtime implementation. Its model/config hashes are
preserved in the [formal evidence](gc-evidence/2026-10-26-incremental-directory-tlc.json).
The prior relocation suite also passed all fourteen expectations using the
updated driver, whose terminal state-cache cleanup preserves logs and reports.

The new real-Store unchanged-directory regression failed against the old writer
(one replacement page, 424 payload bytes) and passes with stable-key reuse.
The focused command `cargo test -p wasmtime --lib --offline -j4 directory -- --test-threads=4`
passed **63 tests**, zero failed, in 2.18 seconds. Evidence:
`/tmp/transaction-gc-incremental-directory-targeted-2.log`.
Coverage includes fixed-path updates, sparse identities, constant-depth root
validation, format migration, shared-page preservation, obsolete/orphan page
retirement, actual chunk generation reuse, and reopening after physical removal.

Integration review caught a typed-membership bug: the cut-tree reader's unknown
format fallback would retain every obsolete version-two directory page. The
combined predicate now recognizes supported directory pages before falling
through to cut membership. A memory-store regression and real-file retirement
fixtures cover this behavior. The full default library suite subsequently passed **1,414 tests**, zero failed,
ten ignored, in 44.28 seconds (`/tmp/transaction-gc-incremental-directory-default.log`).
The MVCC library suite passed **1,553 tests**, zero failed, ten ignored, in
47.48 seconds (`/tmp/transaction-gc-incremental-directory-mvcc.log`).
The [runtime evidence](gc-evidence/2026-10-26-incremental-directory-runtime.json)
binds these runs to commit `fc3bc847e4c8e1f66cebf432537869747ae7ea60`.


### First measured candidate: fixed-width radix indexes

Clean-checkout default measurements at `fc3bc847e4` completed all 36 GC rows
and twelve scenario summaries, validated by the frozen schema-3 runner and
comparison tool. MVCC measurements also completed all 36 rows and twelve summaries on the same
clean commit. Both runs passed the frozen comparison validator.
The [measurement evidence](gc-evidence/2026-10-26-incremental-directory-measurements.json)
records source/ledger hashes and final-round metrics for all cases.

Unchanged directories wrote zero replacement pages in all rounds at both sizes.
At size 32, GC-call successful mapping writes fell from 32,270 to 27,550 bytes;
at size 128, from 45,134 to 27,550 bytes. This excludes setup and is explicitly
application mapping traffic, not device traffic. Whole-scenario totals remain
available separately in the complete comparison JSON.

The changed-directory measurements exposed a regression: fifteen fixed-width
ancestor pages cost more than the old small positional tree. In the final
few-updates round, directory payload rose from 4,504 to 23,744 bytes at size 32
and from 17,152 to 23,744 bytes at size 128. Root-removal/relocation also increases
writes. Read traffic increases even for unchanged captures. Fixed-path bounds
alone do not establish write efficiency. A compact bitmap index encoding is
being implemented and must be tested/measured as a new candidate; milestone 2
remains open pending that comparison. The full seven-milestone goal remains active.


The compact-format regression is reproduced before the fix in
`/tmp/transaction-gc-compact-directory-red.log`: the existing public Store
fixture updated one logical object and wrote sixteen directory pages with
22,080 payload bytes, failing a new 4 KiB small-update bound. The old 64 KiB
assertion checked only the coarse burst ceiling and did not prevent this
amplification. The reproduction ran on the fixed-width commit plus only this
test assertion; the clean verification checkout was restored afterward.


### Compact-index follow-up

The writer now emits `DGI3` bitmap-selected child links and retains explicit
`DGI2` reads. Fixed-width indexes migrate once; equal `DGL2` leaves remain shared.
The compact layout preserves stable ranges, counts, exact page identities and
the already-gated publication/retirement protocol. One-child indexes shrink
from 1,488 to 168 encoded bytes, without increasing the worst-case 24,448-byte
append burst or builder reservation.

All **67 directory-focused tests passed**, zero failed, in 1.03 seconds:
`/tmp/transaction-gc-compact-directory-focused-2.log`. This includes the real
Store's newly enforced 4 KiB small-update payload bound, independent fixed-width
fixtures, corrupt/truncated bitmaps, pre-I/O length validation, empty recovery,
and actual retirement/reuse. The initial integration run exposed an 84-byte
minimum-root assumption; the supported compact empty root is 80 bytes. The
format-dispatch guard now admits that framed size while each schema retains
its structural checks. Physical tests assert the new writer magic.

A 32-object core hot-update test now writes 4,032 payload bytes (4,736 encoded),
compared with 23,744 payload bytes in the measured fixed-width candidate.
These are different evidence scopes: the core byte test is not a new end-to-end
benchmark. Full default/MVCC runs and identical-workload measurements for this
follow-up remain pending, so milestone 2 stays open.


## Next implementation contract

The [bounded object-directory contract](2026-10-26-bounded-object-directory-contract.md)
is a proposal for milestone 3, not implemented behavior. It covers demand reads,
real cache eviction, stable aliases and rooted types, source-generation leases,
MVCC predecessors, bounded overlays and reconstruction, aggregate budgets and
capacity errors. It requires a coherent caller migration before removing eager
startup installation.

Its formal gates are deliberately separate: initial cache/lease changes preserve
existing process-epoch version reservations, while proposed durable reservation
blocks and floor checkpoints require a later new protocol gate. Existing
process-local burned-version maps do not establish a restart guarantee. The
formal worker is developing separate cache, derived-spill and durable-floor
models; none has yet passed the independent implementation gate.


## Milestone 2 validation completed

Compact candidate `f6d3557109` passed the clean-checkout pipeline: **1,418 default**
and **1,557 MVCC** library tests, zero failures and ten ignored per configuration.
Each configuration completed all 36 measured GC rows and twelve whole-scenario
summaries; both comparisons against the frozen baseline passed validation.
The [validation report](2026-10-26-incremental-directory-validation.md) and
[compact measurement artifact](gc-evidence/2026-10-26-compact-directory-measurements.json)
record scope, hashes, actual bytes, bounded-path evidence and remaining limits.

This closes the incremental-directory implementation/qualification milestone.
It does not close milestone 1's remaining component/pin accounting or any of
milestones 3–7. In particular, small-heap framing/relocation/churn overhead,
unbounded runtime metadata, full recovery RAM and application metadata random
writes remain explicit requirements. The next runtime change must pass the
bounded-access gate before implementation; new formal models are still work
in progress and are not accepted evidence.


## Milestone 3: initial formal gate and implementation in progress

The independently rerun initial cache/lease gate matched **32/32 outcomes**:
six positive checks, twenty fault controls and six reachability witnesses.
All 37 frozen executable input hashes and every evidence-log hash were verified.
The [Gate A evidence](gc-evidence/2026-10-26-bounded-metadata-a-tlc.json) records
commands and state counts. The three finite models deliberately check fixed
one-crash trajectories (113, 21 and 47 distinct states in their positive searches),
not all cache histories. They separate live-process burned floors from restart
reconstruction of actually recorded versions. This gate passed before the new
runtime primitives were authorized.

The separate spill/reservation component gate independently matched **20/20**
expected outcomes; its [evidence](gc-evidence/2026-10-26-bounded-metadata-b-components-tlc.json)
does not prove joint object/root/floor checkpoint cuts or frontier coupling.
A separate coupled model is required and in progress before floor-record runtime
implementation. No durable reservation-block guarantee is attributed to today's
process-local maps.

Initial runtime work now provides owned metadata independent of slots and raw
metadata lookup in both production immutable indexes. Overlay/tombstone selection
precedes external access, and unsupported source-independent access fails explicitly.
The real-file relocation fixture now preserves a derived recovery index while
its obsolete object source is physically retired: raw metadata lookup/iteration
still succeeds, while materializing that old source fails. The focused directory
suite passed **67 tests**, zero failed, in 1.05 seconds
(`/tmp/transaction-gc-owned-metadata-focused.log`).

This is an intermediate integration result. Source leases, generation-checked
heap cells, owner budgets, guarded object access and type/alias separation are
being connected. Eager startup installation remains until all direct callers and
default/MVCC visibility paths support real eviction. Neither this primitive gate
nor metadata-only lookup closes milestone 3 or enables a bounded-cache claim.


### Initial bounded-access primitives: full suites passed

The current primitive increment passed **1,452 default** and **1,591 MVCC**
library tests, zero failures, ten ignored each (45.04 and 48.57 seconds).
The [primitive evidence](gc-evidence/2026-10-26-bounded-access-primitives.json)
binds runtime source hashes and test logs; separate focused runs passed twelve
heap-limit tests, six cell tests, fifteen lease tests, 71 directory tests and
39 heap-related tests. These filter counts overlap and must not be summed.

Record metadata now reuses bounded generation-checked cells. Stale handles cannot
read or discard a replacement, exhaustion does not wrap, and failures preflight
cell/payload/backing reservations before installation. Limits and usage distinguish
cell capacity, raw volatile region extent, installed decoded-vector capacity and
transient construction reservations. These are not full owner peak-memory claims.

Source leases and retirement exclusions share the GC admission interlock.
A live guard blocks physical overlap even under a new generation. Dropped
unresolved intents quarantine their span; bounded discovery and explicit backend
outcome resolution allow recovery to release the correct attempt. Physical
callers and actual record-view guards still need complete migration before
this becomes an end-to-end storage protection claim.

Raw metadata lookup drops the authority mutex before immutable backend I/O,
preserves overlay/tombstone precedence, and does not grant read permission or a
source lease. A lock-probe regression and real-file retired-source regression
cover those separate properties.

Remaining first-patch work includes the owned record-access facade, all resident
slot callers, stable type/alias bindings and actual eviction. Caller-retained
payloads/free helpers/callback allocations remain uncharged; compaction overlaps
old/new owners and a remap map; backend metadata/reallocation overhead is not
counted by raw arena extent. Volatile discard currently reuses record cells but
leaves the raw arena append-only, so bounded live churn can still exhaust its
backing cap. These are concrete follow-ups, not resolved bounds. Startup still
materializes every current object and may hit the new resident-cell cap; lazy
startup remains required. The entire seven-milestone objective stays active.


## User-directed simplification: revised acceptance contract

The user explicitly dropped object-table caching and the radix directory, chose
scan-based reconstruction with a fully resident object table, and deferred new
GC/recovery working-buffer caps/spilling until performance measurements justify
them. The completion plan now reflects these decisions. Previous milestone-2
completion and initial bounded-access proof results are historical evidence,
not completion of the revised scan-recovery milestone.

Rejected uncommitted cache/facade/budget work was archived outside the repository
at `/home/shisoft/.cache/wasmtime-gc-design-archive/rejected-object-cache-2026-10-26`.
The radix runtime implementation and its dedicated tests are being removed.
The older positional mapping checkpoint remains a transitional recovery authority;
removing that remaining mapping publication/reclamation dependency requires the
new scan-authority protocol and tests. It is explicitly not the final solution.

The object table is allowed to use RAM proportional to resident objects. Existing
identity/version/source-protection fixes and volatile body reclamation remain
relevant. No whole-runtime or working-buffer memory bound is claimed. The full
revised seven-milestone objective remains active and incomplete.


### Simplification verification

The pending radix removal restores only the pre-radix positional safety path;
that still writes a mapping checkpoint and does not finish requested directory
removal. The new scan-authority protocol must replace that dependency before
removing it. No cache, eviction or lazy-loading implementation is enabled.

Focused tests passed: 14 `volatile_arena`, 53 `object_heap`, 50 `directory`.
The full default library suite passed 1,445 tests, zero failed, ten ignored,
in 72.67 seconds (`/tmp/transaction-gc-simplified-default.log`). MVCC validation
passed 1,584 tests, zero failed, ten ignored, in 75.58 seconds
(`/tmp/transaction-gc-simplified-mvcc.log`). Default heap/arena limits now use checked representation/host limits,
not new 32/64/128 MiB working-policy caps. Explicit small-limit fault tests remain.

The retained arena patch reuses released volatile bodies without moving live
bodies or remapping ObjectIds. The user requested simple correctness and actual
measurements; counters remain observations, not a default memory-bound claim.

The additional `directory_snapshot_rejects_removed_radix_formats` fixture passed
after both full runs (one test; no subsequent production changes). Removed DGI2/
DGI3 experimental formats fail explicitly; this patch does not migrate them.
`rustfmt --check` on changed production modules and `git diff --check` passed.
Exact source and test-log hashes are recorded in
`2026-10-26-gc-simplification-evidence.json`.

Safe rollover of the replacement GC control evidence is also required: retaining
a new receipt stream forever is only an intermediate implementation, not final
completion of storage reclamation. Publication must carry forward all necessary
recovery/progress facts before old evidence is physically retired or reused.

### Additional mixed-size lifetime qualification and scan proof smoke

After commit `61835e715a`, added
`volatile_arena_heap_seeded_mixed_size_churn_preserves_all_survivors`: three
fixed seeds, 4,096 replacements each, 32 live slots, ten array lengths including
zero and allocation-size boundaries. An independent expected-value/location
list checks every survivor periodically and at the end; each replaced handle
must fail reads and cannot free its replacement. Final occupied/slack/debt
counts must be zero. This tests volatile storage, not persistent recovery.

Focused default and `transaction-mvcc` runs both passed (one test per run).
Command: `cargo test -p wasmtime --lib --offline -j4
[--features transaction-mvcc] volatile_arena_heap_seeded_mixed_size_churn
-- --test-threads=1`, using the shared target directory. No production source
changed after the previously recorded full suites. Final rustfmt change was
whitespace only.

- `/tmp/transaction-gc-mixed-arena-default.log` SHA-256 `19f030ebfe725013b58876d12530b6ac74f2135ae3b91711c33b62ec37cf767f`.
- `/tmp/transaction-gc-mixed-arena-mvcc.log` SHA-256 `a59a508d564a42e1a8ed6632976926c08f129eb4e5c5de64d83948d6ee9833d0`.

Coordinator independently copied and ran the preliminary scan copy-certificate
TLA model in `/home/shisoft/.cache/wasmtime-gc-tlc/scan-copy-parent-smoke`.
TLC checked 2,015 distinct states (2,654 generated), depth 25, with no errors.
This is a smoke check of atomic protocol transitions, not the complete new
formal gate or evidence of runtime scan recovery. Fault controls, graph
liveness, prefix receipts, control rollover and implementation validation
remain open.

- Frozen `CopyCertificate.tla` SHA-256 `70276c36182453394c8e12a4048753eb8494e02bfd41105f68e41ce657a118f4`.
- Frozen `CopySafe.cfg` SHA-256 `986a39aa6b23ce822224adb6cd304dfe2060228fa57f08ff52a2b3bb560581c1`.
- Frozen `run.log` SHA-256 `a52cee14ebcb056c8f609c119f26f310865df8da1207861b7795e8fe89b9ab6e`.

### Scan control-rollover component check

Added `tests/transaction_gc_tla/scan_control_rollover/`: a finite three-generation
control-authority model, eleven named configurations and a frozen-input runner.
All eleven expectations matched at
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-control-rollover-first/report.json`.
The safety check exhausted 171 distinct states; eight deliberate faults failed
the exact named invariant; two separate reachability witnesses demonstrate
retirement/reuse and committed lost acknowledgement. Independent worker review
is pending. The README lists abstraction boundaries: this does not authorize
replacing the runtime checkpoint until bootstrap, receipt closure, copy-proof
and nonobject dependencies are established together.

Independent execution reproduced all eleven outcomes in
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-control-rollover-independent-8c1bd83e370d`.
Coordinator compared every executable source hash to the current files and
preserved the report in `gc-evidence/2026-10-26-scan-control-rollover-tlc.json`.
This is independent execution of the component model, not completion of the
remaining physical-bootstrap or complete scan-recovery gate.

### No compatibility decision and scan-native certificate representation

The user explicitly requested **no backward compatibility anywhere**. The active
plan now requires rejecting old storage rather than retaining legacy readers,
migration or fallback paths. The current old runtime remains an unfinished
transitional implementation until its new publication/recovery path replaces it.
No new compatibility path is being added.

Before the isolated GCRL2 representation work, the coordinator independently
executed all twelve fault variants of the frozen CopyCertificate model. Every
variant failed at its named invariant; report and frozen inputs are in
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-copy-parent-controls/`. Together with
the earlier independently executed positive model this qualifies the limited
representation/provenance component, not root tracing, receipt discharge,
physical bootstrap or the final runtime switch.

Independent rollover review found a runner input race: sources were read once
for hashing and again for freezing. Fixed it by hashing and executing the same
read-once byte snapshots. All eleven outcomes matched again in
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-control-rollover-snapshot-fix/`.
Prior independent results had matching executed-source hashes and remain valid.

The isolated 264-byte GCRL2 codec passed four focused tests in both default and
MVCC builds. Tests cover successive-copy origin preservation, every truncated
length, extra bytes, reserved padding, old magic, identity/lineage validation,
and malformed semantic fields supplied directly to the decoder. Command:
`cargo test -p wasmtime --lib --offline -j4 [--features transaction-mvcc]
gc_certificate -- --test-threads=1` with the shared target directory.
The codec is compiled but has no publisher/recovery callers yet, so these are
representation tests rather than end-to-end scan-recovery evidence.

- `crates/wasmtime/src/runtime/transaction/persist/gc_copy/certificate.rs` SHA-256 `43af2017b26e13da9b44a5e3e3cd6f1c05f98c0e430713df48db1a242f4c473e`.
- `/tmp/transaction-gc-certificate-codec.log` SHA-256 `1379142558e7c3e3eec3df096ccc94131bee381b29a4566d626f9b521d07a40f`.
- `/tmp/transaction-gc-certificate-codec-mvcc.log` SHA-256 `96ddfe6f693987d2fa11ca7495db177f69e2b33d92ea394f1763fe46413f86d3`.

### Full copy-component gate and scanner provenance

Coordinator independently executed the frozen copy-component suite: **18/18**
outcomes matched (three positive, twelve fault controls, three reachability
witnesses), with each positive exploring 2,015 states. All executed input hashes
were compared to worktree sources before preserving
`gc-evidence/2026-10-26-scan-copy-tlc.json`. The runner now snapshots model,
configs, manifest, itself and the TLC jar and executes those exact bytes.
Graph liveness and physical receipt/rollover composition remain open.

`CommittedStreamCursor` now emits `CommittedPublicationIdentity` with scoped
transaction ID, exact final LP address/generation/sequence/entry, and ordinal
counting every transaction entry. The final LP is known before any entry is
emitted. A new test spans blocks, abandons an uncommitted prefix, repeats a
logical ID in a later transaction and compares four slice sizes. Five scanner
tests passed in each default/MVCC focused run. Full library validation is in
progress. The current downstream old directory reducer still discards this
new metadata; carrying it into the scan-native resident winner is remaining
integration work, not completed by this event change.

Full scanner-provenance qualification finished successfully before whole-directory
removal began. Exact terminal results and log hashes:

- default: `test result: ok. 1452 passed; 0 failed; 10 ignored; 0 measured; 0 filtered out; finished in 72.20s`; SHA-256 `553ba467bd655fd4811b375a10280a510b188af628c5c4ccf7aead1f2ad0caac`.
- mvcc: `test result: ok. 1591 passed; 0 failed; 10 ignored; 0 measured; 0 filtered out; finished in 75.10s`; SHA-256 `ba992e1cda25fd4d1650799378d82faf21e563f12e1b416991a5ab1122b65a7c`.

The user then requested removal of the durable directory subsystem as a whole.
The next implementation removes its production path and format support, while
retaining required evidence until scan-native replacement permits retirement.
These pre-removal results are a preserved baseline, not validation of deletion.

### Whole-directory removal in progress; original WasmGC unchanged

The user requested removing the durable object-directory subsystem as a whole,
then explicitly limited work to our transactional/persistent GC. Native Wasmtime
WasmGC collectors must remain unchanged. The current diff contains no native
`gc.rs` or `gc/` collector path; `vm/memory/tmemory` is our transaction storage
and recovery implementation. Store edits remove only its external-directory
reopen branch.

Directory persistence/retirement modules, checkpoint builder, directory-backed
recovery and its derived object index are deleted in the working tree. The scan
reopen branch is now unconditional and rejects the removed directory stream.
Generic object-source validation remains independently named, with no directory
codec or compatibility alias. State-machine/context/resident-base cleanup is
still underway; the working deletion has NOT yet been built or qualified.
Pre-removal full-suite results do not validate these changes.

Independently executed graph component checks matched 21/21 outcomes; exact
frozen source hashes were verified and evidence is preserved in
`gc-evidence/2026-10-26-scan-graph-tlc.json`. The eager scan oracle passed its
30 unit tests (`python3 -m unittest discover -s tests/transaction_gc_scan_oracle
-v`, log `/tmp/transaction-gc-scan-oracle-parent.log`). These validate finite
model/reference components, not the unfinished runtime replacement.

### Whole-directory removal qualification

The durable object-directory subsystem has been removed: builders/formats,
publication and dependency retirement, external recovery index, persisted-base
installation/rebase/drain and associated success/fault hooks. The full resident
RAM table and generic source validation remain. PGC marking/root/frontier
records remain independently protected. The direct GC phases are resident
cleanup, whole-dead/mixed cleanup and exact PGC history retirement. No native
Wasmtime WasmGC collector source was changed.

The custom transactional region magic changed from `0x54524547` to `0x54524732`;
old region files fail at open even without directory records. Removed directory
streams are rejected with either a log LP or only tagged ObjectData chunks.
The data-only regression initially assumed the raw-object fixture helper set
the ObjectData stream tag; it does not. The fixture now sets that old-format
header explicitly and checks discovery before expecting rejection.

Final full suites passed with unchanged captured Rust sources: **1,422 default**
and **1,561 MVCC**, zero failures and ten ignored each. Formatting and diff checks
passed. Exact sources, deleted paths and log hashes are preserved in
`gc-evidence/2026-10-26-directory-removal-runtime.json`. Obsolete directory-only
tests were removed; their old format is deliberately unsupported. Generic
identity/lifetime, PGC progress, physical cleanup and reopen tests still run.
Measurement schema 4 drops directory counters and rejects earlier ledger schemas.

This completes directory removal, not the seven-milestone objective. Current
relocation recovery still requires retained ordinary origin LPs and GCRL1
decisions/copy endpoints. The isolated GCRL2 codec is not yet the active publisher
or recovery scanner. Self-contained committed-copy transfer, class-aware log
trimming, control rollover, large records/regions and final measurements remain
required. Do not claim a finite long-run log envelope from these passing suites.

Directory removal committed as `60d07e9e16`. A schema-4 measurement smoke run
then validated four measurements: unchanged-heap and churn, size 32, two rounds
each, with successful value/reopen checks. Command: `python3
tests/transaction_gc_measurements/run.py --ledger /home/shisoft/.cache/wasmtime-gc-measurements/directory-free-smoke.jsonl
--case unchanged_heap --case churn --sizes 32 --rounds 2`, offline/shared target.
Ledger SHA-256: `d906dba590adc621596c4494ddc45c15a53d6286f4dfefc8f2b979bdad29514d`.
Each measured collection reported 25,458 bytes of GC metadata payload, no
object-copy bytes and no retired-chunk events. This small smoke validates the
updated harness, not sustained reclamation or a storage/performance bound.

## Committed copy-origin prepass

The recovery module now exposes a metadata-only ordinary-publication capture.
It preserves final commit position and transaction entry ordinal, detects
equal-version conflicts even at identical body addresses, ignores incomplete
transactions, and rejects corrupt log entries. A binding helper checks the
shared identity against a caller-validated initial object reference without
reading that body or inventing layout/checksum evidence.

Focused command: `cargo test -p wasmtime --lib --offline -j4
[--features transaction-mvcc] copy_origins_ -- --test-threads=4`, shared target.
Results and source hashes are recorded in
[copy-origin evidence](gc-evidence/2026-10-26-copy-origins.json). This is a
building block, not active GCRL2 recovery: the active writer/reader still uses
retained-origin relocation authority.

Parent review rejected the first prefix-rollover model for selecting the newest
readable bundle rather than selecting committed authority before validating its
body. The worker is correcting that model and adding malformed-newest scenarios;
its earlier 59 passing cases are not an accepted gate for runtime trimming.

## Prefix and rollover model, corrected reader gate

Parent reviewed revision 2 and independently ran 79 checks: 28 positive,
41 fault controls, and 10 reachability witnesses. All matched their expected
outcomes; 83 executable input hashes and all 79 log hashes were verified.
Evidence: [prefix TLC report](gc-evidence/2026-10-26-scan-prefix-tlc.json).
The corrected reader selects the newest committed seal before checking its
body, rejecting missing, incomplete, wrong-generation or corrupt newest
bundles even with an older readable bundle retained.

The finite models cover exact closed prefixes, separate object/root/layout/undo
carriers, independent bootstrap, transferred closure, cumulative trim facts,
progress preservation and predecessor retirement. Carriers and seals are
semantic/atomic assumptions; byte parsing, physical allocation, root/undo carrier
construction, arbitrary histories and runtime refinement remain unproved. This
gate permits implementing those protocols, not claiming runtime reclamation done.

## Copy-certificate foundation and provenance join

Implemented the GCRL2 writer and metadata-only committed-certificate scanner,
complete relocation-log discovery for that scanner, and all-region ordinary
origin capture. A one-cycle RAM context joins retained ordinary origins and
committed certificates. It binds uncopied sources only when selected, avoiding
reads of dead or retired historical bodies. Physical source comparison remains
exact; a stale copy cannot fall back to an ordinary source.

Review found and fixed two defects before integration: ordinary binding now
requires the independently validated body kind to equal the log's struct/array
kind; retained predecessor serials are checked against known certificates and
reverse successor claims, including cross-object insertion in either order.
Rejection does not change the selected binding or serial floor. Independent
source review found no additional defects in these fixes and the join.

File-backed tests cover multiblock certificate logs, incomplete transactions,
invalid wrappers/CRC/scope, missing committed certificate bytes, mapped region
slots, real copies and reopen, serials larger than LP transaction IDs, repeated
copy identity, and invalid current sources rejected before publication.

This remains preparation for the active format switch: normal cleaner/recovery
still use GCRL1. The new writer, scanner and context have no GCRL1 fallback;
remove the old path atomically with cleaner/recovery fixture migration next.
No prefix retirement is enabled. Certificate-only winners, closed-prefix
receipts, control rollover, large objects and routed multi-region publication
remain open. Original Wasmtime/WasmGC collectors are unchanged.

Verification: copy-foundation-default: test result: ok. 1456 passed; 0 failed; 10 ignored; 0 measured; 0 filtered out; finished in 41.80s; copy-context-default: test result: ok. 30 passed; 0 failed; 0 ignored; 0 measured; 1443 filtered out; finished in 0.01s; copy-foundation-mvcc: test result: ok. 1602 passed; 0 failed; 10 ignored; 0 measured; 0 filtered out; finished in 45.25s

Commands used `cargo test -p wasmtime --lib --offline -j4`, shared target,
`-- --test-threads=4`; MVCC adds `--features transaction-mvcc`, the final
default focused run adds `gc_copy::`. Exact snapshots and log hashes:
[copy foundation evidence](gc-evidence/2026-10-26-copy-foundation-runtime.json).

## Active GCRL2 format switch

Cleaner finalization joins exact current-source provenance and verifies the
actual struct/array body kind, allocates a checked serial, publishes GCRL2, then
updates the RAM provenance context and resident source. Uncertain commit errors
still poison the cleaner and force scan-based maintenance recovery. Context is
captured once while pending GC blocks mutation.

Normal recovery now scans committed GCRL2 certificates before original bodies,
checks canonical ordinary origin and retained predecessor consistency, and
redirects to the selected final destination. Removed the GCRL1 type, codec,
publisher and recovery cursor, with no dual-format reader. Region magic changed
to `0x54524733`; both earlier region headers are rejected before admission.

Canonical ordinary-publication validation now runs even without a GC stream.
Two distinct final LP identities are conflicts even if their complete log
entries and physical body pointers match. Exact replay of a committed copy
certificate remains idempotent.

The first full default run exposed volatile fixture identity requirements and
diagnostic/duplicate-policy assertions (48 failures). Volatile replay must have
an explicit process-local identity; persisted storage retains strict header
validation. These failures are not accepted as a passing gate. Final rerun
evidence is recorded below when available.

This switch does not yet permit reclaiming ordinary or certificate log history.
Recovery still requires the original LP and materializes redirected bodies
before final liveness filtering. Certificate-only candidates, metadata-first
selection/root tracing, closed-prefix receipt/bootstrap, control rollover and
nonzero-region routed publication remain required.

Recovery corrections after that run: an explicit stable volatile-backend replay
identity supports in-memory regions without weakening persistent header checks;
object-origin capture skips raw linear-memory IDs and leaves their validation
to normal replay; serial/parallel fixtures now start their log sequences at zero
without unexplained prefix gaps. Focused recovery rerun: 142 passed, 0 failed.
The revised full default suite passed 1,468 tests, 0 failed, 10 ignored.

A separate audit found an existing default recovery scratch sorter still spills
after 4,096 records and then reconstructs a full winner vector. This must be
removed in favor of resident candidate reduction to match the current user
decision; it is not an accepted permanent buffer policy.

Final active-switch verification: default **1,468 passed**, MVCC **1,607 passed**,
zero failures and ten ignored in each. Both ran against the same frozen source
snapshot. Exact commands, source and log hashes are in the
[active GCRL2 runtime evidence](gc-evidence/2026-10-26-gcrl2-active-runtime.json).
Earlier failing runs are superseded, not hidden. No default compatibility reader
or origin-log retirement was introduced.

## Remove default recovery spill storage

Deleted `external_index.rs` and the active 4,096-record scratch sorter, merge
files, file-backed index and second paging/materialization pass. A resident
BTreeMap keeps all committed logical-ID/version groups until conflict checking
finishes, then consumes its nodes into sorted latest winners. Exact replay stays
idempotent; newer versions cannot conceal conflicting older publications, and
differing ordinary sources cannot merge merely because destinations match.
An insertion error poisons the builder, preventing partial-success recovery.

There is no memory-policy cap or spill fallback in this reducer. RAM grows with
candidate groups; no heap-independent bound is claimed. Serial/parallel replay,
application counters, roots, undo and canonical provenance checks are preserved.
Independent source review found no defects. Both default and MVCC focused
recovery suites passed **149 tests**, including the 4,200-version real-log fixture.
[Commands and hashes](gc-evidence/2026-10-26-resident-recovery-runtime.json).

## Select metadata before object-body validation; grow default GC buffers

Recovery now reduces all committed object metadata before validating the selected
physical body. Obsolete corrupt/reused originals and obsolete missing copy
destinations do not prevent recovery of newer valid versions. Canonical conflicts
remain errors even in superseded versions. A missing selected copy errors; an
absent selected ordinary record retains the existing omission behavior, with no
fallback to an older version. Six file-backed regressions cover these cases.
This is an intermediate stage: root-driven validation, missing-live rejection,
certificate-only admission and certified prefix retirement remain unfinished.

Default dirty-leaf GC buffers now grow without a memory-policy cap. Explicit
experimental caps use checked sizing; work, phase and durability flush triggers
remain. Removing/relaxing a cap preserves dirty work, and shrinking allocated
capacity requires a clean buffer. Reports distinguish optional configured memory
reservation from actual dirty Vec capacity; neither measures total peak RAM.
Independent review found no actionable defects. Original Wasmtime/WasmGC
collectors are unchanged.

Full frozen-snapshot library suites: **1,486 default** and **1,625 MVCC** passed,
zero failures and ten ignored each. A saved-MVCC-binary measurement smoke ran
unchanged_heap size32 for three rounds: collection, reopen, value and identity
checks passed, with absent metadata cache configuration reported as JSON null.
[Exact commands, source/log hashes and smoke ledger](gc-evidence/2026-10-26-selection-and-growable-buffers.json).

## Global metadata selection and root-driven body materialization

Region recovery now retains committed ordinary/copy candidates as metadata,
including missing physical records. Region-set merging checks every canonical
origin/version group before selecting the newest version globally. It then
traces actual durable roots across region boundaries and validates each selected
body only when reached. Missing or corrupt dead bodies are skipped; missing live
roots/children and corrupt current live bodies fail without older-version fallback.
Layout checks follow reached bodies. Allocation and per-object version floors
come from all committed candidates before liveness filtering, including dead IDs.

Store recovery validates GC context first. Unfinished cycles add all captured
roots, including previously scanned host/bridge roots, to the actual durable-root
set. Completed ordinary reopen validates proof metadata without forcing expired
host-only bodies into the table. In-process relocation replay still retains the
completed snapshot roots until alias reconciliation succeeds. Explicit record
inspection serves compaction and test diagnostics; it is not a normal recovery
fallback. The superseded eager selection helper has been removed.

Tests exercise damaged dead/reached bodies, newer missing versions, unknown
layouts, empty replacement roots, cross-region cycles/conflicts, resume roots,
version floors, metadata dependency corruption and explicit maintenance targets.
Older publication-parser tests now explicitly inspect records; semantic recovery
tests publish real roots. Their payload, identity, visibility and retirement
assertions remain. Both original Wasmtime/WasmGC collectors are untouched.

## Independent control-seal bootstrap foundation

The new reserved control stream uses the final LP's full u64 logical ID as its
bundle serial, separate from transaction IDs and the future bundle's GC epoch.
Physical discovery reads only log metadata, checks geometry, validates singleton
transactions in logical sequence order, rejects duplicate positions/serials, and
selects the highest committed seal before reading any body. Missing, reused,
truncated or corrupt selected bodies error, even if older bodies remain readable.
The selected envelope also binds its companion data stream.

Ten file-backed tests cover these rules, provisional tails, reversed physical
order, full-width serials, and physical old-prefix removal/reuse followed by
close/reopen. This implements discovery/framing only: no semantic bundle writer,
prefix-receipt admission or history retirement is enabled. Normal recovery
explicitly rejects the new control authority until semantic integration exists.
The accepted 79-case prefix model remains the finite protocol gate, not a proof
of the full byte implementation or its composition with runtime root tracing.

Verification against the frozen runtime snapshot: **1,512 default** and **1,651
MVCC** library tests passed, zero failures and ten ignored each. Focused public
file-backed recovery integration passed **7 default / 10 MVCC**; other integration
tests were not run in this checkpoint. Saved-MVCC measurement smoke passed three
unchanged_heap size32 collection/reopen/value/identity rounds with uncapped RAM
configuration. Initial fixture/caller failures are preserved in the evidence.
[Exact commands, hashes and logs](gc-evidence/2026-10-26-root-driven-recovery-runtime.json).

Still open: certificate-only candidates after certified origin-prefix removal,
class-aware receipts and control rollover, large-object range copying, more than
region-zero routed copying, physical long-run history reclamation, the Rust oracle
adapter, and the full scaling/write-footprint matrix. No completion or bounded
storage/RAM claim is made.

## Recovery RAM audit and pending range-copy checkpoint

Source inspection found the following retained and temporary allocations. These
are complexity classifications, not measured byte counts: C is the number of
committed object/version candidates, U the distinct committed IDs, L the reached
live objects, and E the traced reference edges.

- Retained candidate vectors scale with C and include canonical origin and latest
  certificate metadata. Mapped readers share backing mappings through Arcs;
  mapped pages must be reported separately from allocated metadata.
- Global origin grouping builds a temporary map proportional to C. Validation,
  floor computation and selection rebuild this map; selected and version-floor
  maps scale with U and can overlap the grouping map. Dead IDs retain version
  floors. This is not yet optimized or measured.
- Root traversal retains selection, layout metadata, discovered IDs, a pending
  vector and live results. Scheduling now deduplicates IDs before enqueueing,
  avoiding O(E) pending entries from shared references; pending/discovered state
  still grows with the graph. Child decoding and output/table installation add
  temporary overlap. The existing root-wrapper copies remain.
- Relocation scanning can overlap origin/certificate maps and a collected
  candidate vector. Parallel region scans multiply scratch allocations.
- The obsolete eager recovered-object vector and its separate reduction path
  have been removed in the pending checkpoint. Public diagnostic result vectors
  remain intentional. Incremental copied-record validation is under review and
  has not yet passed this checkpoint's full suites.

No buffer cap, spill mechanism, object-table cache or persistent directory was
introduced. Next measurements must distinguish allocation capacities, mapped
pages, resident table/application bodies and peak installation overlap. The
previous checkpoint's test counts do not validate these pending changes.

## First incremental-copy integration checkpoint

Source span/generation and CRC validation now advance in explicit ranges before
copy allocation. Destination readback must complete before tail publication;
certificate publication consumes checked source/destination proofs under quiescent
admission. Fixed headers also check inner/outer object-kind agreement. Validation
routes directly to the selected region rather than building every region reader
per range. Arbitrary 64 KiB object and 16-block eligibility caps are removed;
encoded-format and checked extent limits remain. Allocator/retirement metadata
scans still run synchronously, so this is not a total latency-bound claim.

The same frozen source passed 31 focused copy tests and full library suites:
**1,511 default / 1,650 MVCC**, zero failures and ten ignored each. One obsolete
eager-reducer test was removed with that implementation; remaining tests passed.
New large-object, late-corruption and budget-instrumentation regressions are still
pending and these counts do not substitute for them. No public integration or
new scale measurements ran here. Two cleanup warnings remain (unused import and
unused byte-base argument). Safe prefix retirement is still inactive.
[Source hashes, exact commands and logs](gc-evidence/2026-10-26-ranged-copy-first-checkpoint.json).

## Independent cross-stream frontier gate

Parent independently ran the frozen cross-stream model: **78/78** outcomes
matched (32 positive safety/termination checks, 38 named fault controls, eight
reachability witnesses). All 81 executable inputs and 78 output log hashes were
verified against the frozen snapshot. This joins two application-stream cuts,
covered old ordinary/GC-proof exclusion, flat committed-copy evidence, keyed
root/table clears, mixed tails, recorded scalar frontiers, retry nonce isolation,
latest-seal selection, selected-body generation checks and lost acknowledgements.

Writer snapshot completeness is an explicit obligation; the reader does not
possess an oracle for omitted history. Batch count/ordinal/digest closure must
succeed before candidate construction. The digest is an ideal abstraction, not
a proof of an actual hash implementation. Actual GCRL2 eligibility is assumed:
unrelocated ordinary records retain their original LP until a verified copy
publication replaces it. No extra current-ID/location lookup list is authorized.
Full evidence compaction rewrites carried proof metadata; its cost is not claimed
minimal. This finite gate does not establish Rust refinement, arbitrary histories,
physical flush behavior or permission for unrestricted trimming.
[Independent commands, outcomes and hashes](gc-evidence/2026-10-26-cross-stream-frontier-tlc.json).

## Initial real-file ordinary scan oracle adapter

The first compiled Rust adapter passed its two focused tests. A saved default
binary then executed 270 histories (13 literal cases and 257 deterministic
seeds: 0..255 plus u64::MAX); the independent comparator matched all complete
logical states/errors and version floors. The expanded Python artifact suite
passed 34 tests. Expected values do not enter recovery: the workload writes real
provisional LPs, installs actual commit LPs, closes/reopens, scans and decodes
actual recovered bodies/root slots before the outer expectation comparison.

This is ordinary-only coverage, not certificate/prefix-retirement authority.
Physical missing-body faults deliberately corrupt retained-LP images. Actual
source/LP bindings are writer translations, not independent recovered provenance
assertions. MVCC and broader runtime integration are still pending for this
adapter checkpoint. The separately executed large-copy suite exposed the old
16-block physical retirement cap (11 passed, one failed); fixes and rerun are
pending. Initial results must not be described as an entirely green checkpoint.
[Exact binary/source/artifact hashes and export/comparison commands](gc-evidence/2026-10-26-ordinary-scan-adapter-initial.json).

## Large records, structural control batches and real-file oracle checkpoint

The >8 MiB/17-block copy regression exposed and removed the remaining physical
retirement cap. Retirement now checks every block's kind, generation, owner and
extent before the first metadata/free-list write, and rejects zero extents.
Late-span mismatch tests verify zero write/flush attempts and unchanged metadata.
Thirteen copy-backend tests pass, including short ranges, cross-block headers,
late CRC/generation failures, unpublished failed readback and partial-copy reopen.
Allocator and retirement metadata scans remain synchronous.

The new flat control codec binds scope, serial, attempt nonce, ordinal, class and
encoded lengths with ordered SHA-256 closure. It rejects duplicate semantic keys,
holes and conflicting attempts; roots include keyed empty replacements. Eleven
codec tests pass. It is structural validation only, with no production trim
permission, per-object locator index, spill or 64 KiB policy cap. The inactive
certified replay-start API supports retained boundaries, required successors and
explicit empty frontiers, without dereferencing retired closing LPs. Thirteen
cursor tests pass. An initial invalid nonzero-generation assumption was corrected:
fresh allocated generation zero is valid and must still match exactly.

Full frozen library suites passed **1,547 default / 1,686 MVCC**, zero failures,
ten ignored each. Independent real-file adapter comparison matched **270 cases
per configuration** (13 literal cases plus 257 seeds); Python artifact checks
passed 34 tests. The previous failure logs are preserved. Two post-test rustfmt
changes only reorder reexports/collapse a signature; before/after hashes are
recorded. No external integration or new performance matrix ran in this checkpoint.
[Commands, hashes, results and limitations](gc-evidence/2026-10-26-control-copy-oracle-runtime.json).

Remaining retirement edge identified by source inspection: a crash partway through
writing a chunk's block metadata can leave a retired head and active suffix;
reopen's orphan cleanup and uniform-extent reuse rules need dedicated tests and
repair before claiming crash-resumable physical retirement/storage bounds.
This checkpoint does not claim that issue solved. Semantic control publication,
all-class replay, true history removal, genesis-stream capture and allocator
floor seeding also remain required before activation.

## Increasing-scale saved-MVCC matrix

All 18 supported workload/size cells passed at 32, 128 and 512 nodes, three
measured rounds each: unchanged heaps, few updates, root removal, churn, large
roots and large arrays. Parent independently revalidated 54 measurement rows,
18 semantic/reopen summaries and all 71 artifact hashes. The saved executable
matches the preceding MVCC runtime evidence. Source changes made after its build
are not attributed to this measurement.

The backend used tmpfs, not an SSD or DAX device. Counts distinguish metadata,
copy payload, application write calls, file allocation and process high-water
memory. Missing component RAM, device traffic, free/obsolete byte accounting and
other-backend measurements remain unsupported. No long-run storage bound is
claimed. At size512 the array scenario took 102.5 seconds overall but only 2.8
seconds in measured GC; phase attribution is needed before choosing an
optimization. Sparse-ID and dedicated multi-node-cycle measurements are still
missing. [Report and matrix](2026-10-26-gc-scale-matrix.md).

## Strict control envelope and flat carrier scan

Bootstrap now decodes the typed GCSL envelope, checks its exact encoded length,
selected LP serial, physical scope and outer wrapper identity, and rejects the
old placeholder GCB1 format without fallback. Empty-prefix resume descriptors
require exact checked successor sequence. A separate reserved main-log carrier
stream is explicitly excluded from ordinary application origins/replay.

The inactive carrier scanner discovers committed singleton LPs in logical order,
reads only the selected attempt nonce, rechecks selected log identity, validates
body scope/wrapper ordinals and verifies complete SHA-256 batch closure before
returning any records. Tests cover missing/provisional/duplicate records, old
corrupt bodies, mixed transactions across blocks, scope changes, explicit empty
batches and actual old-prefix removal/reuse/reopen. A changed-generation fixture
was corrected to update the allocator's resident metadata view as well as storage;
no validation check was relaxed. Native Wasmtime collectors remain unchanged.

Focused control checks passed **36/36**; full library suites passed **1,562 default
and 1,701 MVCC**, zero failures and ten ignored each, on the same source hashes.
Normal production recovery still rejects the new authority pending semantic
capture/discharge and replay integration. Decoded records do not mint certified
starts or authorize retirement. No memory-bound or constant-step claim is made.
[Exact source/command/log evidence](gc-evidence/2026-10-26-control-carrier-runtime.json).

## Independent partial-retirement repair gate

The parent independent frozen run matched **65/65**: **16 safety + 16 fair
termination checks, 25 named fault controls and eight reachability witnesses**.
Verification checked all **69 executable inputs** against current source and both
local/parent snapshots, all **65 log hashes**, the current and frozen TLC jars,
manifest order/names/categories/invariant targets, per-log state counts and exact
expected return codes. Positive distinct counts match the local run; every
positive queue drained. Parent reported terminal exit 0; summed TLC execution
was **38.826 seconds**. No duplicate TLC run was launched for this verification.

The main model has a three-span extent and a pinned two-span neighbor, generations
0/1/2, two retirement/reuse cycles and at most two crashes. Independent per-span
persistence covers both head-active/tail-retired and head-retired/tail-active
images, including nonprefix persistence. It requires complete **global all-extents
preflight before any mutation**, exact extent identity, uniform retired metadata
and a completed fence before allocator rebuild/admission/reuse. Fixed Free,
new-generation/stale-witness, owner, kind, extent, overlap, range, corrupt-state
and later-extent conflicts reject without invented repair. Normal exploration
found 2,533 distinct states; valid partial/already-retired fixtures found
1,447–2,039; each malformed fixture found six.

A separate one-span orphan component checks generations 0/1/2 with two crashes
(46 distinct states each). Orphan cleanup must preserve generation when producing
canonical Free metadata; resetting a reused generation to zero has both a
preservation failure and an old-generation alias control. Witnesses separately
reach two reuse cycles with two crashes, a crash mid-repair followed by successful
completion, idempotent already-retired repair and fail-closed torn allocation.
These eight witnesses are not counted as unsafe fault controls.

Acceptance is limited to these finite protocols. A coherent retired marker is
assumed to come from an already authorized retirement with required pins discharged
and append-target exclusion; a reader has no oracle for a forged but fully
coherent marker. Per-span metadata records are abstracted as coherent old/new
records, not arbitrary intra-record tears or a 32-byte atomic-write guarantee.
The two modules are component checks, not Rust refinement or a proof of the
production orphan detector, filesystem/DAX flush behavior, concurrent mutation,
unbounded histories or generation wrap. Allocation-torn conflicting identities
may terminate with explicit error; fair progress does not imply that every torn
allocation is repairable. Logical copy/root/layout/undo/receipt authority and
production real-file repair tests remain separate obligations. No production
repair, native collector, source model, config or runner was changed by this
evidence update.

Authoritative independent evidence directory:
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-retirement-repair-parent/`.
Original report SHA-256:
`1c5271b83624032a2b5ea425c29026279758ec4b2e24c758fa388f72a7b1b6bb`;
freeze SHA-256:
`5b0c8b4728518961f48d0721e07d8dd350b54f4471f2abd0ee63c0fc8d659750`.
[Independent commands, all named outcomes, hashes and acceptance limits](gc-evidence/2026-10-26-retirement-repair-tlc.json).

## Phase timing instrumentation and retirement reproducer baseline

The measurement harness now emits strict schema 5 with disjoint sibling timing
phases for setup, collection, validation, close/reopen, compilation and cleanup.
Nested GC API time is not added twice. Explicit residual time and validation
slot/guest-call counts expose work previously hidden outside the GC timer. No
runtime optimization is included. Historical schema-4 evidence retains its saved
validator; the current reader does not accept older schemas.

The parent executed all six scenarios at size 2 with one measured round: the
opt-in Rust test passed, the emitted ledger passed strict self-comparison, and
all 13 Python integrity tests passed. These are instrumentation smoke tests, not
performance or storage-bound evidence. Larger phase-attribution runs use a pinned
binary and remain separate from the earlier MVCC matrix.

Four file-backed retirement reproducer tests passed after correcting a test-only
private-module import. They demonstrate the existing 17-block partial-retirement
fault, test-only candidate repair, and rejection before mutation for conflicting
extents. The baseline source is saved in
`/tmp/transaction-gc-retirement-repro-baseline`; the production repair is subsequent
work, not established by these tests.

[Smoke source/log hashes](gc-evidence/2026-10-26-phase-instrumentation-smoke.json).

## Large-array phase attribution

The coordinator independently verified all 34 saved artifact hashes and parsed
all three size ledgers with their frozen strict validator (nine measurement rows
and three scenario summaries). Sizes 32/128/512 ran sequentially in fresh
processes with a pinned default lockbased binary and three measured rounds each.
At size 512, validation took 106.396 of 110.500 process seconds; measured GC calls
took 2.740 seconds, setup GC 0.898 seconds and three storage opens 0.350 seconds.
Validation made 180,257 guest calls. This identifies an expensive phase but does
not measure the contribution of payload cloning or decoding within that phase.

This is not a matched-build comparison to the previous MVCC matrix. No runtime
optimization, bounded-storage claim, component-memory claim or device-write
claim follows. Storage was tmpfs; peak memory is whole-process HWM.
[Phase report](2026-10-26-gc-array-phase-costs.md),
[summary](gc-evidence/2026-10-26-array-phase-summary.json),
[artifact hashes](gc-evidence/2026-10-26-array-phase-artifacts.json).

## Retirement repair runtime checkpoint and retry review

The first production repair preflights all Retired-anchored extents before
metadata or allocator mutation, completes interrupted spans, and preserves
orphan generations. It passed 21 focused tests, 1,571 default library tests and
1,710 MVCC tests (zero failures, ten ignored per full suite), on exact frozen
sources. File-backed tests cover 17-block persisted-image cuts, interruptions
during repair, two reuse cycles, late conflicts before mutation and orphan
generation preservation. DAX algorithm coverage uses its test backend.

Subsequent review found a supported retry gap in the zero-flush optimization:
`refresh_from_image` can observe dirty uniform Retired metadata after a failed
flush/fence. Errors do not poison the shared allocator lock, and another mapping
can observe the same page cache. Therefore zero metadata writes is acceptable,
but skipping durability operations cannot establish the modeled precondition
before allocator rebuild. The tested runtime checkpoint is explicitly
superseded; correction and retry regressions are pending. No runtime completion
claim is made from the green suites.
[Exact superseded runtime evidence](gc-evidence/2026-10-26-retirement-repair-runtime.json).

## Durable retry stabilization, direct field reads and capture inventory

The supported refresh retry gap is corrected in file and DAX metadata recovery.
All Retired extents and canonical Free entries are preflighted before any repair
write or allocator reset. Observed Free/Retired metadata is flushed and fenced
even if already uniform: page-cache reads alone do not establish durability.
Only unfinished spans are rewritten. Orphan generation values survive cleanup.
Twelve focused tests cover persisted cuts, repeated repair/reuse, late conflicts,
flush/fence failures, cached/fresh-mapping retries and zero redundant writes.
The conservative stabilization adds metadata flush work on refresh; it is not
a zero-flush or constant-cost optimization. Physical DAX power failure and
arbitrary intra-record tears remain outside these tests.

Transactional scalar/field/element reads now share the full read's permission,
shared refresh, source-priority and MVCC snapshot checks but select only the
requested value. Mapped records validate every value tag at admission; later
element reads validate the retained source and decode one slot. Tests instrument
actual payload Vec clone/decode sites with positive controls. Eight default and
eleven MVCC projection tests cover local/staged/volatile/mapped data, old
snapshots, invisible versions, permissions, invalid fields and stale sources.
These counters are not whole-process allocation measurements.

The structural control format now includes a digest-bound capture inventory,
explicit never-committed streams and separate object/undo sequence floors. Old
structural schemas are rejected. The new physical inventory scan retains every
maintenance log/data header, checks extent identities and duplicate sequences,
and does not read object bodies. Untrimmed boundary capture uses real final LPs
and rejects unresolved tails or an unexplained missing prefix. Eight inventory
tests, nineteen codec tests and thirteen certified-cursor tests pass. This is
still not production semantic authority or permission to reclaim history.

A dedicated ring workload has no persistent reference array: two globals alias
an N-node cycle, one alias is cleared, then both are cleared. Guest traversal
checks every value, node identity, next edge and exact closure. Sizes 2/4/32 with
three rounds produced nine validated rows in each of default and MVCC; reachable
counts are N,N,0 across collection and reopen. All 32 Python ledger integrity
tests also pass.

Full suites on the same frozen source hashes: **1,597 default and 1,739 MVCC**,
zero failures, ten ignored each. Initial fixture failures are preserved: an
unrooted publication was correctly omitted, and two unknown-schema fixtures
accidentally named the new current format. No runtime checks were weakened.
Original Wasmtime collectors remain unchanged.
[Exact source, command, result and artifact evidence](gc-evidence/2026-10-26-stabilization-projection-capture-runtime.json).

## Direct field-read measurements

The saved default binary was compared with the earlier default phase-instrumented
binary, using the same large-array workload, seed, settings, guest-call counts
and semantic checks at sizes 32/128/512. The coordinator verified all 35 saved
artifact hashes and all nine measurement rows with the frozen validator, then
independently recomputed validation timing totals from both sets of ledgers.

At size 512 (8,192 slots and 180,257 guest calls over eleven validation passes),
validation fell from 106.396 seconds to 3.602 seconds, about 29.54x faster in
these runs. With each 4x slot increase, candidate validation time grew about
4.06x and 4.08x. Measured GC API time was about 2.74 seconds in both largest
runs. One run per size is not statistical performance confidence. Recovery
metadata stabilization also changed between binaries, so no isolated GC or
whole-process optimization claim is inferred.

Actual workload-level clone/decode counters were not emitted by this harness;
they remain null in the comparison. Focused projection tests independently
measure those operations with positive controls. Device I/O, component memory
and a long-run storage envelope remain unmeasured here.
[Comparison report](2026-10-26-gc-projection-measurements.md),
[comparison data](gc-evidence/2026-10-26-projection-comparison.json),
[artifact hashes](gc-evidence/2026-10-26-projection-measurement-artifacts.json).

## Strict capture retains unresolved undo obligations

Read-only review found that ordinary committed replay silently abandons a
provisional transaction when a later txid appears. A final `Exhausted` status
therefore does not prove every earlier undo obligation was discharged. The
capture boundary helper now checks raw metadata for both abandoned earlier
transactions and an unresolved final tail, rejecting either. Normal recovery
replay is unchanged. Durable rollback-discharge carriers remain future work.

The regression exercises `nonfinal(A), final(B)` within one block and across
blocks; genuine consecutive committed transactions remain a positive control.
Nine inventory tests pass, followed by **1,598 default and 1,740 MVCC** library
tests (zero failures, ten ignored each), on unchanged source hashes. An initial
test compile error used a nonexistent entry-encoding convenience method and was
corrected to explicit existing wire fields.
[Exact evidence](gc-evidence/2026-10-26-strict-capture-runtime.json).

## Independent scoped capture-inventory gate

The parent independent frozen run matched **105/105**: **27 safety + 27 fair
termination checks, 42 named fault controls and nine reachability witnesses**.
A second audit verified all **108 executable inputs** against current source and
both parent/local snapshots, all **105 log hashes**, current/frozen TLC jars,
exact manifest names/order/categories/invariant targets, reparsed state counts
and report-to-freeze binding. Every positive queue drained and positive distinct
counts matched the local run. Parent session **39288** was terminal, exit 0;
summed TLC execution was **62.818 seconds**. No duplicate TLC run was launched
for this audit.

The finite model has two region scopes, five named scoped streams, three seal
identities, two replacement captures and at most one crash. Writer inventory is
explicitly the union of the previous contract and raw physical log/object-data/
undo-data keys. Unchanged physically absent streams, scopes, cumulative closed
cuts and allocation floors survive replacement and old-head removal. This hidden
previous inventory is a **writer obligation**, not a reader oracle after the old
head disappears. Readers check current mapped scopes and visible physical keys;
unknown/omitted keys are not inferred to be newly created.

Genesis retention grants no prefix coverage. A captured empty-log anchor must
remain at its exact sequence-zero address/generation. A captured explicit log
absence may accept a later complete contiguous chain starting at sequence zero,
using current metadata and genuine ordinary final-LP proof. A positive witness
recovers the first committed append at **generation 1**, after a crash **before
the replacement seal**; another rolls back the provisional first append without
applying its uncommitted effect. No birth LP or generation-zero-only rule is
invented. Incomplete and abandoned unresolved transactions reject capture rather
than being skipped.

Paired object/undo floors are independent of resume mode for **all Closed
states**, including retained boundaries, as well as genesis. Checks cover exact
capture maxima, non-regression, restoration from selected floors plus current
same-namespace physical state, empty-history preservation and checked overflow
before allocation. Object-only/undo-only physical discovery is explicit; using
an object floor for undo has a separate alias control. The normal/retained-role
searches found 48 distinct states, unresolved-capture searches eight,
future-allocation overflow cases 12 and malformed-authority fixtures six.

Acceptance remains finite and conditional: prevalidated complete physical
metadata, committed-seal/nonce/closure provenance, actual LP validation and normal
verified rollback are prerequisites. This is not Rust refinement, a byte-tear/
flush/allocator proof, arbitrary namespace-growth or unbounded-history coverage.
All-class GCRL2/root/table/size/undo discharge is not established by an inventory
alone. Maintenance Closed observations remain observations, never trim grants.
**RetainImmutableLayoutsAndPgc is only an intermediate stage**: self-contained
completed-epoch and GC-progress/control replacement, and safe PGC/control history
rollover/reclamation, remain required within the overall goal. No production
semantic constructor or unrestricted reclamation is activated by this evidence.
The accepted previous gates, model/config/runner sources, Rust runtime and cycle
measurement harness were unchanged by this documentation update.

Authoritative independent directory:
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-capture-inventory-parent/`.
Original report SHA-256:
`7c9e14c52892491aac971dbce85b670fc9dc0a5205ffdc55423f186af9d6f11f`;
freeze SHA-256:
`2c5a140997fba94901a02acbc698a8f93773c9ce4d31aa33dd03946b4a5099b9`.
[Independent commands, all named outcomes, hashes and acceptance limits](gc-evidence/2026-10-26-capture-inventory-tlc.json).

### Selected control semantics, mapped cleanup and decoded roots checkpoint

Verified source checkpoint `1c5dd957e9`; runtime evidence and exact source/log/
binary hashes: [semantic/cleanup/root report](gc-evidence/2026-10-26-semantic-cleanup-roots-runtime.json).
The frozen combined snapshot was built from `ef78d88c44` plus the recorded
16 changed/new source files, before the component commits were made.

- `d77b1573c8`: preserve independently reproduced 105/105 capture-inventory
  model outcomes and evidence; 108 current executable inputs match the record.
- `fa2b0fb287`: schema 3 independently retains object/undo sequence floors
  for every closed resume form. Selected semantic bundles read their own newest
  seal, verify carrier closure, scoped physical inventory and canonical copy
  origins, then expose opaque copy witnesses and typed root/size facts. Only
  this validator constructs certified replay starts. Transition checks prevent
  reopening an old empty append path and advancing application cuts without
  additional commits. Twelve semantic tests are included.
- `4a5bc81e26`: mapped obsolete-record cleanup distinguishes separate files
  (including cloned incarnation IDs) and actual mapping ranges. It preserves
  overlapping pinned records, validates stale scope generations and removes the
  old 16-block cleanup cap. Five focused tests exercise 17-block extents,
  mapping aliases and final lease release. This probe is not physical retirement
  authorization, and region-zero cleaner routing remains gated.
- `ec074623eb`: decoded root winners preserve null globals and empty table
  replacements independently of physical root records. Malformed globals with
  zero or multiple encoded references fail. A new negative regression first
  reproduced object 41 being resurrected after loss of a committed null root.
  Missing nonobject publications now remain in version reduction: a selected
  missing record fails, while genuinely superseded/reclaimed metadata is allowed.
- `1c5dd957e9`: real-file sparse-ID workload with three live nodes, an actual
  cycle and aliased persistent roots; compact IDs versus 0, 2^20, 2^40.

Final full default suite: **1619 passed, 0 failed, 11 ignored**, 42.40s.
Final full MVCC suite: **1761 passed, 0 failed, 11 ignored**, 47.17s.
The additional ignored sparse workload was executed explicitly in both builds:
**one test passed per build**, three rounds each for compact/sparse cases,
12 total measurement rows. Both ledgers passed the independent structural/
semantic-assertion checker. Process RSS/HWM and file allocation are not component
RAM or device-write measurements. Sparse IDs generated more GC metadata despite
holding the live object count at three; no flat storage-cost claim is made.

The initial combined default run had three failures: a schema3 test corrupted
an old wire offset, and the first root fix rejected superseded missing roots too
early. Both corrections are covered by the final full suites; failing logs are
preserved. Native Wasmtime/WasmGC collector paths remain unchanged.

This is not completion of scan-only history reclamation. Production recovery
still rejects control authority until the capture writer and all replay paths
are integrated. Canonical nonobject provenance and cross-cut root/size joins,
full history/PGC/control rollover, reserves and multi-region routing remain open.
A separate audit found that whole-dead-chunk retirement needs source-pin review;
the current green suites do not settle that lifetime obligation. Candidate and
whole-dead-pin implementation workers were released only after the checkpoint
suites and sparse runs completed.

### Global nonobject selection, carried copies and whole-dead pins

Checkpoint `cf4454a3e0`; [runtime evidence](gc-evidence/2026-10-26-global-metadata-pins-runtime.json)
records the exact 21-file tested snapshot, commands, log hashes, initial failures
and the final formatting-only difference in `persist.rs`.

- `8a5e6f0491`: strict capture resumes after opaque certified cuts, rejects
  abandoned/unresolved uncovered transactions, counts only new final LPs and
  retains the previous boundary when nothing committed. A single strict scanner
  replaces the extra raw-entry prepass. Five new tests include covered corrupt
  bytes, absent prefixes, exact successors and ownership changes after inventory.
- `50731a5408`: object candidates carry either retained ordinary provenance or
  opaque selected-control witnesses. Canonical origins and all observed copy
  serial/predecessor conflicts are checked before selection/liveness. Eight
  carried-candidate tests include actual physical retirement and erasure of
  original object/LP and intermediate relocation-proof records before reopen.
  They do not demonstrate physical reuse or complete old control/carrier rollover.
- `5b300da1f5`: whole-dead chunk retirement now requires authority borrowed from
  the real quiescent permit. Atomic intent acquisition protects all span writes,
  flushes and fences. Pins/intents/capacity yield blocked/incomplete progress
  without advancing the candidate; errors quarantine exclusion. Five new whole-
  dead tests plus one registry test cover 17-block spans, aliases, other-region
  pins, public collection yielding, writable-tail refusal and failure recovery.
- `cf4454a3e0`: every root/size version retains canonical region/incarnation,
  final-LP and ordinal provenance. Region parts defer root/size body validation;
  global merge checks all versions before selecting and reading bodies. Same
  data pointers do not make separate publications identical. Missing older
  records cannot block a newer cross-region value, and missing selected records
  cannot resurrect old values. Fourteen module tests plus a real-file merge
  regression cover typed empty roots, sizes, carried facts and conflict cases.

Final default library suite: **1653 passed, 0 failed, 11 ignored**, 43.10s.
Final MVCC library suite: **1795 passed, 0 failed, 11 ignored**, 46.97s.
Focused recovery: **257 passed**. Whole-dead selector: **6 passed** (five new
plus an existing test). Atomic retirement backpressure selector: **1 passed**.
Initial failures were a test-only ambiguous trait call and a conflict diagnostic
that omitted the expected object/version; both are corrected without relaxing
runtime validation. Original Wasmtime/WasmGC collectors remain unchanged.

The [sparse-ID measurement report](2026-10-26-gc-sparse-id-measurements.md) is
preserved in `251eaed7ed`; all twelve referenced artifact hashes were verified.
It belongs to the earlier tested snapshot, not this later implementation. Sparse
IDs add two dirty leaf/ancestor paths per collection in the existing GC mark
encoding, explaining the measured metadata increase exactly; device-write and
component-RAM observations remain unavailable.

The full goal is still active. Production control replay/capture publication,
allocator floor restoration, real history/control/PGC rollover, reserves and
multi-region copying remain incomplete. A newly identified activation obligation
is legitimate stream birth after a seal: current complete-inventory validation
rejects unknown streams, while thread leases can allocate/reuse names. A separate
finite model is being prepared for captured global birth floors and monotonic
fresh names, including unused pre-seal leases and cross-region first use. The
existing 105-case inventory gate remains unchanged and does not prove that new
protocol. No runtime birth exception has been enabled yet.

### Post-seal application-stream birth gate

The independent parent run of `scan_stream_birth` matched **68/68** expected
outcomes: 42 positive checks, 20 unsafe fault controls and six reachability
witnesses. All 71 executable live/frozen input hashes, 68 log hashes and the TLC
jar hash were verified against the completed report. Exact commands and hashes
are in [the evidence record](gc-evidence/2026-10-26-stream-birth-model.json).

This finite extension covers fresh names above the selected global issuance
floor, unused old leases, cross-region first use, complete sequence-zero replay,
provisional rollback, cumulative recapture, observed-name restoration and checked
exhaustion. Known captured streams retain their exact authority; they never fall
back to genesis. It uses two regions, names 1 through 7, two seals and at most one
crash along fixed trajectories. It does not prove arbitrary histories, physical
write ordering or durable reservation of a lease with no durable record.

The gate is accepted for dependent runtime implementation. The existing 105-case
capture-inventory gate remains unchanged. Production control recovery is still
disabled; reader classification, allocator restoration and capture publication
must be integrated and tested before activation. Original Wasmtime/WasmGC
collector directories were checked against the task baseline and are unchanged.

### Reject stale append tails before mutation

Both data/log tail predicates now require the current stream pointer and a
terminal successor link, in addition to generation/owner/sequence checks. All
six File/DAX/VMemory direct append paths enforce the same condition before
writes or cursor changes. Legitimate capacity/kind rollover still works.
DurableRegionLog callers hold the allocator lock across precheck, conditional
refresh and append; stale linked predecessors trigger that existing refresh.
Raw-copy reservation and commit-LP patching are separate paths under audit.

Eight focused tests passed, including actual two-handle file snapshots,
generation mutation, zero-write refusal and successor adoption. Full default:
**1661 passed, 0 failed, 11 ignored** (43.45s). Full MVCC: **1803 passed,
0 failed, 11 ignored** (47.12s). The first build failed only because a DAX
fixture called a nonexistent convenience helper; the corrected fixture uses
the existing allocation API. [Exact source/log hashes and commands](gc-evidence/2026-10-26-terminal-tail-runtime.json)
are recorded. DAX tests are not device power-loss evidence.

The same tested snapshot removes the unused directory-specific resident cleanup
method; no call sites remained. Mapping-aware chunk cleanup and volatile record
compaction remain. Native Wasmtime/WasmGC collectors are unchanged. This is a
prerequisite for exact successor reservation, not completion of captured-floor
installation or safe history/control rollover.

### Next integration batch — not yet verified

After tested checkpoint `1a3e4108c7`, the working tree is integrating selected
replay plans for known and post-seal application streams, a shared control-attempt
metadata scan, and monotonic stream issuance/restoration primitives. Root/size
metadata now consumes that selected plan rather than enumerating only the sealed
contract. New file-backed tests cover born-stream roots/sizes, truncated supplied
inventories and equal-version carried/ordinary conflicts. This batch has not yet
passed a combined compile or test run; the prior full-suite counts do not apply.

The mutation audit also found that commit-bit patching and raw-copy writes could
trust cached allocation state. Commit-bit patching now checks current physical
tail identity and entry CRC before mutation, with a new zero-write refusal test.
Full commit-marker ABA protection still needs an exact append receipt carrying
log allocation and transaction identity. Raw-copy integration is changing from
address-only destination arguments to a private, non-cloneable reservation held
by the copy operation; backend ownership/refresh handling and regressions are
still being completed. These changes preserve the existing exclusive, sequential
copy protocol and do not claim concurrent or crash-durable reservations.

Production control recovery/capture publication remains disabled. Monotonic
names plus permanent cumulative stream inventories would still grow metadata;
safe forgetting of fully retired stream descriptors needs a separate checked
protocol before any bounded-history/storage-envelope claim. Allocation-frontier
reconstruction from provisional control/carrier LPs does not grant those LPs
semantic authority, nor does a captured final txid replace every retired txid
observation. Both remain explicit writer/retirement obligations.

### Verified post-seal replay and raw-copy ownership checkpoint

The integration batch above is now tested. [Evidence](gc-evidence/2026-10-26-birth-reservation-runtime.json)
records the exact 20 Rust source hashes, commands, feature sets, log hashes and
initial failures. Final focused suite: **326 passed**. Full default: **1708
passed, 0 failed, 11 ignored** (44.03s). Full MVCC: **1850 passed, 0 failed,
11 ignored** (48.32s). Two corrected lease-expectation tests also passed alone.

Selected bundles now own scoped replay plans and inventories. Known streams
preserve exact captured boundaries; eligible born streams replay complete seq0
history. Plans reject cross-bundle use and changed scope/index/header counts.
Root/size reduction consumes the same plans, including post-seal values.
Control seal/carrier reducers share attempt metadata, observing provisional
allocation maxima without granting publication authority. Bootstrap deliberately
reads only log/allocation metadata until newest-seal selection and selected
envelope/closure validation; full semantic inventory comes afterward. This costs
an extra physical metadata pass, not a second LP metadata buffer.

The stream allocator issues checked fresh names, retains cleanup accounting for
retired names, captures issuance under the GC permit, restores global maxima
without conflating them with the selected birth floor, and uses opaque selected
receipts for scoped binding. Lease tokens reject stale/foreign process-local
handles. Actual control recovery admission/floor installation remains future work.

Raw copies now hold a private non-cloneable reservation through writes and
finish. Physical head/touched-span generations and terminality are checked before
mutation. Duplicate reservation fails; valid live claims survive rebuild; dropped
claims clear only after successful rebuild. Maintenance replay explicitly rebuilds
under the storage lock before restarting the cleaner. A regression proves that
raw completion still creates no relocation certificate. Commit-bit patching now
checks current tail allocation and CRC; exact append receipts remain necessary
for complete ABA protection.

Initial testing caught the bootstrap data-header ordering regression, a root
fixture encoding error, a diagnostic mismatch and two old name-reuse expectations.
All were corrected without relaxing publication, generation or cleanup validation.
The original Wasmtime/WasmGC collector directories remain unchanged. Safe control
publication, complete rollover/reserves, production recovery activation, receipt
binding, remaining region support and comprehensive measurements are still open.

### Finite stream-descriptor forgetting extension

Independently reproduced and verified **40/40** expected outcomes: 12 positive
checks, 16 unsafe controls and 12 reachability witnesses. All 44 live/frozen
inputs, the TLC jar and 40 log hashes match the completed report.
[Exact evidence](gc-evidence/2026-10-26-stream-forgetting-model.json) is preserved.

The extension permits omission only after previous committed authority already
tolerates complete absence, all three physical header roles are durably retired,
assignments/pins and semantic dependencies are discharged, and the global name
floor/cumulative count are carried forward. It explores two names, two cycles
and four seals in one scope, including delayed headerless leases, partial
retirement, lost acknowledgments and missing-newest rejection. It has no durable
per-name tombstone. Semantic discharge and atomic seal closure remain explicit
abstractions; fairness and finite bounds do not establish a general storage bound.

The gate is accepted for dependent implementation within these limits. The prior
68-check stream-birth gate is unchanged. Runtime still requires cumulative
inventory union; no descriptor omission has been enabled. Immutable layout/PGC
rollover and live canonical origin dependencies remain separate obligations.

### Exact append receipts and region-local evacuation

Verified 42 focused tests, then the full default suite (1,725 passed, 11 ignored)
and MVCC suite (1,867 passed, 11 ignored), with zero failures.
[Commands, source hashes and logs](gc-evidence/2026-10-26-append-receipt-multiregion-runtime.json)
record the exact evidence and minor formatting/warning-fix differences.

Commit markers now carry an opaque receipt captured by the actual append. Native
receipts bind storage incarnation, stream, allocation generation, log sequence,
entry index and complete LP preimage including transaction ID. Volatile receipts
use explicit actor identity and monotonic append ordinals. A marker cannot commit
an identical-looking replacement after retirement/reuse, a different transaction,
or another backend's LP. Retrying the same LP after a lost acknowledgment remains
idempotent. Commit marking, subsequent flush and fence use the receipt's actual
region, independently of later application placement. Real-file tests exercise
reuse, reopen, changed placement and exact retries; negative native tests inspect
zero mutation before rejection. This does not yet bind every earlier transaction
effect to one destination; that integration remains open.

GC copy-certificate publication now explicitly routes its data, LP and durability
operations to the source/replacement region. The cleaner no longer rejects region
one solely because application routing selects zero. A real-file cleaner test
uses acknowledged/recovered PGC liveness, moves the live object out of a mixed
chunk, preserves its alias/value/version, retires the source and reopens correctly.
Cross-region evacuation is still unsupported. The initial fixture visibility
compile error was fixed through an existing layout API, without widening fields.

Original Wasmtime/WasmGC collector directories remain unchanged. Production
control capture/recovery activation, shared append exclusions and complete
transaction binding, finite history rollover/reserves, and measurements remain
unfinished. These tests do not establish a storage bound or device power-loss
guarantee.

### Publication binding integration in progress

After checkpoint `1602f07f09`, transaction preparation now fixes a destination,
holds runtime/cohort admission, and retains its binding with suspended workspaces.
Data, LP, flush and fence operations use that destination. Layout fanout requires
all participant guards. Publisher stream/transaction checks precede data writes.
Uncertain final LP outcomes quarantine the cohort and cannot be cleared through
ordinary abort. Synchronous compaction uses a capability borrowing its real GC
permit; it does not acquire a fictitious user-transaction permit.

Intermediate checks passed 28 binding/state/allocator cases. An exploratory full
default run passed 1,688, failed 51, and ignored 11: direct publication fixtures
mostly lack the newly required binding; one replaces its backend after binding.
Those callers are being migrated through real preparation, preserving their
assertions. This is **not a green or completed checkpoint**. Native append-policy
floor/eligibility integration and final default/MVCC reruns are still required.
[Intermediate log hashes](gc-evidence/2026-10-26-publication-binding-integration-pending.json)
are retained separately from accepted checkpoint evidence.

The exact control-record publication plan passed eight focused tests. It checks
framing/closure, fresh serial/nonce/transaction ranges, ordered carrier encoding
and seal-last encoding, including records above 64 KiB. The plan is immutable
input for concrete physical reservation; it grants no capture, commit or trim
authority. The reserved publisher and complete semantic capture remain pending.

### Publication binding and native append-policy checkpoint

The default library run passed **1,759 tests**, failed none, and ignored 11.
The MVCC library run passed **1,901 tests**, failed none, and ignored 11.
Both use offline Cargo, four build jobs and four test threads. Source and log
hashes are recorded in
[checkpoint evidence](gc-evidence/2026-10-26-publication-binding-policy.json).

A transaction now retains one authenticated destination, runtime admission and
all selected-cohort append leases through suspension and publication. Data,
layout fanout, commit LP, flush and fence use the binding. Partial selected
cohorts, wrong publisher/transaction identities, missing runtime admission and
route changes are rejected before the affected write. Uncertain final commit
outcomes quarantine the cohort; ordinary abort/retry cannot pretend they failed.
Maintenance publication borrows the real exclusive GC permit.

File/DAX append policies share actual backing identity and revisions, enforce
selected log/data allocation floors, and exclude covered tails. Refresh after
explicit authorized predecessor removal now agrees with reopening for raw
GC_COPY bodies: prior observation does not pin obsolete copies forever. The
carried-object regression refreshes the still-open backend before dropping it,
then retains its existing reopen/materialization checks. This does not claim
that the current cleaner automatically retires every GC_COPY predecessor.

The 14 recovery-fixture failures from the exploratory full run were corrected
by installing actual selected policies before valid suffix appends and making
negative fixtures explicitly corrupt their images. Publication fixtures use
real preparation and generated stream identities. No production checks were
relaxed to admit unbound writes. The immutable control-byte publication plan
has eight passing tests, but grants no physical reservation or trim authority.

Original Wasmtime/WasmGC collector directories are unchanged against baseline
`517be9f314`. Shared libcalls changes are limited to transaction commit failure
handling. Production control capture/admission and recovery activation, physical
reservations, finite history rollover and long-run measurements remain open.
The unlinked control-space planner and nonobject-capture drafts are excluded
from this checkpoint and its test claims. No bounded-storage or device
power-loss guarantee follows from these library results.

### Exclusive capture, physical reservation, and allocator bootstrap

After `e928f5c2e1`, the focused integration/recovery run passed **81 tests**.
The full default library run passed **1,805**, and the full MVCC library run
passed **1,947**; each full run failed none and ignored 11. Commands and hashes
are recorded in
[checkpoint evidence](gc-evidence/2026-10-26-capture-reservation-bootstrap.json).

Capture now borrows the real quiescent GC permit and excludes mutation through
every participating actual storage backing. Readers are authenticated by backing
identity, incarnation, region membership and selected revision. Native operation
counters cover append/allocation, refresh, LP updates, retirement, raw mapping
writes, resize and reformatting. Capture acquisition uses the existing operation
mutex identities; the resulting capability retains no mutex guard across I/O.
A clean drop releases exclusion. Once preparation writes begin, dropping the
capability retains pending recovery state, including the actual mapping/file
handle: closing every alias cannot clear it or allow inode reuse to impersonate
the old backing. No authenticated completion/recovery release is implemented yet.

The control reservation owns the exact immutable encoded plan and all-region
geometry. It checks actual attempt/LP frontiers, allocator availability,
generations, headers and selected scopes before any write. Capacity failure in
a nonpublisher region produces no preparation writes. Initialization consumes
only preclaimed extents, initializes every required successor before carrier
records, and writes the seal last with native append receipts. No unreserved
allocator fallback exists. Fresh small carrier/seal batches require four new
blocks, plus requested successors. The new reserved initializer fences its empty
header before exposing Active allocation metadata, then fences metadata before
linking a predecessor. A completed physical write is not semantic installation
or retirement authority; the reservation deliberately has no unchecked release.

Typed nonobject capture requires that barrier, reads fresh selected authority,
rejects incomplete transaction boundaries, and preserves global/table roots,
null/empty clears, memory sizes and versions. It does not prove capture of every
record class. The object/copy/layout/PGC/linear-memory obligations remain open.

Publication bootstrap now runs before user admission, scans actual headers in
all regions (including unsealed, empty-log, data-only, undo-only and provisional
streams), and joins observed/selected/RAM issuance floors. Independent runtime
aliases share one canonical issuer for the exact cohort. The runtime retains its
coordination slots across the last native handle closing, preventing a second
issuer on reopen. Full selected revision checks prevent reusing stale authority;
validation uses a fresh selected physical snapshot so subsequent valid suffix
publications remain usable. This synchronous metadata scanning has not yet been
measured at large scale and is not claimed to be constant-work initialization.

Exploratory runs exposed and fixed malformed new fixtures, a repeated fixed
address in test readers, old image helpers using untagged data streams,
and the real issuer/coordination lifetime bug. Actual mapped-view readers replace
unnecessary fixed windows in the new metadata fixtures. Existing store recovery
and write-skew assertions were retained; scanner checks were not weakened.

**Remaining crash gap:** interrupted multi-block allocation can leave mixed
Active/Free or new-Active/old-Retired spans. Existing rebuild/retirement repair
cannot yet restore every such image. Moreover, ordinary File/DAX allocation still
uses metadata-before-header ordering; the new reserved initializer alone cannot
justify a global repair rule. A separate allocation model and persisted-prefix
matrix are in progress, before that repair is activated. They are excluded from
this checkpoint's passing test claims. Production complete capture, selected
recovery/install/release, safe history rollover, and sustained cost measurements
remain unfinished. Original Wasmtime/WasmGC collector directories remain
unchanged against `517be9f314`; no device power-loss or bounded-storage claim is
made by these passing library tests.

The MVCC non-test library build check also passed. Subsequent model review
identified another open persistence-ordering obligation: LP bytes must become
durable before an increased entry count can expose a reused stale slot. The
current reserved writer has not yet added that intervening fence. This is a
known next correction, not covered by the passing non-crash publication tests.

### Allocation/publication crash gate and reproduced failures

After checkpoint `c42d8d9912`, independent TLC verification matched all **62**
expected outcomes: 31 positive checks, 12 deliberately broken controls, and 19
reachability witnesses. The parent verified 66 source/frozen inputs, the jar,
report binding and all 62 logs. [Gate evidence](gc-evidence/2026-10-26-allocation-publication-gate.json)
records the exact hashes. Bounds are one 1/3-cell allocation, two crashes and
three attempts; metadata records persist as coherent old/new units, not as an
atomic whole span. Global overlap detection remains an abstract model input
requiring concrete runtime tests. Completion repair assumes every relevant
writer durably initializes the empty header before Active metadata, and exact
LP bytes before publishing the count. Ordinary allocation still needs updating.

The linked persisted-image allocation regression suite passed two cases and
failed two, reproducing three fresh-span and six reused-span incomplete images.
Those tests require retained authority to remain usable and are intentionally
red pending repair; startup rejection is not counted as successful resumption.
They use explicit independently fsynced image snapshots, not a claim of actual
device power-cut coverage. The completion plan remains active.

### Cross-identity allocation gate

The original 62-case model fixed the retired owner/kind to the replacement's
identity. Actual allocation can reuse a coherent retired extent for another
stream or record kind, so rejecting those crash images was an availability gap.
The extended model derives the old retired identity independently, requires all
remaining retired cells to agree on that identity and extent/generation, and
keeps Log allocations singleton. It preserves strict rejection of corrupt
Active/Free metadata, conflicting retired identities, and mixed reusable states.

Parent independent verification matched all **138 expected outcomes**: 78
positive checks, 15 negative controls, and 45 reachability witnesses. All 142
inputs, the tool jar, report binding and 138 logs were independently checked.
[Exact evidence](gc-evidence/2026-10-26-allocation-cross-identity-gate.json).
The 21 legal identity combinations include log/data/undo singleton reuse and
data/undo three-cell reuse; generation and crash bounds remain finite. Runtime
broadening was authorized only after this reproduction. Concrete image tests
must still establish the planner's correspondence and global preflight behavior.

### Partial allocation repair and LP visibility checkpoint

The allocation repair now passes the crash-image regressions that previously
failed. Focused integration passed **62 tests**. The full default library passed
**1,832** and the full MVCC library passed **1,974**; both failed none and ignored
11. [Runtime evidence](gc-evidence/2026-10-26-allocation-repair-runtime.json)
records the commands, frozen source hashes and log hashes.

Custom persistent regions now use **TRG4**. Older TRG3 images are rejected before
repair writes; no reader/migration fallback was added. Every framed File/DAX
allocator fences a fresh empty header before any Active span metadata and fences
the metadata before linking the extent. Both ordinary and reserved log writers
fence exact LP bytes before increasing the visible entry count. These ordering
changes add necessary durability barriers; no throughput improvement is claimed.
Bare linear-payload extents remain outside framed-allocation completion.

The read-only allocation planner globally validates all occupied anchors and
neighboring spans, derives an exact new identity, and completes only compatible
Free or one coherent old Retired identity at generation+1. Old/new stream owner
and log/data/undo kind may differ under the independently accepted 138-case gate.
Old logs remain singleton; mixed reusable states, inconsistent identities,
nonempty initialization, overlapping anchors, early links and partial Sealed
extents reject. Strict append-policy validation runs against projected repaired
metadata before any physical repair or allocator reset. Repair then flushes the
whole changed extent and fences; interrupted repair is safe to repeat.

Concrete tests cover 21 legal reuse combinations and 78 independently fsynced
persisted subsets, each reopened twice, plus planner masks and every repair
prefix. A valid earlier repair candidate followed by a later corrupt extent
must reject with zero write/flush/fence attempts and unchanged bytes. An installed
policy with an invalid required tail also prevents every otherwise valid repair
write. The persisted-image scripts model selected crash cuts; they do not record
actual device power cuts or prove arbitrary byte-tear atomicity.

A separate sequential native-alias regression reproduced a stale allocator
rewriting another handle's data header. Both persistent backends now compare
all current physical metadata cells with their cached candidate before RAM
reservation or header initialization. File and research-DAX alias tests, plus a
17-block late-generation change, preserve bytes/RAM on rejection and permit a
refresh/retry. This is a stale-candidate check; normal callers still use the
canonical operation lock for concurrent writes. Physical identity lookup errors
now propagate instead of falling back from a real file to its incarnation UUID.

Exploratory failures also corrected the old fixed TRG3 size assertion, a test
fixture using uninitialized raw mapping as a durable allocator, and the DAX test
trying to reopen an already-unlinked research tempfile. Production checks were
retained; the DAX fixture uses two actual mappings of a named file in research
persistence mode, not a claim of device DAX coverage.

Original Wasmtime/WasmGC collector directories are unchanged against
`517be9f314`. This closes the reproduced allocation/count ordering gaps, not the
whole completion plan. Cross-runtime execution ownership, complete control
capture/replay/atomic installation, maintenance-history rollover and sustained
storage/cost measurements remain open. The design handoff is
[production orchestration](2026-10-26-control-activation-orchestration.md).

### PGC supersession and abandoned-stream protocol gate

The coordinator independently reproduced all **74 expected outcomes** for the
new capture-supersession extension: 30 positive checks, 17 fault controls and
27 reachability witnesses. Every live/frozen input, tool jar and TLC log hash
was verified. [Exact evidence](gc-evidence/2026-10-27-capture-supersession-gate.json).
The accepted earlier capture-inventory model remains unchanged.

The model makes the complete selected control seal the sole receipt for resetting
old PGC state and discharging an immutable abandoned application-stream endpoint.
It requires resolved uncertain commits, fenced current linear bytes, complete
durable/host graph coverage, exact endpoint/successor and allocation floors, and
no live writer, raw-copy or unsettled retirement capability. No abort or extra
GC completion LP is invented. Recovery before sealing retains old authority;
recovery afterward uses the new replacement even during partial retirement.

This is a finite two-cycle, three-object, one-crash protocol check. Its producer
predicates are runtime implementation obligations, not caller assertions or a
proof of production activation, arbitrary histories or device power-loss safety.
The first independent run passed but exposed a copied report label; the corrected
runner was frozen and independently rerun in a fresh output directory. Only the
correctly labeled second report is the accepted evidence above.

### Physical execution ownership checkpoint

The full default library passed **1,846 tests** and MVCC passed **1,988**;
both failed none and ignored 11. A final 50-case ownership/publication/bootstrap
suite and non-test MVCC build passed after correcting a test-only Arc import.
[Exact source and command evidence](gc-evidence/2026-10-27-execution-owner-runtime.json)
records that import-only delta explicitly rather than attributing earlier full
suite runs to different source hashes.

One runtime now claims actual File/DAX backing identities before execution
recovery, native repair or exposing transactional linear memory. Independent
runtimes overlapping an owned backing reject before effects; intentional aliases
share the same runtime owner. Source leases retain the same owner after Store,
Runtime and mapping handles close. Duplicated file descriptors preserve backing
identity without occupying fixed mmap windows. Append leases participate in the
native claim interlock, preventing first-owner claims from racing publication.

Concrete tests cover hardlink aliases, zero-I/O rejection, same-runtime sharing,
separate logs sharing one linear file, real instance creation, and reopening an
exact fixed window while only a source lease retains the old owner. Five older
recovery fixtures now release their original owners before modeling a restart;
the concurrent inspection fixture uses its original owner's explicit token.

Ownership is process-local. Metadata/diagnostic preparation of unclaimed storage
does not acquire execution rights; native guards prohibit ownerless mutation
after execution claims it. Instance construction still masks transactional
sidecar errors through its existing OutOfMemory conversion; tests independently
check the precise owner denial and zero effects. Original Wasmtime/WasmGC
collector directories remain unchanged. This checkpoint does not complete
control capture/replay/installation, history rollover or workload measurements.

### Complete capture, selected recovery and physical retirement checkpoint

Default: **1,908 passed, 0 failed, 11 ignored**. MVCC: **2,050 passed, 0 failed,
11 ignored**. Focused activation passed 188 tests (one ignored); the subsequent
90-case repair/dependency suite and non-test MVCC check also passed.
[Exact commands, compiled-source and log hashes](gc-evidence/2026-10-27-control-retirement-runtime.json)
include the failed exploratory runs and their fixes. Cargo depfiles identify the
actual compiled source sets; common inputs stayed unchanged between full suites.

The production pipeline now excludes native aliases during exhaustive survivor
copying, reconciles actual linear rollback, captures all scoped physical streams
and nonobject facts, reserves the complete carrier/seal publication, retries exact
uncertain steps, verifies actual selected semantics, and atomically installs
native, runtime and local authority. Selected replay merges the whole mapped
cohort before undo materialization or exposing recovered objects.

After installation, a separate cursor keeps user admission closed and native
aliases excluded. It retires covered logs before body extents, preserving actual
uncovered LP dependencies, carried replacement bodies, current resident/host
sources, immutable layouts and source pins. Closed observations of retained
maintenance streams grant no prefix permission. Whole-span generation/owner checks
precede writes. Matching partial retirements and uniform Retired metadata are
flushed and fenced before reuse; I/O errors retain the exact source token.

Actual-file integration removes original history, retries flush/fence failures
across fresh GC permits, preserves an online host-only survivor, and cold-reopens
with durable roots only. Independent runtime retirement rejects with zero I/O.
Additional regressions preserve required pending undo and retained PGC pages
without reading covered corrupt LPs. Cold writer restoration stages policies
from actual mapped metadata, not stale alias allocator caches.

The common undo join now validates retained committed undo headers before using
their version floors. Later authenticated committed versions suppress obsolete
pending rollback; required missing/reused rollback bytes remain fatal. Opening a
single region no longer performs implicit whole-cohort undo reclamation. Existing
PGC-only addressed-manifest history retirement remains supported before control
activation. v4 control codecs and RGC4 anonymous-count frontiers reject old formats.

This checkpoint is **not completion of the entire plan**. Dropped write-started
publication rediscovery, automatic forget-only successors, unchanged-copy reuse,
space reserves and sustained/complete cost measurements remain open. No native
Wasmtime/WasmGC collector algorithm was changed.

### Retained publication adoption, copy reuse and automatic forgetting

Default: **1,930 passed, 0 failed, 12 ignored**. MVCC: **2,072 passed, 0 failed,
12 ignored**. The 17-case address/adoption/capture regression focus and the
non-test MVCC check also pass. The added ignored test is an opt-in sustained
physical qualification, executed separately.
[Exact sources, commands, results and limitations](gc-evidence/2026-10-27-resume-reuse-runtime.json)
bind both library binaries to their actual Cargo depfile inputs. The unlinked
allocation-profiler and additional worker test drafts are excluded.

A registered uncertain control publication now retains its actual complete plan,
mapped cohort, original ownership and replay cursor after all original handles
close. A fresh Store finds that cohort by actual FD identity, adopts its original
idle Runtime before a competing claim, completes the same reserved attempt and
scans the retained maps. Wrong linear backing rejects before I/O. Lost retry
acknowledgements remain retryable. A new Engine discards old runtime type indices
and binds recovered layouts during instantiation. Native two-region File and
research-DAX adoption tests and the public Store fault matrix pass.

Exhaustive capture reuses an unchanged current certificate only after ranged
validation and a matching resident-source recheck. Updated versions still copy
and publish. Completed physical retirement hands the same exclusion to an
automatic forget-only successor: it removes only proven absent eligible names,
transfers their counts and preserves all other facts. Current source guards
defer optional forgetting without failing completion. Actual capacity refusal
does no publication I/O, preserves the selected checkpoint/cursor and keeps user
admission closed; it does not promise progress on a device without free space.

Sustained multi-region tests found and fixed two additional production issues.
Live leaf sources use region-local blocks, whereas merged recovered sources use
global blocks. Descriptor routing now authenticates actual backing/range first.
The cleaner distinguishes authenticated unequal sources even with equal numeric
addresses; identity lookup errors still fail closed. Complete captures also
represent unused reserved GC streams in every region with genuine empty Genesis
observations. These permit later first use without inventing retirement cuts.

The initial qualifications run 40 update/collect/cold-reopen rounds for each
population 4/8 with one/two fixed 128-block files, in both default and MVCC:
**320 completed rounds**, plus eight setup collections. All 4,096 array slots,
values, self links and root aliases are checked every round; the actual array
record exceeds 64 KiB. The guest-tail verifier has independent corruption
negative controls and changes no original seven-case measurement workload.

| Backend | Live objects | Maximum occupied payload blocks | Minimum free payload blocks | Distinct reused block keys | Generation advances |
| --- | ---: | ---: | ---: | ---: | ---: |
| One region | 4 | 25 | 99 | 24 | 586 |
| One region | 8 | 33 | 91 | 32 | 898 |
| Two regions | 4 | 33 | 212 | 34 | 694 |
| Two regions | 8 | 41 | 196 | 50 | 1,006 |

The two configurations have identical structural results. These runs used tmpfs
files: they establish finite physical-generation reuse and semantic recovery,
not SSD latency or power-loss durability. Sampled physical/cell peaks, GC report
work, whole-scenario mapping I/O, nested GC-call I/O and process RSS/HWM remain
separate in the linked evidence. A complete component allocation/cost ledger and
larger scaling remain open; this checkpoint does not complete the entire plan.

The additional MVCC qualification uses actual ext4 files on `/dev/nvme2n1p2`:
another **160 measured rounds and four setup collections pass** in 83.53 seconds.
Its structural ranges and generation reuse match the tmpfs MVCC run. This brings
the checkpoint to **480 measured rounds plus twelve setup collections**.
[The separate ext4 ledger](gc-evidence/2026-10-27-resume-reuse-ext4-mvcc-physical.json)
preserves filesystem context and costs separately. Successful mapping flushes
on ext4 do not substitute for device traffic measurements or real power-cut
testing.

### Final resident lifetime, cost and scale completion

The remaining revised plan is complete for the current scan-based prototype.
Default: **1,952 passed, zero failed, 13 ignored**.
MVCC: **2,094 passed, zero failed, 13 ignored**.
Both non-test library checks pass. Opt-in measurements run separately from the
ignored library-test counts: **556 measured rounds across 54 scenarios** on
ext4, with exact commands, source inputs, binary hashes and raw-ledger hashes in
[completion evidence](gc-evidence/2026-10-27-gc-completion-runtime.json).

Final production-source qualification includes 160 same-Store rounds in default/MVCC,
240 default physical reuse/reopen rounds at 32/128/512 live objects on one/two
regions, the original seven-workload matrices in both modes, twelve independent
allocation-profile cells, and compact/sparse numeric-ID recovery. Earlier
MVCC scale results remain a separately identified pre-retention-fix baseline.

The final sparse fixture correction uses the live Store's owned mapping for
its additional scan, preserving the real cold reopen in every round. Both
sparse targets pass after correction. This changed only an ignored test helper;
all production input hashes match the full suites and cost runs. The evidence
records both binary/source variants and retains the initial fixture failure.

Actual same-Store tests exposed obsolete record cells, dead sparse entries and
dead-object version entries accumulating at a fixed live population. The fixes
reuse identical admitted mapped records, finish a quiescent resident sweep on
both optional-forget paths, and remove only completed-mark dead metadata while
preserving allocation and unrelated reservation floors. Across forty rounds,
current records and version entries stay at 32/128; cell pools stay at 96/384,
with 64/256 reusable free cells. Stable ObjectIds and aliases need no stack-frame
rewriting.

The [memory report](2026-10-27-gc-memory-costs.md) separates requested allocation
origins, phase activity, window peaks, retained data and Store-drop checkpoints.
The [write audit](2026-10-27-gc-write-cost-audit.md) records actual append,
visibility, allocator and retirement writes. A narrow fresh-copy optimization
removes six redundant flush/fence pairs in its three-collection comparison,
with unchanged mapping writes. These measurements do not equate requested heap
bytes or repeated flush coverage with physical RAM or device traffic.

No new durable protocol model result is claimed for this checkpoint's resident
cleanup and test instrumentation. The earlier formal gates remain preserved;
the final source-bound runtime tests cover the integrated implementation.
The 256-block matrix exhaustion is retained as a real capacity failure, followed
by a committed-prefix recovery regression and successful 1,024-block matrix.
No new speculative fault matrix, directory architecture or default RAM limit
was added to close this plan.
