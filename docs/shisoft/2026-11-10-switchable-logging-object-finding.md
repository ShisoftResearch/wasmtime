# Zero-extra-log, redo, undo and optional object tables

Implemented in the isolated `explore/logging-addressing-2026-11-09` worktree,
building on `d60fc6b9c4`. This is a runnable file-backed research backend with
switchable choices, crash recovery, counters and a CLI. It is not yet a set of
Wasmtime runtime configuration options. No production runtime, native WasmGC,
durable Wasmtime format or main-checkout pending source was changed.

## What “zero logging” means here

The existing Wasmtime path writes a new authoritative object version and
publication/commit metadata, without a separate before/after-image value journal.
Earlier exploration described those self-contained images as redo-style
encoding. For this comparison we call that **zero additional value logging**.
It does not mean no log metadata, no recovery evidence or no persistent writes.

The three implementations differ in ordering and recovery, not just enum names:

| Mode | Before accepting | After accepting | Recovery |
| --- | --- | --- | --- |
| Zero | Append/sync new authoritative versions | Complete metadata publication | Ignore unaccepted versions; retain accepted versions |
| Redo | Append/sync complete AFTER images | Install/sync their new authoritative versions | Replay an accepted unfinished transaction |
| Undo | Append/sync BEFORE images, then overwrite/sync current homes | Complete metadata publication | Restore unaccepted overwrites from before-images |

The [engine](../../experiments/transaction-components/policy-store/engine.rs)
uses real File writes, checksummed frames and `sync_data`. Zero and Redo append
new data frames; Undo overwrites existing current frames. The latter can imply
random data writes, unlike sequential append; this small adjacent-record fixture
does not measure device-level locality costs.

All modes use one combined transaction/E journal, plus the authoritative data
file. An uncertain decision is resolved on reopen; an accepted transaction is
never converted into an abort. Modes are recorded per transaction, so histories
can mix Zero/Redo/Undo and reopen under a different caller default. Complete
corrupt frames or missing committed authoritative data fail closed. Only an
incomplete trailing journal frame is truncated as a partial append.

## Turning the object table off and back on

The [finder](../../experiments/transaction-components/policy-store/finder.rs)
implements two actual paths:

- **On:** retain a RAM map from logical object ID to a checked record descriptor.
- **Off:** retain no per-object map/cache/inventory; scan storage for the maximum
  accepted version, scan again to validate/select that version, then read it.

Both paths return the same current logical objects. Physical offsets never
become application identities. Enabling builds a new map before publishing it;
disabling drops the map. Switching requires quiescence and no durable-format
rewrite. The coordinator refreshes an enabled index after writes before opening
application admission. Refresh failure after an accepted write requires reopen.

```rust
store.set_table(TableMode::Off)?; // Drop the resident object index.
store.set_table(TableMode::On)?;  // Reconstruct from accepted storage.
store.set_logging(LogMode::Undo)?; // Next transaction uses this protocol.
```

These methods belong to the research harness, not `wasmtime::Store`. In Off mode,
the backend also avoids building a hidden object-location map during recovery or
E capture. Per-transaction target/image vectors and global accepted-transaction
and snapshot-ID sets remain. No claim of zero total RAM follows.

The finder validates equal-version conflicts at the selected highest version.
Validation of the rest of accepted history is the source's responsibility, not
an extra replay of every obsolete version on each lookup. Off uses constant
auxiliary lookup storage and at most two complete scans for a present object;
missing objects need one. There is no new persistent directory or eviction cache.

## Reproduce and select

From the exploration worktree:

```sh
rustc --edition=2024 -O -D warnings \
  experiments/transaction-components/policy-store/main.rs -o /tmp/policy-store

/tmp/policy-store run /tmp/new-undo-example --logging undo --object-table off
/tmp/policy-store run /tmp/new-redo-example --logging redo --object-table on
/tmp/policy-store run /tmp/new-zero-example --logging zero --object-table off

/tmp/policy-store compare /tmp/new-comparison --transactions 8 --lookups 100
```

Use fresh output directories. `run` keeps its chosen logging/table combination
for the entire workload and verifies reopen with the same choice. `demo` toggles Off/On repeatedly inside one
process, checks aliases/values, executes aborts and mixed logging transactions,
then reopens with the object table Off. `compare` emits all six recipes, with
commit, lookup and abort phases separated. Invalid/inapplicable flags fail.

The [full verification runner](../../experiments/transaction-components/verify.py)
freezes source/tool inputs, runs the standalone tests and CLI recipes, and checks
the TLA+ models. Its [evidence ledger](../../experiments/transaction-components/policy-store/evidence/validation.json)
contains commands, hashes, CSV rows and per-interruption recovery samples.

## Comparison in the fixed two-object workload

Each object has two u64 fields. One field is a balance, the other a logical link;
the links form a cycle. Data/journal frames are 80 bytes. Initialization and a
conservative copied E snapshot are common setup, excluded from the transaction
counters. This experiment is not a benchmark of the actual Wasmtime format.
Common copying deliberately isolates transaction-policy costs, but an optimized
Zero implementation can preserve E without those copies. This comparison does
not establish the production E-preservation cost of Undo relative to Zero.

For one successful two-object transaction, both table modes produce:

