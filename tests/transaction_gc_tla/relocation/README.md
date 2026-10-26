# Relocation protocol gate

Checked on 2026-10-23, before runtime implementation began.
These are finite protocol models of the relocation requirements in
`docs/shisoft/2026-10-21-transactional-gc-meeting-design.md`, not a proof of Rust,
the storage backend, or the complete GC design.

`Relocation.tla` models bounded partial copying, partial durability, conditional
mapping publication, uncertain outcomes, retention, physical deletion, durable
generation advancement, and reuse. `Generation.tla` is an independent address
round-trip/replay harness that isolates generation checks. Both extend only
standard TLA+ modules; neither depends on another local model, test, or runtime.
The fourteen `.cfg` files and `checks.json` describe four passing checks, nine
expected invariant failures, and one expected temporal failure.

## State and assumptions

The main durable lifecycle is:

```text
idle -> copy -> ready -> published -> retired -> freed -> advanced -> reused
```

Each configuration uses one logical object, two segments, a two-word object,
versions 0 and 1, timestamps 7 and 11, and source generations 0 and 1. The source
segment can retain both immutable versions at distinct version-offsets. The
destination holds one selected version. Reusing the source gives it unrelated
contents. Each `CopyWord` copies at most one word; `Flush` can persist a partial
prefix. A stale copy can be rejected and retried with the newer version. There
is at most one application update and at most two crashes. The unfair-progress
control uses zero crashes. These are explicit finite constants, with no TLC
state constraints, depth cutoff, simulation, or symmetry reduction.

`copied` is volatile; `persisted` is the durable prefix length. Copy metadata
(`expected`, identity, logical version, timestamp), phase, mapping, retention
obligations, retirement, and allocation generation are durable abstract state.
`BeginCopy` assumes a durable resumable copy descriptor; it does not serialize
the descriptor. Contents are abstracted by prefix length and immutable version
identity, rather than arbitrary byte values. A completed correct copy has the
source identity/version/timestamp by construction.

`Submit` makes the outcome unknown. `Publish` atomically compares the expected
source segment, generation, identity, and version-offset, and durably installs
the destination mapping. Acknowledgement is separate. Crashes before the commit
retain the old mapping; crashes after it retain the new mapping even without an
acknowledgement. `Recover` resolves this using durable state. A known noncommit
can be resolved and retried. In-flight operations cannot finish after recovery:
the backend must fence them or resolve their durable decision before admission.
No destination discard/reuse is allowed while an outcome is unknown.

Application updates atomically persist an immutable record and its mapping.
They may interfere before copying, between copy words, or after copy durability
before submission. They are serialized while this model resolves an unknown
outcome, and are not modeled after relocation publication. Retained old versions
remain readable by the copier and pins. This explores the stale-copy hazard
even though the first runtime stage admits only quiescent collection.

Safety runs start with every subset of three independent source-segment
obligations: a runtime reader, a durable GC epoch/view, and a durable recovery
consumer. Pins can release separately. A crash removes the runtime reader but
retains epoch/recovery obligations. All obligations are initially registered;
dynamic pin acquisition and its race with retirement are outside this model.
The runtime must close or coordinate admission so that the retirement check
sees the complete set. Releasing an obligation means its consumer no longer
needs any record/layout in this source segment.

Retirement evidence, physical deletion, generation advancement, and reuse are
separate transitions, with crashes allowed before and after each. Publication,
retirement records, and generation advancement are atomic durable decisions;
ordering and atomicity are obligations of the log/backend, not conclusions of
this model. Flushes have prefix durability; arbitrary corruption, failed reads,
generation wraparound, capacity exhaustion, mixed-object segment eligibility,
shared metadata dependency closure, and reconstruction of pins from log records
are not modeled. A conservative segment pin abstracts the dependency set.

The generation harness first moves the object to the destination, retires and
frees the source, advances its generation, copies the same logical object back,
then retries the old publication record. Identity, version, and timestamp are
identical at the two source incarnations. `staleAccepted` is an audit witness of
accepting a failed generation comparison. The old destination deliberately
remains durable: this harness demonstrates an ABA authorization violation, not
byte corruption or demonstrated data loss. It does not duplicate the main
model's partial-copy or pin exploration.

## Checked properties and progress contract

| Property | Meaning |
| --- | --- |
| `TypeOK` | All fields remain in the declared finite domains. |
| `MappingDurableComplete` | The mapping names an existing complete durable object of the right generation; destination publication cannot expose a partial copy. |
| `NeededSourceNeverFreed` | A mapped or pinned source remains present with its original contents. |
| `RetirementAuthorized` | Retirement and later lifecycle stages require the durable destination mapping and no remaining source pins. |
| `StableIdentity` | Copying and relocation preserve the object's identity. Identity is fixed by construction in this abstraction. |
| `LatestVersionPreserved` | The mapping never rolls back a committed application update. |
| `LogicalTimestampPreserved` | Relocation does not create a new logical timestamp. |
| `GenerationBeforeReuse` | Reuse requires a durable generation increment. |
| `StableIdentityAndTimestamp` | The generation harness preserves logical identity/version/timestamp across the round trip. |
| `NoABA` | An old expected source generation is never accepted as the new incarnation. |

