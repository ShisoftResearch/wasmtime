# Write-skew benchmark cold-writer lifecycle correction

The preserved `49f66` campaign stopped with 418 successful attempts and one
failed attempt: `cc--wound-wait-file-optane-write-skew-w16-r2/000001`.
The native driver exited 101 after 0.366 seconds, without a timeout or unfinished
workers. Its error was `cold writer restoration requires idle nonquarantined
cohort`. The original result, request, driver records, placement and raw streams
are retained in `evidence/campaign49-failure/`; the original campaign remains unchanged.

The initial worker startup barrier already completes file-backed setup before
transactions start. The later pair-leader oracle instead called
`read_pair_with_gate -> read_committed_u64s -> read_values -> new_transaction_state`,
which cold-opened another durable log. A pair rendezvous excludes its mate, while
the shared maintenance guard allows other pairs to retain publication leases.
Cold cohort restoration correctly refuses that overlap.

The two-file fix reuses the inactive worker's already-open transaction state.
Each oracle still begins a fresh ordinary transaction, reads both addresses,
and calls the same finish/cleanup path. Conflict and error handling, maintenance
gates, pair validation, restore operations and counters remain unchanged.
Quiescent baseline/final readers keep their cold-open behavior. Runtime cohort
admission, publication and GC algorithms are unchanged.

The deterministic causal regression preopens the observer and pauses a real
transaction on a disjoint pair while it holds a publication lease. It verifies
the precise cold-open refusal, then exercises the production oracle and restore
against `[0, 1]` and `[1, 1]`. It releases and joins the writer before reporting
oracle failure, checks inactive state and TLS, and proves lease cleanup by a
successful fresh cold open and lifecycle validation.

The same fixture body (SHA-256
`c620b6eeeea6744d8e14907252940423c3f4e7c299067e9e1a48820ec976fdf4`)
ran against the exact original production code and the reviewed fix. The
durations below are libtest execution times, excluding compilation; complete
Cargo wall times remain in the receipts:

| Check | Actual outcome |
| --- | --- |
| Original single-version wound-wait oracle | 1 test failed, exit 101, exact cold-restoration error, 0.02 s |
| Fixed single-version causal regression | 1 passed, exit 0, 0.02 s |
| Fixed single-version 16-worker schedule | 1 passed, exit 0, 0.12 s |
| Fixed MVCC causal regression | 1 passed, exit 0, 0.02 s |
| Fixed MVCC 16-worker schedule | 1 passed, exit 0, 0.15 s |

Each 16-worker case checks 64 logical commits, 32 schedules and restores, all
observed pair invariants, and every restored pair equal to `[1, 1]`. Exact test
names and full Cargo commands are in the JSON receipts. Native source hashes
were unchanged within every run. The expected red result and all raw streams
remain available; no failure was retried or waived.

The source base was `b943b087a7a0e5e5c16d4bb03efb93f0407fb235`.
The exact reviewed and restored green patch is SHA-256
`950925a2dc601e8fdffca98d7daeadcd5282f0b56c6e8b9952990c85b45eb18c`.
The temporary red production code was removed before handoff for the 14-policy
benchmark-module qualification. Its patch, source and binary identities are
preserved in `evidence/red-green/red-old.*`. No native edits or commits occur during that run.

The subsequent serialized qualification completed all 14 CC policy/visibility
profiles: **730 passed, zero failed, 14 ignored**, with every Cargo invocation
and the supervising operator exiting 0. Both new regressions passed in every
profile. These are all regular benchmark-module tests; this is not the full
unfiltered 12-profile library qualification. Source inventories were byte
identical before and after every profile (SHA-256
`0363fca0e36564681a639722530e6faf12e1ccfd645cbf2c7d2f48e9d6689f23`).

`evidence/red-green/cc14-report.json` and `cc14-summary.json` retain the final
report and checked hashes. `cc14-raw.tar.gz` retains every actual log, full
before/after native source inventory, final report, and the exact operator
source. The archive was unpacked and compared byte for byte before committing.
The report SHA-256 is
`3ee60bf808be06951822af0165276e6715004f6ff9a6b241dd87df5963d609fc`.
This correction makes no latency claim. The prior 3.5-3.7-second aggregate
blocking limitation, separate Native-DAX GC integration gap, and campaign
coverage gaps remain. Prior native12, build70 and PMem13 evidence belongs to the
old source and cannot qualify this modified benchmark source.

Scoped Git attributes retain evidence without text normalization. Raw stdout,
stderr and exact patch files are binary Git diffs; their original bytes,
including trailing blank lines and patch context spaces, remain unchanged.
The artifact manifest records their SHA-256 values.
