# Final review and evidence scope

Frozen qualification/benchmark source:
`0826713fe1b2d37b250676705f8c2a36342b7e1b`.
Runtime/test implementation: `de1d1b406ffa3c2e3bb6010f9d2817fac1b1f9cf`.
Control: `26223e7c3b3b9ab42319fefc8b5cc85b737d188f`.

Astra returned **GO for the final report, with no blocking fixes**. Independent
review checked the exact frozen receipts, raw benchmark output, paired arithmetic,
all 138 detailed cohort rows, and these totals:

- 10,645 passing invocations = 10,422 in twelve native profiles + 114 helper/view
  policy checks + 109 actual State protocol/identity checks. Zero failures;
  98 existing ignored invocations. These are repeated invocations, not unique
  test names or full language suites under every concurrency policy.
- 178 expected model outcomes = 76 exhaustive safe cases + 65 exact negative
  invariant violations + 37 reachability witnesses. These finite component
  obligations are not a composed proof of the Rust runtime, hardware memory
  ordering, all concurrency/GC schedules, or physical persistence.
- 324/324 final benchmark processes pass graph, value, alias, commit, collection
  and reopening oracles. The seven extra policy-State executions ran after
  timing finished, against already compiled and hashed executables.

All four control executable hashes match the first campaign. The fourteen
first-stage artifacts remain byte-identical to commit `9dee0dab1b`. Both model
gates precede their corresponding production changes. Earlier failed model
parser/semantic attempts are preserved and excluded from qualified outcomes.

Warm scalar duration reductions against previous offsets are 11.5–29.2% in
single-version mode and 7.3–10.8% with MVCC. Current object tables remain faster:
offsets take 1.432–1.631 times their single-version duration and 2.125–2.369
with MVCC. No all-path win or complete explanation of the remaining gap is
claimed. Full-payload cold certification is linear in block count, and the
campaign does not establish large-payload first-use scaling. Table MVCC can use
decoded history in RAM; offset reads use encoded physical bytes. These are
representation/runtime comparisons beyond address translation alone.

Measurements use one retained-graph collector and lock-based concurrency policy
on a shared host with local file-backed NVMe. They are not an all-components
performance matrix or Optane/PMEM results. Scalar batches include guest work,
transaction boundaries and polls. Recovery opens retain OS cache state. GC
figures are quiescent call totals, not transaction-pause distributions. Cohort
and trial ranges are observed spreads, not confidence intervals. Separate
campaigns do not isolate phase-2 versus phase-1 causal contributions.

The five changed Rust files pass targeted formatting. Diff whitespace checks
pass. The original Wasmtime GC algorithms, collector interfaces, durable record
format and guest ABI are unchanged; the obsolete offset-only cache restoration
helper/counter are removed, while table ownership machinery remains intact.

The evidence archive contains small receipts, commands, raw output/logs, source
inventories and report scripts for both campaigns. It also preserves the common
ignored driver Cargo.lock, whose hash matches the exact build input. Frozen TLC
sources/logs/receipts are tracked under `tests/transaction_gc_tla/offset_hoisted_view`
and `offset_post_only`. Native executables and synthetic storage images remain
outside the archive. Executable hashes/paths describe capture time; shared Cargo
cache paths may be overwritten later. Matched benchmark binaries are separately
retained in each campaign's build/bin directory.

The archive index and embedded manifest verify every archived small file.
`bundle.json` hashes all final report artifacts except itself. This isolated
branch preserves unrelated changes in the main transaction worktree. No upstream
pull request, issue, comment, or review was created.