Crash-only invariants (`CrashMappingDurable`, `CrashPinsSafe`,
`CrashLatestVersion`, and `CrashNoABA`) deliberately defer detection until
`mode = "recovery"`. Negative traces therefore reach the relevant crash
boundary instead of stopping immediately at the preceding unsafe write. Safe
configurations check the stronger invariants throughout execution.

`Progress.cfg` checks `EventuallyReused` using `ProgressSpec`: no pins, no
application updates, at most two crashes, and weak fairness for each maintenance
step and recovery. The separate progress spec excludes repeated known noncommit
cancellation (`ResolveNoncommit`). Storage must eventually allow a durable
commit; scheduling fairness alone cannot guarantee that. The safety spec allows
arbitrarily repeated cancellation/retry and has no fairness assumption.
`UnfairProgress.cfg` removes fairness and exhibits infinite stuttering before
reuse. Neither liveness configuration uses symmetry reduction. No progress is
claimed while a consumer pins the source indefinitely or storage keeps aborting.

## Actual TLC results

Independent sequential run: `/tmp/transaction-gc-relocation-suite.7tbipm8p/`.
Its `results.json` records exact commands and exit codes; each case has
`<name>/tlc.log` and its own `states/` metadir. TLC 2.19 (2024-08-08,
revision `5a47802`), OpenJDK 25.0.4.1, `-Xmx1g`, `-XX:+UseParallelGC`,
two workers, `-fp 0 -seed 1`. All fourteen outcomes matched. Each invocation
finished in under one second on this machine. No parse, evaluation, deadlock,
timeout, or resource error was accepted as a negative-control success.

| Config | Outcome / violated invariant | Generated | Distinct | Queued at stop |
| --- | --- | ---: | ---: | ---: |
| `Safe.cfg` | Pass | 1,786 | 672 | 0 |
| `Quiescent.cfg` | Pass | 591 | 244 | 0 |
| `Progress.cfg` | Pass, including `EventuallyReused` | 99 | 65 | 0 |
| `UnfairProgress.cfg` | Temporal failure, `EventuallyReused` | 18 | 15 | 0 |
| `EarlyRetire.cfg` | `CrashMappingDurable` | 68 | 50 | 10 |
| `IgnoreReader.cfg` | `NeededSourceNeverFreed` | 1,642 | 613 | 33 |
| `IgnoreEpoch.cfg` | `CrashPinsSafe` | 1,729 | 659 | 36 |
| `IgnoreRecovery.cfg` | `CrashPinsSafe` | 1,734 | 660 | 33 |
| `StaleVersion.cfg` | `CrashLatestVersion` | 219 | 127 | 12 |
| `IncompleteCopy.cfg` | `CrashMappingDurable` | 98 | 63 | 16 |
| `Timestamp.cfg` | `LogicalTimestampPreserved` | 52 | 37 | 3 |
| `ReuseGeneration.cfg` | `GenerationBeforeReuse` | 85 | 58 | 5 |
| `GenerationSafe.cfg` | Pass | 64 | 45 | 0 |
| `GenerationUnsafe.cfg` | `CrashNoABA` | 56 | 43 | 2 |

Passing checks exhaust the reachable finite state graph. Failing checks stop at
the counterexample; their counts are explored prefixes, not exhaustive unsafe
state counts. Counts and the chosen failing trace can vary with two-worker
scheduling, even with fixed seed/fingerprint. Safety and quiescent search depths
were 17 and 16; progress depth was 16; generation-safe depth was 13.

The parent's independent gate also matched these fourteen entries in
`/tmp/transaction-gc-tlc-gate/report.json`. Its positive counts agree. Its unsafe
prefix counts can differ, as expected. All model/config SHA-256 hashes in that
report match the frozen files. No model, config, or `checks.json` was changed
after that gate; only this README was added.

## Counterexamples and required guards

These are intentional fault switches, not discovered flaws in the safe model
or a claim that the current Rust implementation has these bugs. The safe model
passed on its first TLC run. The repairs below are the guards already present
with `Fault = "none"` / `IgnoreGeneration = FALSE`; no runtime was changed.

