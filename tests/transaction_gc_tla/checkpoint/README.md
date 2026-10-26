# Checkpoint publication, dependency retirement, and committed replay cuts

Checked on 2026-10-23 in the `persistent-gc` worktree, base commit
`e8a314a2cb44f6582ba18d23c35209e8567816fa`. These are finite protocol models
for the revised October 21 transactional GC design, checked before runtime
implementation began. The models are independent of sibling models and runtime
tests; they import only standard TLA+ modules.

All 11 entries in `checks.json` matched their expectations: four complete
successful searches, including two temporal checks, and seven intentional
invariant counterexamples. These results are bounded model checking, not a
proof of Rust, its storage backend, or composition with the other GC protocols.

## Model boundaries and assumptions

`Checkpoint.tla` has three immutable checkpoint generations, ten page identities,
one log-derived source, two populated identity ranges, and one explicitly empty
range. Each root points to one index; the index points to mark pages; a mark page
may point to a source. Closure is expanded through exactly three edges, sufficient
for this fixed graph. A larger/deeper graph requires changing that definition.

Generation 1 changes `A` and its index/root while sharing `b` and its source with
generation 0. Generation 2 materializes `B` into `b2` while sharing `a1` with
generation 1. Immutable page contents and their dependency edges are constants;
this assumes the implementation assigns immutable identities and computes those
contents correctly. The model checks publication and retention ordering, not the
marking algorithm. Sources include required source information abstractly; source
decoding is not implemented by these models.

`Stage` and `Flush` are separate events and may occur in any page order. Only a
durable complete closure allows `Publish`. A manifest commit and removal of an
old manifest are individually atomic durable decisions. All retained manifests
protect their transitive dependencies. `Trim` considers nodes referenced by
retired manifests and removes only those outside the surviving closure. This
checks reclamation of shared pages/sources, not an efficient retention index or
segment packing. Sources can finally be trimmed after generation 2 materializes
their information and the old manifests are retired.

Crash drops staged RAM writes and preserves durable pages and manifest decisions.
Recovery selects the highest committed retained manifest, validates dependencies,
and returns an error for missing committed data. It does not silently fall back to
an older checkpoint. `E` is empty only when its root/index coverage is readable;
missing paths or mark/source pages yield `{"unknown"}`, never `{}`. Negative
controls deliberately violate those rules. Device corruption, torn record
validation, uncertain commit resolution, incarnations, and identifier reuse are
outside this model; atomic validated durable records are assumptions.

`CommittedCuts.tla` separately models checkpoint plus tail reconstruction:

- Safety uses two streams, positions 1 and 2 per stream, and at most three
  appended transactions total. Each transaction owns a log record, source image,
  and layout. Append order within a stream is physical order; commits can occur
  out of order. These are whole committed transaction boundaries, not byte
  offsets or commit counts. Transactions belong to one stream, with no additional
  cross-stream causal dependencies. Those would need a dependency-closed vector
  cut or an explicit global commit-order adapter in an implementation.
- `Consume` requires the whole committed transaction and all source components.
  `Freeze` captures a fixed snapshot at a vector cut. Every position at or below
  a safe cut must already be committed and consumed. A provisional hole blocks
  that stream's frontier; it cannot be jumped over because its later commit
  would be skipped by tail replay. Aborts are omitted: an implementation must
  explicitly resolve them before treating their positions as closed boundaries.
- `Persist` makes a candidate page durable; `Publish` atomically commits the
  candidate information and vector frontier. Unpublished candidates are not
  recovery authorities, even if their pages reached storage. Their unreachable
  orphan bytes are omitted when a crash clears the candidate bookkeeping.
- Sources may be trimmed only after their transaction's information is in the
  published materialization and covered by its frontier. Recovery reconstructs
  published `info` plus complete committed tail transactions above the vector
  cut; `committed` is an oracle retained for checking, never recovery input data
  that can replace missing source contents. Transaction identities stand for
  independent metadata facts, so reconstruction uses set union and is idempotent.
  Conflicting updates, ordered after-images, tracing, MVCC, and root barriers are
  outside this abstraction.

Safety explores arbitrary repeated crash/recover/resume interleavings; no fairness
is assumed. There are no search depth cutoffs, state constraints, symmetry
declarations, or simulation runs. Bounds are part of each finite protocol.
Terminal stuttering is intentional, so deadlock checking is disabled in configs.