| Mode | Authoritative data bytes written | Extra value-journal bytes | Metadata-journal bytes | Total File-write bytes | Sync calls |
| --- | ---: | ---: | ---: | ---: | ---: |
| Zero | 160 | 0 | 400 | 560 | 4 |
| Redo | 160 | 160 | 400 | 720 | 4 |
| Undo | 160 | 160 | 400 | 720 | 4 |

The sync counts reflect this experiment's conservative BEGIN/target/COMMIT/DONE
protocol, not the production runtime's batched fences. Undo and Redo write the
same image volume here, but store different information and recover differently.
Aborting Undo must also restore the home values; the CSV records those additional
writes separately. Equal successful-write bytes do not imply equal performance.

After eight successful updates, 100 checked lookups produce:

| Mode | Table On: File-read bytes | Table Off: File-read bytes | Off: home records scanned | Resident index entries On / Off |
| --- | ---: | ---: | ---: | ---: |
| Zero | 8,000 | 296,000 | 3,600 | 2 / 0 |
| Redo | 8,000 | 296,000 | 3,600 | 2 / 0 |
| Undo | 8,000 | 40,000 | 400 | 2 / 0 |

Zero/Redo have accumulated 18 home records; Undo still has two current home
records. This accounts for the different scan volumes. The journal still grows
in every mode, and this backend performs no compaction. Its retained size is not
a result about eventual storage reclamation.

These are bytes returned by File reads/writes, not SSD/PMEM traffic. Page cache,
small data and debug/release choices affect timings. No throughput or endurance
ranking is claimed. On's construction/refresh reads are included in commit-phase
rows; they are not hidden in the steady-state lookup comparison. The prototype
rebuilds the enabled index after each write rather than updating it incrementally.

One explicit aborted two-object transaction writes:

| Mode | Authoritative data bytes | Extra value-journal bytes | Metadata bytes | Sync calls |
| --- | ---: | ---: | ---: | ---: |
| Zero | 160 | 0 | 320 | 3 |
| Redo | 0 | 160 | 320 | 2 |
| Undo | 320 | 160 | 320 | 4 |

Undo writes new homes and restores the before-images; Redo never installs an
unaccepted image. Zero's unaccepted appended versions are ignored. This shows
why the abort ratio matters in addition to successful-transaction byte counts.

## Recovery, E and verification

Undo's in-place writes would destroy E if its sources were not protected. The
experiment conservatively copies E rows into the same main journal and seals
the snapshot before mutation. Tests confirm E survives mixed policies, aborts,
process exits, repeated recovery and index toggles. Capture is itself tested
at every write/sync boundary. This full-copy method is explicitly more costly
than the production retained-cut design; it is not a zero-copy GC implementation.

The integrated six-recipe crash matrix exits at every commit write/sync boundary:
74 commit exits and 124 further recovery exits in the qualified fixture. An
uninterrupted recovery of the same crashed files supplies the expected selected
outcome; repeated interruption must yield exactly that outcome, never a partial
two-object update. Later writes using all policies and both finder modes must
still work. Engine tests separately cover abort/capture/recovery boundaries,
partial journal tails, missing committed data, a torn unaccepted Undo home, and
quarantine. Their exits are not included in the 74/124 integrated counts.

The [SwitchablePolicies model](../../experiments/transaction-components/models/SwitchablePolicies.tla)
checks all six initial recipes and subsequent index toggles. Fault controls
demonstrate early acceptance, missing undo protection, skipped redo replay,
clobbered E and stale enabled indices. Positive witnesses require actual replay
or rollback before recovered admission. The combined gate has 32 expected
outcomes; injected faults/witnesses are distinguished from safety successes.

Final qualification: 20 prior probe tests and 16 file-backed tests pass, with
two ignored subprocess entry points. All six fixed-recipe CLI runs, six switching
demos, the 18-row comparison and all 32 expected model outcomes match.

The models assume atomic durable records/decisions and one writer. File tests
exercise process termination and explicit sync ordering, not hardware power loss,
arbitrary sector tearing or multiple concurrent writers. No OS file-lock protocol
or actual Wasmtime GC/CC integration is supplied by this backend.

## Production integration still required

The experiment establishes a useful switchable design in its supported domain.
It does not make the existing Wasmtime object table optional merely by adding
a flag. Its slots currently also carry runtime type, volatile-object, reference-
handle and collector bookkeeping.

To integrate the options safely:

1. Separate current/retained record finding from live-handle registration and
   transaction-local staging. Give current and E readers an Indexed/Scan source
   choice; Off must not secretly rebuild the retained inventory as another index.
2. Preserve layout/version/source validation, alias registration and visibility
   selection through that port. Volatile objects still need their storage and
   reclamation lifetime; removing an index does not remove those responsibilities.
3. Extend the durable publication/recovery protocol with explicit before/after
   image roles and ordering, without replacing CC certification or root atomicity.
4. Teach retained-source protection and GC replacement/retirement to account for
   Undo before-images and Redo recovery images. A reclaimed log must not contain
   the only required old E value or accepted-but-uninstalled Redo value.
5. Qualify each production composition with the existing Wasm/Kotlin identity,
   permission, MVCC, crash/recovery and GC suites before exposing runtime flags.

Keep current Zero-style publication and the object table as the production
baseline while doing that integration. The experiment can select Off/On and
Zero/Redo/Undo now; production support is a separate, substantive step.
