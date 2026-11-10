# Switchable logging and object finding

This is an executable, file-backed component experiment, not new Wasmtime runtime
flags. It implements actual before/after-image journals and real file recovery,
rather than just changing the encoding of one shared protocol. The production
Wasmtime runtime remains unchanged. Each logging policy now owns its execution
and recovery in a cfg-gated module.

Build with Cargo; the package has no third-party dependencies. The default
compiles Zero logging and indexed finding only. Select Undo without a table:

```sh
cargo run --manifest-path experiments/transaction-components/policy-store/Cargo.toml \
  --no-default-features --features logging-undo,object-table-scan \
  -- run /tmp/new-undo-store

cargo run --manifest-path experiments/transaction-components/policy-store/Cargo.toml \
  --no-default-features --features comparison \
  -- compare /tmp/new-policy-comparison --transactions 8 --lookups 100
```

See [policy modules and feature selection](../../../docs/shisoft/2026-11-10-component-policy-feature-modules.md)
for the complete inventory. Runtime switches can select only compiled policies;
`comparison` includes all policies and enables Off/On demonstrations. Specialized
builds reject unavailable choices before touching storage. Recovery rejects user
histories requiring excluded policies before any truncation or repair.

Use fresh store directories. `run` keeps the selected recipe for its whole workload
and accepts `--transactions N` (default 8). `demo` accepts `--logging zero|redo|undo` and
`--object-table on|off`. It changes the object-table mode Off/On repeatedly in the
same process, then runs transactions using each compiled logging mode and reopens
with scanning if that policy is compiled. `compare` runs the compiled-recipe matrix (all six in `comparison`) and emits CSV
for commit, lookup and abort phases. Unknown/inapplicable flags are rejected.

## Actual choices

| Choice | Durable behavior | Recovery |
| --- | --- | --- |
| Zero | Append new authoritative object versions, then accept their publication; no additional value-image journal | Ignore unaccepted appended data; keep accepted versions |
| Redo | Persist after-images in the journal, accept the transaction, then install new authoritative records | Replay accepted unfinished transactions |
| Undo | Persist before-images before overwriting current records; persist new records before accepting | Restore unaccepted overwritten records; keep accepted new values |

“Zero” means **zero additional before/after-image logging**, not zero commit
metadata, zero persistent bytes or an absence of a log file. It models the
current runtime's authoritative-version/publication style; this tool has a
different format and is not a byte-for-byte copy of its publication protocol.
The previous whole-object-versus-delta probe compares encodings; this experiment
adds genuinely different application/recovery orderings.

All choices use `home.v3` for authoritative data and one combined `journal.v3`
for transaction decisions, optional value images and retained E snapshots.
There is no separate GC journal. The framing and DONE records are specific to
this experiment; there is no backward reader or store migration.

| Object table | Finding an object | Switching |
| --- | --- | --- |
| On | RAM BTreeMap selects a physical descriptor, followed by a checked record read | Rebuild from accepted storage records |
| Off | Two streaming scans select/validate the highest accepted version, then read it; no retained per-object map/cache | Drop the RAM map |

Switching happens at quiescent boundaries and changes no persistent format.
Logging mode is recorded per transaction; a new process's default cannot
reinterpret an unfinished transaction. Mixed logging histories are supported.
The coordinator refreshes an enabled table before returning from each write.
An accepted write followed by an installation/index error requires reopening,
not an ordinary abort.

Off is constant auxiliary memory **for each lookup**, not zero RAM for the
system. Global accepted-transaction/cut sets, one transaction's write set and
recovery images still exist. Recovery and snapshot capture do not construct a
hidden global object-location map. The source is responsible for validating
accepted history; the finder checks conflicts at the selected highest version.

## Scope and measurement

The workload has two fixed-size records with two u64 fields each. One field is
treated by the harness as a balance and the other as a logical link, forming a
cycle. No allocation/deletion, variable layouts, arbitrary Wasm references or
actual Wasmtime persistent GC is implemented here. Stable IDs survive movement,
switching, abort and recovery in this domain.

Retained E is conservatively copied into the same journal before mutation. Its
cost is common setup and excluded from transaction measurements by resetting
counters. This is not the production collector's retained-cut implementation,
and undo integration must still preserve that collector's old graph sources.
There is no compaction or log retirement in the experiment.

The CSV reports framed File-write bytes, sync calls, File-read bytes, scanned
records, table entries and elapsed time. These are not device traffic or media
write-amplification measurements. Page cache and the small fixture dominate
timings; no throughput ranking is claimed. Index construction/refresh costs are
included in commit measurements and separated from steady-state lookup results.
The prototype rebuilds an enabled index after every write; it does not implement
an incremental index update fast path.

An ignored subprocess harness exits after every write/sync/truncation point.
Integration tests check every commit boundary for all six recipes, repeatedly
interrupt recovery, compare its result with an uninterrupted recovery of the
same crashed files, and verify later mixed-policy writes and table switches.
Engine tests also enumerate abort and E-capture boundaries and recovery steps.
`sync_data` and checksums are real, but process exits are not power-loss or
arbitrary torn-sector emulation. The finite TLA+ model separately checks the
ordering assumptions and deliberate omissions.

Reproduce the frozen probes, CLI matrix and TLA+ gate with:

```sh
python3 experiments/transaction-components/verify.py \
  --jar /path/to/tla2tools.jar --output-dir /tmp/new-policy-validation
```

See [engine details](engine-notes.md), [finder contract](finder-notes.md) and the
[comparison report](../../../docs/shisoft/2026-11-10-switchable-logging-object-finding.md).
