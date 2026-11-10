# Policy-module qualification

Frozen combined run:

```text
/home/shisoft/.cache/wasmtime-component-policies/2026-11-10-feature-modules-sealed
```

`source-commit.json` verifies that every frozen source blob matches implementation
commit `69faf64c43`. `validation.json` and `freeze.json` bind the source closure, package manifest,
one-package lockfile, verifier, tool versions and commands. The source closure
includes every nested policy module. `feature-matrix.json` records Cargo profile
tests/builds, policy listings, module exclusion and refusal cases. Saved compiler
dependency files corroborate its `compiled_policy_sources` lists. Their hashes
are independent of the binary fingerprints.

| Check | Result |
| --- | --- |
| Full comparison Rust configuration | 40 passed, 2 ignored subprocess helpers |
| Cargo profiles | Default, comparison, six backend specializations and eight auxiliary compositions: all 16 passed |
| Source-module isolation | Selected files present and excluded files absent in all 16 dependency graphs |
| Invalid feature/CLI selections | All 28 expected refusals matched |
| Foreign/mixed histories | All 18 refused before persistent mutation, including partial tails |
| Matching history | Six specialized reopen checks passed with expected values |
| Comparison CLI | Six fixed recipes, six demos and 18 comparison rows passed |
| Integrated crash fixture | 74 commit exits and 124 recovery exits |
| Finite model gate | All 32 expected outcomes matched |

The Cargo profiles repeat shared tests; their counts are not additional unique
test cases. Original 20 resolver/naming/encoding cases remain in the comparison
configuration. New backend cases exercise feature refusal and bootstrap without
Zero. The package's disabled modules are excluded with cfg gates, rather than
left as runtime branches inside one monolithic implementation.

The matrix runs from outside the enclosing research checkout with an isolated
Cargo home and per-profile target directories. It uses offline/locked builds
and verifies that the package lockfile stays unchanged. It does not read the
parent checkout's Wasmtime patch overrides.

Matrix command logs are grouped in `matrix-command-logs.tar.gz`; other command
logs and dependency/TLC logs are individually compressed. These logs and CSV outputs preserve
their original bytes. `artifact-hashes.json` covers saved artifacts; individual
ledgers hash decompressed log/depfile bytes. The binaries and full frozen input
tree remain in the external run directory. Paths refer to that frozen tree.

The earlier `2026-11-10-feature-modules-final` run caught a raw-rustc verifier
allowlist omission for `cfg(test)`; Cargo builds were already green. The driver
was fixed. `2026-11-10-feature-modules-qualified` was a passing intermediate
window before removing an extra journal-validation scan. This sealed run is the
authoritative final source window. Older evidence directories remain historical.

No Wasmtime production algorithm or native WasmGC changed. This is a standalone
filesystem experiment, not hardware power-loss or performance qualification.
