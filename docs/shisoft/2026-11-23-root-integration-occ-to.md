# Root integration rows under optimistic validation and timestamp ordering (2026-11-23)

Item 8 of the pre-freeze queue: run the root crate's integration tests
(every `tests/transaction_*.rs`, Kotlin included) under
`transaction-cc-optimistic-validation` and `transaction-cc-timestamp-ordering`,
not only under the default lock-based policy. Branch
`test/root-integration-occ-to-2026-11-23` at base `d2ee2d42fa`. Commits:
`75b5d332f6` (build plumbing and the row script), `1961fe2354` (one test
states its policy assumption), and this note with the manual updates.

## Why the rows could not be built

The root `[dev-dependencies.wasmtime]` named wasmtime's `default`, and that
list contains `transaction-cc-lockbased`. Every root test build therefore had
the lock-based policy. Adding another policy with `--no-default-features`
did not help: the build script rejected the pair ("select exactly one
transaction concurrency-control feature (enabled: transaction-cc-lockbased,
transaction-cc-optimistic-validation)"). This was confirmed on base.

**Fix (build plumbing).** The dev-dependency now lists wasmtime's default
features one by one, without the policy. The root `default` still selects
lock-based through its own `transaction-cc-lockbased` passthrough. For the
default test build, `cargo tree -e normal,dev,features -i wasmtime` gives
the same wasmtime features as before, except the feature named `default`
(40 against 41). That feature gates nothing but a rustdoc lint (`lib.rs`).
Dev-dependency features apply only to test builds, so the CLI binary and
the harness are unchanged.

`scripts/transaction-root-integration-rows.py --cc <policy> [--rows ...]
[--run --output-dir DIR]` prints or runs the rows. For a policy other than
lock-based it passes `--no-default-features` and the root default features
without the policy, both read from `Cargo.toml`. It exits with an error if the
dev-dependency list stops matching wasmtime's default (a missing feature, or
`default` or any policy listed). The lock-based commands are the same ones
the earlier rounds ran.

## Rows

The five lock-based feature sets of the earlier Selene rounds, each with the
policy swapped: Zero (table, single-version), Undo (table, single-version),
offset + MVCC (Zero), offset + Redo + MVCC, moving GC + Undo (offset,
single-version). These cover both visibilities, all three logging schemes and
all three addressing modes, though not every combination. One row was added
for every policy, `mvcc` (table + MVCC, Zero). The five sets have no MVCC row
on the object table, and MVCC with optimistic validation is the combination
the overview names (M00 0.2). Other combinations, such as single-version Redo
or table Undo + MVCC, are covered by the library suites and the
`crates/wasmtime/tests` matrix under all seven policies. They are not root rows.

## The one failure, and its cause

Before the test fix, Genoa rows (Gradle available, 0 skips) under both
policies failed one test in every single-version row: Zero and Undo on the
object table, and moving GC + Undo on offsets. The TO moving row was stopped
early to keep Genoa under its disk cap; Selene ran it. The test was
`rust_lane_workers_allocate_from_separate_chunks`, "lane N conflicted 1
times while bumping its own chunk". The conflict was "transaction read
conflict: optimistic read version changed" (timestamp ordering: "timestamp
ordering read version changed"). The three MVCC rows passed. No other test
failed.

A diagnostic build (scratch only) logged every version bump, every recorded
read and write version and every validation failure. It showed this sequence:

1. Worker A's claim reads the shared cursor (version v), then worker B's
   claim commits: cursor version v+1, and B's chunk header and first node
   get their first versions.
2. A, which read the old cursor, writes the same header and node in its
   staged write set. At commit it fails validation on the cursor
   (recorded v, now v+1).
3. A's abort bumps the versions of every granule it wrote
   (`TransactionState::abort`, `bump_active_versioned_write_granules`). This
   includes B's header and node, and the cursor. Under these two policies
   (`VALIDATES_READ_VERSIONS`), tmemory granules take their version from the
   shared counter, so the bump is visible to B.
4. B's next push, which read its own header at the old version, fails
   validation once and retries. A retries its claim and takes the next
   chunk.

