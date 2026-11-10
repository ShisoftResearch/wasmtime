# Offset collector qualification

`report.json` records the successful seven-profile gate and compile-contract
checks for implementation commit `938010b339`. `source-commit.json` binds every
recorded source input to that commit. Comparison builds have 26 passing tests
and one ignored entry point used by subprocess crash tests. Counts across
profiles repeat tests; they are not independent test totals.

Compressed command logs include the injected-failure/subprocess checkpoint
counts, both runnable examples and compiler diagnostics for the expected
refusals. Compressed normal-library dependency files prove policy source
exclusion. Hashes in `report.json` refer to uncompressed data;
`artifact-hashes.json` hashes the stored artifacts.

This evidence covers the file-backed GC/addressing harness. It does not establish
production Wasm stack-map rewriting, application field-update transactions or
integration of the separate Zero/Redo/Undo logging policies.
