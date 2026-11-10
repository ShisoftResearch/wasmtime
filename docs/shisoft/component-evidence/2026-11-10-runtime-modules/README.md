# Runtime component verification

`report.json` records the successful final runtime matrix against the policy
sources committed in `058431a1e2`. `source-commit.json` verifies every recorded
input against that commit. Both full library suites and all 14 CC/visibility
profiles passed. The profile logs and dependency files are gzip-compressed;
report hashes refer to their uncompressed bytes.

`minimal-builds.json` records the final strict-2PL/gc-null builds with and without
MVCC and the transaction-disabled build. The baseline failure logs reproduce
preexisting policy defects. `correction-findings.json` explains the fixes;
`correction-supplement.json` records the focused follow-up checks before the
complete final matrix was rerun.

`checkout-preservation.json` confirms the original transaction checkout's tracked
changes and external wasm-tools sources remained unchanged. Dependency provenance
records local patches used by this research workspace. `Cargo.lock.used.gz` is
the exact unchanged lockfile. `artifact-hashes.json` hashes the saved artifacts.
