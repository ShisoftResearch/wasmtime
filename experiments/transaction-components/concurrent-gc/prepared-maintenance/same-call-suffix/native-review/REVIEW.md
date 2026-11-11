# Native implementation review

Verdict: no blocking mismatch found against the bounded model and scoped F-only
contract. This is a read-only source review, independently checked by Astra.
Neither reviewer ran Cargo, native tests or benchmarks. Parent owns the ongoing
final feature matrix. The reviewed source and diff are frozen in this directory;
snapshot.json identifies exact hashes and observed HEAD in the shared worktree.

## Contract mapping

| Native location | Reviewed behavior | Model correspondence |
| --- | --- | --- |
| nonobject_metadata.rs: scan_cursor | Every Commit overwrites last with exact after coordinates and txid; filtered entries do not filter commits; pending tail preserves last | Two commits plus pending suffix; FirstCommitOnly and AppendTail faults |
| scan_inner / scan_untrimmed_streams | Publish after successful whole regional scan; empty/discharged plans explicitly None; no baseline endpoint seeding | SuccessfulRecoveryOnly, discharged/provisional witnesses |
| scan_region / scan_untrimmed_streams / append | Errors poison metadata; observed_suffix refuses all reuse when poisoned | Failed or partial recovery cannot supply a reusable observation |
| record_stream / record_suffix_observation | Conflicting duplicate stream endpoints invalidate the regional observation | Abstract conflicting observation fallback |
| merge_suffix_observation | Absent inserts; equal entries preserve; unequal entries become None; existing None never becomes Some | RegionalMerge ExactMerge and DisabledAbsorbing |
| append | Merges observations even when groups are empty; leaves local block coordinates intact | SkipEmptyGroups fault, RebaseBlock fault |
| observed_suffix | Exact scope and baseline id/digest match; unavailable outer None distinct from observed empty inner None | Exact identity and missing-observation fallback |
| retained.rs: scan_cut | Retains selected/control/cohort/backing/seal/physical/plan checks and cursor construction before optional reuse | PreflightPreserved; native parser implementation remains an assumption |
| capture / validate | Both pass false; saved-boundary traversal remains independent | Generic and saved-validation cases |
| retained_closing.rs: capture | Only production opt-in is inside fresh recovery callback before frontier/layout processing | Audited F-only continuous admission assumption |

The producer's after.incarnation and after.stream are the committed cursor's
authenticated identity. The ordinary consumer constructs its endpoint from the
same incarnation/stream it supplied to that cursor. Both use exclusive after.entry,
after.block/generation/sequence and Commit txid, without aggregate-count inference.

Nonobject filtering returns from the individual Entry callback only; it does not
skip later Commit events. No borrowed cursor state, unsafe code, durable data
format, compatibility constructor or new backend interface was added.

Poisoning on partial scan is broader than regional optional invalidation, and is
existing recovery error behavior. The new accessor correctly gates on it.
Regional observation conflicts alone disable reuse without poisoning otherwise
valid nonobject facts. Both choices preserve the intended distinction.

The production call-path premise is unchanged: no writes/recovery transition
between producer and consumer during admitted F. capture_f_snapshot does not
independently enforce freshness and must not be generalized to old snapshots.
Source search found only the intended production caller, plus tests.

## Test-source review

Added assertions compare fast and ordinary capture for genesis, composite
regions, discharged selected baseline and fresh born stream. The new pending-tail
case has two committed object versions, an uncommitted third, and a data-only
stream; it compares cuts and verifies the second committed version remains the
inventory winner. The regional-rescan test verifies changed observation disables
reuse while updated nonobject root materialization still succeeds.

These tests were inspected, not run here. The direct changed-regional-observation
test does not append a third successful scan after conflict; permanent disable is
covered by the separate model and the simple occupied-entry branch review. The
new tests also do not directly assert observed_suffix after a partially failed
scan; existing poisoning behavior plus the accessor gate were reviewed. These
are coverage limitations, not observed implementation failures.

## Parent benchmark evidence

parent-benchmark.json contains exact distinct rows and SHA256 hashes for the
archived parent logs. Each comparison uses three trials and the median:

| Metric | Parent capture-profile before | Parent step16 after |
| --- | ---: | ---: |
| Cut capture | 41.309494 ms | 1.155371 ms |
| Final pause | 1156.110406 ms | 1117.768938 ms |
| Seal mapped reads | 272931 | 198672 |

The observed cut reduction is 40.154123 ms, final-pause reduction 38.341468 ms,
and read reduction 74259. This is consistent with eliminating duplicate suffix
replay, not evidence that the full roughly 400 ms F close was redundant.
It is a descriptive comparison of parent runs, not a new controlled benchmark
performed by this lane. The parent's message also cited an approximately 1166 ms
baseline; that figure is not the median of the archived capture-profile run, so
it is not substituted into this table. Full feature-matrix results remain with
the parent and are not claimed as passing by this review.

## Evidence boundary

The frozen 60-case suffix and 7-case merge runs are unchanged. They provide
bounded protocol evidence, not executable Rust verification. The native diff
review and parent timing logs extend the archive without conflating those roles.
No runtime edits, Cargo invocations or commits were made by this research lane.