Liveness uses `AllowCrashes = FALSE` from initialization, eventual enabled I/O
and maintenance via weak fairness of each concrete action, and no symmetry
reduction. It does not claim recovery progress under infinitely recurring crashes
or prove the eventual-no-crash suffix of every reachable recovery state.
`Live.cfg` eventually publishes generation 2, drops older manifests, and removes
all obsolete dependencies. `CutsLive.cfg` uses two streams with one transaction
each and eventually covers all committed information and trims its old sources.
Safety's larger cut configuration covers within-stream provisional holes.

## Checked properties

Both safe configurations check `TypeOK`. The checkpoint checks are:

- `CheckpointDependenciesDurable`: every retained manifest's entire closure is
  durable, including shared pages and their source dependencies.
- `SourceInfoReconstructible`: every covered range of every retained manifest is
  readable, including required log-derived source information.
- `NoUnsafeTrim`: missing nodes from a retired manifest's closure are not still
  needed by a surviving manifest.
- `RecoverySelectsLatest` and `RecoveryExact`: recovered authority is the latest
  committed manifest and all ranges reconstruct exactly, without an error.
- `MissingPagesNotEmpty`: unreadable ranges return unknown rather than empty.

The committed-cut checks are:

- `CommittedBoundaries`: the published cut crosses only committed transactions.
- `MaterializedCoveredFrontier`: published facts exactly cover the vector cut.
- `NoSkippedLateCommit`: a committed fact below the cut is in the checkpoint.
- `SourceInfoReconstructible`: committed facts not in the published checkpoint
  retain every required log/image/layout source.
- `NoUnsafeTrim`: a missing source component implies published, covered
  replacement information.
- `RecoveryExact`: checkpoint plus retained committed tail equals the full
  committed-fact oracle, without an error.

The temporal properties are `EventuallyConsolidated` and `EventuallyDrained`.

## Actual TLC results

TLC 2.19, revision `5a47802`; `/usr/bin/java`, OpenJDK 25.0.4.1;
Linux amd64. Each JVM had `-Xmx1g -XX:+UseParallelGC`, two TLC workers,
fingerprint polynomial 0 and seed 1. Runs were sequential. Raw logs, metadirs,
and machine-readable local results are under `/tmp/checkpoint-suite-2dz1_ij7/`.
No TLC state/log artifacts are stored in the repository.

| Config | Module | Result | Generated | Distinct | Queued at stop |
| --- | --- | --- | ---: | ---: | ---: |
| `Safe.cfg` | Checkpoint | pass | 2,233 | 853 | 0 |
| `Live.cfg` | Checkpoint | pass, temporal checked | 1,380 | 411 | 0 |
| `BadPublish.cfg` | Checkpoint | `RecoveryExact` | 169 | 90 | 43 |
| `BadSharedPage.cfg` | Checkpoint | `RecoveryExact` | 505 | 221 | 99 |
| `BadSharedSource.cfg` | Checkpoint | `RecoveryExact` | 640 | 261 | 116 |
| `BadEmpty.cfg` | Checkpoint | `MissingPagesNotEmpty` | 451 | 201 | 91 |
| `CutsSafe.cfg` | CommittedCuts | pass | 21,372 | 7,472 | 0 |
| `CutsLive.cfg` | CommittedCuts | pass, temporal checked | 496 | 194 | 0 |
| `BadRawCut.cfg` | CommittedCuts | `RecoveryExact` | 2,215 | 913 | 411 |
| `BadVolatileTrim.cfg` | CommittedCuts | `RecoveryExact` | 125 | 81 | 39 |
| `BadUnpublishedTrim.cfg` | CommittedCuts | `RecoveryExact` | 184 | 103 | 38 |

Each invocation took 0.56–0.81 seconds including JVM startup in the recorded
suite. Successful checkpoint safety/liveness graph depths were 26/24; cut
safety/liveness depths were 24/16. Both temporal logs explicitly report complete
state-space temporal checking. Safe searches exhausted their queues; negative
runs stopped at their first invariant violation with exit code 12. Negative
counts can vary with worker scheduling; they are explored prefixes, not complete
state-space sizes. These were named invariant violations, not parse failures,
evaluation exceptions, or deadlock reports.

The parent's `/tmp/transaction-gc-tlc-gate/report.json` also matched all 11 entries
for this suite. Its recorded SHA-256 hashes were verified against the current
models and configs. No model/config changes followed that runner; only this
README was added. The models and configs are frozen for the runtime gate.

## Counterexamples and resulting protocol requirements

These are injected protocol faults and demonstrate sensitivity of the checks;
they do not establish a bug in the current Rust implementation.

