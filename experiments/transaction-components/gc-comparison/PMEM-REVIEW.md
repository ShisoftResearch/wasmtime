# Native PMem sidecar review

Source review only. The two-file test patch has no identified production-backend
or recovery-oracle blocker. One script robustness issue should be fixed before
launch: optional GDB failure can abort required stress execution. Two evidence/
provenance checks also need tightening or explicit scoping below. This reviewer
ran no script, test, build, Cargo, objdump, GDB or remote command and changed
only this review file. Astra independently reviewed the same bounded scope.

## 1. Execution blocker: optional debugger can terminate required qualification

remote_pmem.py's GDB subprocess has timeout180 but no TimeoutExpired/OSError
handler. An available debugger that hangs, exceeds its startup/line-breakpoint
budget, or disappears before launch aborts the whole script BEFORE six required
stress trials. That contradicts optional witness semantics. Missing GDB is
handled correctly as false; unsuccessful ordinary GDB exit also becomes false.
The exceptional failures need the same treatment.

Minimal fix: catch optional witness launch/timeouts, retain available stdout/
stderr plus a reason, set debugger_execution_witness=false, write that status,
and continue the required tests/stress. Do not turn failed mandatory native tests
into optional failures. Preserve true only for positive flush/fence site hits
AND successful exact mapping-test completion. An inferior exit status check can
further distinguish debugger exit from tested-process exit. A missing source
site should also be a false optional witness rather than an uncaught next().

## 2. Evidence reporting: static disassembly availability is not recorded

objdump absence silently skips instruction-sites.json. If GDB is also absent,
the fallback message nevertheless says 'disassembly retained'. Record an
explicit static-disassembly available/validated flag and reason. Either require
objdump for this protocol's static evidence or report its absence honestly; do
not infer an artifact was produced from the fallback message.

The instruction scanner also accepts any line containing the word sfence; that
can include a symbol/call annotation, not only the instruction mnemonic. The
CLWB substring check is narrower, but a mnemonic-oriented parser for BOTH CLWB
and SFENCE would better support the stated static-sites claim. Static presence
is still not execution. Source-line debugger hits plus successful completion are
site-execution evidence, not instruction counts, persisted-line counts or a
hardware power-loss experiment. Failed/unavailable witness must remain false.

## 3. Small provenance gap: allowed archive paths versus exact two-file set

The tar guard verifies each member is a regular file at one of two allowed paths,
but does not require exactly one of EACH path or validate that inputs.files keys
are exactly those two paths. A duplicate/missing member or incomplete files map
can pass the structural guard (though pinned correct hashes often make a missing
changed file fail later). If reporting exact-two-file enforcement, require the
member list has length2, unique names equal the two allowed paths, and the
expected digest-map key set is identical. Keep post-extraction content hashes.
The existing archive digest is useful but relies on the separately trusted input
receipt. It does not itself prove the rest of SOURCE still equals the base tree;
that base-source/archive provenance remains the parent's transfer obligation.
No arbitrary archive link/path is accepted by the current explicit-member guard.

## Test patch: source GO

Reviewed b001da24cb against measured runtime8795edc61a for persist.rs and
block_region.rs. The differences are cfg(test) helpers/regression and the existing
ignored real-fsdax mapping-test body. Production PersistEngine/flush selection
is unchanged. No CLFLUSH/CLFLUSHOPT fallback is introduced or requested.

recover_published_stress_objects enumerates each expected writer partition's
ordinals1..object_count using dax_stress_object_id. Both single- and multi-region
recovery paths use that explicit inventory. The result is NOT selected from
whatever happened to recover, so missing expected publications remain errors.
Existing exact recovered counts and payload sample checks remain. The regular
five-record/two-partition regression checks single/combined selection, validates
samples and rejects a missing ordinal. The two file hashes in pmem-test-inputs.json
match the actual b001da24cb file blobs, independently verified read-only.

The mapping test requires RequireDaxPmem and, on the target x86_64 host, X86Clwb.
It writes a nonzero ordinary range, an unaligned cache-line crossing, and65 bytes
ending exactly at4096. After flush/fence it reopens and compares all4096 bytes,
then compares the file read. The printed mode/flush-kind/full-equality witness is
checked by the script. Construction validates effective file DAX; it cannot be
replaced by the research no-op mapping without failing these assertions.

## Harness contracts that are implemented

The script checks both matrix288 and full72 results have successful exits and
completed metadata before extracting/building PMem tests. This is consistent
with deferred execution after GC under the parent's single campaign ordering;
it is not an independent lock against a later concurrent campaign.

A new private0700 child of the owned authorized DAX parent is used. Explicit
WASMTIME_TEST_DAX_PMEM_DIR and TMPDIR avoid legacy default paths; optional
multi-root and inherited byte-budget settings are cleared. Stress gets explicit
budget, seed, non-object-only mode and cleanup policy. Existing unrelated data
paths are not deliberately removed. The fixed-filename tests are confined to
this new child, not the pre-existing PMem workload directory.

The optimized Cargo unit binary is selected from compiler-artifact JSON and
hashed; the command/features/compiler are recorded. Tests are matched exactly,
run serially with pinned NUMA/cpus, and require running1/passed1 plus no missing-
PMem-env skip message. The five real-fsdax checks precede stress. The stress
native test can soft-return on bad config, but requiring exactly one root[0]
summary with positive matching object/recovered counts and positive object/
linear samples prevents reporting that soft skip as completed sized stress.
Six runs are requested: three each at256MiB and4GiB. Runtime completion must be
confirmed by final completed_utc and the validated rows/logs, not merely an exit0
row that was written before later summary assertions.

## Reporting limits

This qualifies the existing native DaxPmem mapping/TMemory/durable-log paths,
separately from FileBacked-on-XFS-DAX three-collector measurements. It introduces
no public three-GC/native-PMem adapter. Effective DAX and hardware mode are
necessary path evidence; source mode, disassembly and optional debugger evidence
must keep their separate meanings.

The small mapping comparison is exhaustive for that mapping. Stress validates
all expected object identities/counts and selected payload samples, NOT every
payload byte. Its object recovery uses the still-live log's recovery snapshot;
it is not a cold close/reopen of that object log. Linear and mapping paths do
explicitly reopen. No device-cache eviction or physical power cut is performed.
The known persistence domain is not independently validated by ordinary reopen.

256MiB/4GiB are per-root budget arguments, not physical write/file-size caps;
object/linear/headroom splitting and object-storage reserve overhead matter.
The seed also mixes process/root identity, so fixed input seed is not identical
cross-process payload sizing. Ordinary OS IO counters do not count user-space
CLWB/SFENCE. The protocol's stated limits are appropriate; no alternative flush
backend, new fallback or durability guarantee is justified by this qualification.

## Receipt

Review UTC: 2026-11-11T06:26:46.052444+00:00

Runtime base:8795edc61a. Test patch:b001da24cb. Execution remains parent-owned.

| Reviewed local artifact | SHA256 |
|---|---|
| remote_pmem.py | `fd3b6db869c43ca06861ab0f265c995a2c2af07bfecca02d6b35126daac14792` |
| pmem-test-inputs.json | `f686f1bf7ad36cb5649223c4b96f0ba8b30a692cf3a35f9ad1bfb709ee8d4f83` |
| PMEM-PROTOCOL.md | `c87e1637ca865207c9ca42a570ad8965a3295101fe7376d0c8f9134f5043afe5` |
