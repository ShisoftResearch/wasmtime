# Logging policies with indexed object finding

This is an executable, file-backed component experiment. Each logging policy owns
its execution and recovery in a separate module. The package has no third-party
dependencies and does not configure the Wasmtime runtime.

The default build compiles Zero logging and indexed finding. To select Undo or
compare all three logging policies, use fresh store directories:

```sh
cargo run --manifest-path experiments/transaction-components/policy-store/Cargo.toml \
  --no-default-features --features logging-undo,object-table-indexed \
  -- run /tmp/new-undo-store

cargo run --manifest-path experiments/transaction-components/policy-store/Cargo.toml \
  --no-default-features --features comparison \
  -- compare /tmp/new-policy-comparison --transactions 8 --lookups 100
```

`policies` lists the compiled logging modes and `object-table=indexed`. `run`
accepts `--logging zero|redo|undo` and `--transactions N` (default 8, maximum 100).
`demo` accepts `--logging`, performs five transfers, then exercises aborts and
transfers with each compiled logging mode before reopening. `inspect DIR` opens
an existing store and checks its linked values. `compare` accepts `--transactions`
and `--lookups`, and emits commit, lookup and abort CSV rows for every compiled
logging policy: three recipes and nine rows in a comparison build.

Indexed finding is the sole finder. There is no table selector, mode-switching
API, or `object-table-scan` feature. Both `--table off` and `--object-table off`
are rejected before accessing storage; the former `on` selections are rejected
too. Persistent storage offset pointers remain separate design work and are not
implemented by this package.

## Available features

| Component | Features | Default |
| --- | --- | --- |
| Logging | `logging-zero`, `logging-redo`, `logging-undo` | `logging-zero` |
| Finder | `object-table-indexed` (required) | Enabled |
| Auxiliary model probes | `probe-policies` plus one feature from each pair below | Disabled |
| Naming probe | `naming-monotonic`, `naming-qualified` | None |
| Resolver probe | `resolver-sparse`, `resolver-dense` | None |
| Encoding probe | `encoding-whole`, `encoding-delta` | None |
| Comparison | `comparison` enables all logging policies, indexed finding and all auxiliary probes | Disabled |

Specialized builds require exactly one logging policy. Multiple policies within
any component require `comparison`. Auxiliary features require `probe-policies`,
which in turn requires a naming, resolver and encoding choice. These probes do
not change the file-store format. Unavailable logging choices fail before
creating storage; recovery rejects histories requiring excluded logging policies
before truncation or repair.

## Durable behavior

| Logging | Writes | Recovery |
| --- | --- | --- |
| Zero | Append authoritative versions, then accept publication; no additional value-image journal | Ignore unaccepted appended data; keep accepted versions |
| Redo | Persist journal after-images, accept, then install authoritative records | Replay accepted unfinished transactions |
| Undo | Persist journal before-images before overwriting current records; persist new records before accepting | Restore unaccepted overwritten records; keep accepted values |

“Zero” means zero additional before/after-image logging. Commit metadata and
persistent writes remain. Its authoritative-version/publication style models a
runtime approach using a different experimental format.

All choices use `home.v3` for authoritative data and one combined `journal.v3`
for transaction decisions, optional value images and retained E snapshots.
There is no separate GC journal, backward reader, or store migration. Logging
mode is recorded per transaction, so caller defaults cannot reinterpret an
unfinished transaction. Mixed logging histories are supported when their modes
are compiled.

The finder owns a RAM `BTreeMap` from logical IDs to physical descriptors. It
builds and validates that map from accepted storage records, then checks each
lookup with a direct record read. Recovery, snapshot capture and index
construction retain their streaming scan primitives. They do not provide a live
scan lookup policy. The coordinator refreshes the index after every write;
accepted writes followed by installation/index errors require reopening.

## Scope and measurement

The fixture has two fixed-size records with two u64 fields each: a balance and a
logical link forming a cycle. It has no allocation/deletion, variable layouts,
arbitrary Wasm references or production persistent GC. Stable IDs survive
updates, abort and recovery within this domain.

Retained E is copied conservatively into the same journal before mutation. Its
setup cost is excluded from transaction measurements by resetting counters. This
is not the production collector's retained-cut implementation. There is no
compaction or log retirement.

CSV counters report framed File-write bytes, sync calls, File-read bytes, scanned
records, index entries and elapsed time. They do not measure device traffic or
media write amplification. The small fixture and page cache dominate timings;
no throughput ranking is claimed. Commit measurements include full index
rebuilds. Steady-state lookups perform direct reads without scanning.

Tests enumerate every commit write/sync/truncation boundary, repeatedly interrupt
recovery, compare against uninterrupted recovery of the same crashed files, and
check subsequent mixed-policy writes. Engine tests also enumerate abort and E
capture interruptions. Process exits test interruption ordering, not power loss
or arbitrary torn sectors.

## Current validation

Run from a directory outside the enclosing checkout, with an external
`CARGO_HOME` and `CARGO_TARGET_DIR`, to avoid inherited Cargo patch overrides:

```sh
cargo test --manifest-path /absolute/path/to/policy-store/Cargo.toml --offline --locked
cargo test --manifest-path /absolute/path/to/policy-store/Cargo.toml --offline --locked --features comparison
python3 /absolute/path/to/policy-store/feature_matrix.py --output-dir /tmp/new-policy-feature-matrix
```

Default Cargo tests pass 18 tests with two ignored subprocess helpers. Comparison
passes 39 tests across four harnesses (19 file-store, 9 encoding, 6 naming and 5
resolver), with the same two ignored helpers. Both helpers run as subprocesses
inside the crash tests.

`feature_matrix.py` uses isolated external Cargo homes and targets and denies
Rust warnings. Its 13 profiles cover default, comparison, three specialized
logging/indexed builds and eight auxiliary probe combinations. It checks source
exclusion, 10 invalid feature compositions, 9 unavailable-history cases, and 172
refusals in total, including removed selectors across all profiles. It also
validates the nine-row logging comparison and verifies that Cargo.lock is
unchanged.

`evidence/` and `feature-evidence/` are frozen historical results, including
retired scan recipes. They are not current option guides. The outer
`../verify.py` runner freezes and verifies the indexed CLI recipes, nine-row
comparison, feature matrix and all 32 existing TLA+ expected outcomes. Its abstract
model On/Off controls remain independent of the executable's available options.

See [engine details](engine-notes.md) and [finder contract](finder-notes.md).