| Fault | Observed counterexample | Required guard |
| --- | --- | --- |
| Early retirement | Copy and flush both words; seal; retire and delete before publication; crash. Recovery's mapping still points to the missing source. | Require durable replacement publication before retirement. |
| Ignore reader | Publish and acknowledge; retire/delete with `pins = {"reader"}`. | Readers must release before deletion. Detection is live because the reader disappears on crash. |
| Ignore epoch | Publish and acknowledge; retire/delete with `pins = {"epoch"}`; crash. | Restore and honor durable view obligations. |
| Ignore recovery consumer | Publish and acknowledge; retire/delete with `pins = {"recovery"}`; crash. | Replacement durability does not release an independent recovery dependency. |
| Stale version | Copy version 0; flush; commit application version 1; accept old expected version; publish version 0; crash before acknowledgement. | Compare logical version/record-offset atomically with mapping installation, then retry on mismatch. |
| Incomplete copy | Seal with zero persisted words; publish; crash. | Require the complete durable destination before the publication decision. |
| Timestamp change | Publication changes timestamp 7 to 8. | Copy logical timestamp unchanged. |
| Reuse old generation | Publish; retire; delete; reuse with generation still 0. | Commit generation advancement before reuse. |
| Ignore expected generation | Move out, delete, advance, move back to source generation 1; replay expected generation 0; crash. | Compare source incarnation, even when identity/version/timestamp all agree. |
| No fairness | Retire/delete/advance, then stutter forever before reuse. | Fair maintenance and recovery, plus eventual storage commit success. |

The resulting API obligations are a resumable copy descriptor, a durable
destination reference, atomic expected-source publication, explicit uncertain
outcome resolution, a complete source retention check, and durable lifecycle
generation state. A pre-copy validation cannot replace the comparison at
publication. Unknown commit outcomes cannot authorize source retirement or
unpublished-destination cleanup. These models check this component gate only;
the broader collector and Rust/backend refinement remain separate work.

## Reproduction

From this directory, a single independent check is:

```sh
run_dir=$(mktemp -d /tmp/transaction-gc-relocation.XXXXXX)
/usr/bin/java -Xmx1g -XX:+UseParallelGC \
  -cp /home/shisoft/.local/lib/tla2tools.jar tlc2.TLC \
  -workers 2 -fp 0 -seed 1 -metadir "$run_dir/states" \
  -config Safe.cfg Relocation.tla > "$run_dir/tlc.log" 2>&1
```

Use the module/config pair from `checks.json` for other cases. All configs are
finite. Expected invariant failures exit 12 and name exactly the manifest's
`invariant`; the unfair-progress control exits 13 with `Temporal properties were
violated`. A nonzero exit alone is insufficient. TLC deadlock checking stays
enabled; terminal lifecycle states have an explicit `Done` action.

This standalone command runs the whole local manifest sequentially, keeps all
temporary state/output in `/tmp`, and validates the expected failure type/name:

```sh
python3 - <<'PY'
import json, pathlib, re, subprocess, tempfile
root = pathlib.Path.cwd()
out = pathlib.Path(tempfile.mkdtemp(prefix='transaction-gc-relocation-suite.', dir='/tmp'))
results = []
for case in json.loads((root / 'checks.json').read_text()):
    case_dir = out / case['name']
    case_dir.mkdir()
    command = ['/usr/bin/java', '-Xmx1g', '-XX:+UseParallelGC', '-cp',
               '/home/shisoft/.local/lib/tla2tools.jar', 'tlc2.TLC',
               '-workers', '2', '-fp', '0', '-seed', '1',
               '-metadir', str(case_dir / 'states'),
               '-config', case['config'], case['module']]
    with (case_dir / 'tlc.log').open('w') as log:
        proc = subprocess.run(command, stdout=log, stderr=subprocess.STDOUT,
                              timeout=120)
    log = (case_dir / 'tlc.log').read_text()
    violation = re.search(r'Error: Invariant (\S+) is violated', log)
    if case['expect'] == 'pass':
        matched = proc.returncode == 0 and 'No error has been found.' in log
    elif case['expect'] == 'invariant':
        matched = (proc.returncode == 12 and violation is not None
                   and violation.group(1) == case['invariant'])
    else:
        matched = (proc.returncode == 13
                   and 'Error: Temporal properties were violated' in log)
    result = dict(case, matched=matched, exit=proc.returncode,
                  command=command, log=str(case_dir / 'tlc.log'))
    results.append(result)
    print(case['name'], 'matched' if matched else 'UNEXPECTED', flush=True)
(out / 'results.json').write_text(json.dumps(results, indent=2) + '\n')
print(out)
raise SystemExit(0 if all(r['matched'] for r in results) else 1)
PY
```

Frozen model SHA-256 values:

```text
78176c015f5e4a18491acd7d01e4c3e271e81dfd5fb58ae8b920fcb5dc3cb3e5  Relocation.tla
6478549a893b818bd01b1fbe5b16da31c7b1f0b7ff12c708eeb31c32a51e769a  Generation.tla
e89d7704c4cdf84aad6fbdb33f96ba52689b1340da8238bcd34f94f56e5499f4  checks.json
936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88  tla2tools.jar
```
