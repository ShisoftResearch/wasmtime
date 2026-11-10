# Component interface validation

These are checks of the component contract's Wasmtime binding and configuration
map. They do not establish the cost of flexibility, an alternative collector,
cross-engine implementation or full component-matrix qualification.

This directory records the original interface source window at code commit
`c112bd8742` and documentation commit `4dbc5266cc`. Its 70/98 map check must be
run against that historical HTML. The
[later qualification](../2026-11-09-single-version-gc/README.md) freezes its own
updated HTML and verifier for the now-supported non-MVCC interleaving recipes.

`validation.json` records the exact Cargo argument arrays and results. Each
successful run's output is preserved as a deterministic gzip log. Run those
commands from the repository root to reproduce them. The alternate-policy
profile test uses the feature closure already defined by
`scripts/transaction-cc-bench.py`; the short documented feature list is qualified
as a library build, not as a compilation of every library unit test.

The initial minimal-feature unit-test attempt is preserved separately. It found
the public enum/internal trait name collision fixed by using
`TransactionConcurrencyPolicy`; it also exposed existing test-only requirements
for cache, threads, pooling and related features. That failed attempt is not
counted as passing coverage.

The test checkout contained pre-existing uncommitted Kotlin/toolchain and
tmemory changes. They were not included in the component commits. The relevant
source/config hashes and a hash of their unchanged pre-existing patch identify
the observed inputs; this is not a claim that a pristine committed checkout was
used. The adapter itself changes no GC algorithm or durable protocol.

Run the map logic check from the repository root:

```console
node docs/shisoft/component-evidence/2026-11-09/verify-map.cjs
```

It checks all 168 selections against a separate compatibility predicate,
including file-backed/manual/no-new-cycle, build features and generated setup
recipes. A small DOM shim exercises the page's actual JavaScript. It is not
browser event automation or execution of every runtime configuration.

The standalone HTML was also rendered locally with headless Chrome at
1280 × 2800 and its full screenshot inspected. No remote scripts, fonts or
services are needed. The temporary screenshot's hash is recorded; the HTML is
the reusable visualization artifact.