In one logged run there were 14 aborts and 24 version bumps of a chunk
granule that another worker had claimed. Every one of those bumps came
straight after a validation failure on the same thread, so all were aborts.
No committed transaction wrote another worker's chunk. The aborted
claim's hint rolls back (it is a tglobal), and the test's final checks (distinct
final chunks, lane lengths and sums before and after recovery) pass. This is
category (a): the test's single-version assertion (zero conflicts on a push
into a worker's own chunk) assumed that claims serialize on the cursor. That
holds only when reads exclude a committer. Under MVCC the test already allowed
the same doomed-claim interference ("granule is owned by another
transaction").

**Fix (test).** The test reads the build fact from
`TransactionBuildComponents::compiled()` (`compiled_cc_reads_exclude_committer`).
For optimistic validation and timestamp ordering it accepts only "read version
changed" on such a push. The lock-based assertion (exactly zero), the MVCC one,
the global bound (fewer than 1 in 20 pushes), the distinct final chunks and
the length/sum checks are unchanged. No feature gate was added. On Genoa, 5
runs each of {OCC, TO} × {Zero, moving + Undo} pass, with 0–2 such conflicts
per lane.

**Observation (runtime, not changed).** In the shared runtime an abort bumps
its write set's versions under every policy. Under lock-based, tmemory
granules keep the backend's local version, so the bump of a tmemory granule
is filtered out (`bump_versioned_granules`). Under optimistic validation and
timestamp ordering every granule bumps the shared counter. An aborted
transaction then fails any concurrent reader of what it wrote, although
nothing it wrote was published (Zero stages writes). It also bumps the cursor,
which fails the other in-flight claimers: claim conflicts cascade. These
conflicts are spurious. Serializability is not affected, but throughput under
contention is. Skipping the bump on abort for staged (Zero) granules
would remove them. That change is on the abort path that Zero shares, so it
would need the machine-code comparison and an A/B. It is left for a decision.

## Results (Selene, toolchain 1.100.0, Kotlin with Gradle required)

Tree `1961fe2354`, `scripts/transaction-root-integration-rows.py` per policy,
`PATH=$HOME/.cache/twasm-bin:$PATH TRANSACTION_KOTLIN_REQUIRE_GRADLE=1`.
Passed / failed / ignored; 18 test binaries and 0 skips in every row:

| Row | lock-based | optimistic validation | timestamp ordering |
| --- | --- | --- | --- |
| Zero (table, single-version) | 101 / 0 / 6 | 101 / 0 / 6 | 101 / 0 / 6 |
| Undo (table, single-version) | 101 / 0 / 6 | 101 / 0 / 6 | 101 / 0 / 6 |
| table + MVCC (Zero, new row) | 101 / 0 / 6 | 101 / 0 / 6 | 101 / 0 / 6 |
| offset + MVCC | 115 / 0 / 7 | 115 / 0 / 7 | 115 / 0 / 7 |
| offset + Redo + MVCC | 115 / 0 / 7 | 115 / 0 / 7 | 115 / 0 / 7 |
| moving GC + Undo | 112 / 0 / 7 | 112 / 0 / 7 | 112 / 0 / 7 |

The lock-based counts of the five earlier rows equal the previous rounds'
101/101/115/115/112, so the dev-dependency change leaves the default test
build's tests as they were. Every row runs the same tests under each policy:
no test is skipped or ignored by policy. `gradle --stop` ran at the end and
no Gradle daemon was left.

## Bar

- Runtime code: none changed (`Cargo.toml` dev-dependency, one root test,
  one script, docs). No machine-code comparison is needed: dev-dependency
  features do not reach the CLI or harness builds.
- Gate count (`grep -rcE 'feature *= *"transaction-' crates --include='*.rs'`):
  1279 before and after.
- rustfmt (stdin, base vs candidate) on `tests/transaction_rust_toolset.rs`:
  the same single pre-existing hunk (`abort_inside`, unrelated), no new
  drift.

## Evidence

Selene `/mnt/nvme-scratch/shisoft/root-occ-to/evidence` (README, `COMMIT`,
`scripts/ro-selene.sh`, `final.out`, `final-<policy>/` logs and
`report.json`). Genoa `~/.cache/wasmtime-root-occ-to-20261123/evidence`
(README, `chk/` with the base reproduction of the build error,
`feat-base.txt`/`feat-cand.txt`, the pre-fix rows `rows-occ`/`rows-to`, the
diagnostic logs `diag-occ.log`, `diag2-occ.log`, `diag3-to.log`,
`diag-mvcc-*`, `lane-repeat/`).