1. **Premature publication, six-state trace:** stage/flush only `r1`, publish
   generation 1 without `i1` or `a1`, crash, recover. Recovery selects 1, returns
   unknown ranges and an error, violating `RecoveryExact`. The safe guard
   requires the complete dependency closure before manifest publication.
2. **Shared-page deletion, twelve-state trace:** stage/flush the three changed
   generation-1 pages, publish 1, drop manifest 0, delete shared `b`, crash,
   recover. `A` reconstructs, but `B` is unknown. Retiring manifest 0 does not
   grant ownership of its shared dependencies.
3. **Shared-source deletion, twelve-state trace:** the same sequence deletes
   `source` instead. The shared `b` page still exists, but cannot reconstruct
   `B`. Dependency retention must include transitive source records. Generation
   2's materialized `b2` permits later source retirement in the safe model.
4. **Missing interpreted as empty, twelve-state trace:** delete shared `b` and
   recover using the faulty lookup. Both missing `B` and explicitly empty `E`
   return `{}`, violating `MissingPagesNotEmpty`. Unknown/error must remain
   distinct from covered-empty even when recovery rejects the manifest.
5. **Late commit skipped, eight-state trace:** append `A:1` provisionally,
   freeze/persist/publish raw cut `[A:1,B:0]` with empty information, commit
   `A:1`, crash, recover. Its log/image/layout are all still durable, yet tail
   replay excludes it because its append position is below the cut. A checkpoint
   must stop before unresolved commit holes or name commit-order positions with
   an equivalent no-late-skip guarantee.
6. **Volatile consumption mistaken for materialization, seven-state trace:**
   append/commit/consume `A:1`, trim its log component with cut still zero,
   crash, recover. The lost RAM fact cannot be reconstructed. Consuming a source
   does not authorize its retirement.
7. **Durable candidate mistaken for published coverage, nine-state trace:**
   append/commit/consume `A:1`, freeze and persist its candidate, trim the log
   before `Publish`, crash, recover from the old zero frontier. The candidate
   is not authoritative and the replay source is missing. Materialization and
   its covered frontier must be published before source retirement.

The safe configurations include all corresponding retention/publication guards.
Initial model-development checks also caught a TLA+ precedence error and a TLC
mixed string/set type error; those modeling errors were corrected before the
recorded suite and are not counted as negative-control successes.

## Reproduction

Run from this directory. Every row above names the complete config/module pair;
replace the two final arguments to check another row. For example:

```sh
run_dir=$(mktemp -d /tmp/checkpoint-tlc.XXXXXX)
/usr/bin/java -Xmx1g -XX:+UseParallelGC \
  -cp /home/shisoft/.local/lib/tla2tools.jar tlc2.TLC \
  -workers 2 -fp 0 -seed 1 -metadir "$run_dir/states" \
  -config Safe.cfg Checkpoint.tla > "$run_dir/tlc.log" 2>&1
cat "$run_dir/tlc.log"
```

To run every listed check independently, using only Python's standard library:

```sh
python3 - <<'PY'
import json, pathlib, re, subprocess, tempfile
root = pathlib.Path(tempfile.mkdtemp(prefix='checkpoint-all-', dir='/tmp'))
for check in json.loads(pathlib.Path('checks.json').read_text()):
    out = root / check['name']
    out.mkdir()
    command = ['/usr/bin/java', '-Xmx1g', '-XX:+UseParallelGC', '-cp',
               '/home/shisoft/.local/lib/tla2tools.jar', 'tlc2.TLC',
               '-workers', '2', '-fp', '0', '-seed', '1',
               '-metadir', str(out / 'states'), '-config', check['config'],
               check['module']]
    with (out / 'tlc.log').open('w') as log:
        result = subprocess.run(command, stdout=log,
                                stderr=subprocess.STDOUT, timeout=180)
    text = (out / 'tlc.log').read_text()
    if check['expect'] == 'pass':
        assert result.returncode == 0, (check['name'], out)
        assert 'Model checking completed. No error has been found.' in text
    else:
        assert result.returncode == 12, (check['name'], out)
        assert ('Error: Invariant ' + check['invariant'] + ' is violated') in text
    counts = re.search(r'[\d,]+ states generated, .*states left on queue\.', text)
    print(check['name'], counts[0] if counts else 'see log', out)
print(root)
PY
```

This loop launches one bounded JVM at a time and leaves all output under `/tmp`.
No symmetry reduction is used for either safety or liveness.
