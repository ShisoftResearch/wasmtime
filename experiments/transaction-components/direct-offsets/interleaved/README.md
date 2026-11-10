# Interleaved retained tracing with direct offsets

Set `TransactionPersistentGcConfig::interleave_transactions` to `true` for
manual collection or in an automatic schedule. The supported offset profile uses
one Store and one native object region. Guest transactions can run between
tracing calls. Capture, final sealing, and moving collection run at exclusive
host boundaries. Explicit relocation of an unfinished E trace remains available
for exclusive cycles.

E is the durable graph captured at the start of the cycle. Its physical records
stay readable while application commits publish fresh records, roots, and edges.
The collector traces the captured records even when the same logical objects have
newer offsets. Closing freezes the current publication view F and keeps the
current record for every object marked in E or published or republished since E.
Reclamation follows the durable closing seal. Recovery resumes the trace from
durable progress or uses the sealed survivor set to finish reclamation.

Offset commits can republish the entire inventory. In that case the cycle can
reclaim superseded physical records and still retain all current objects,
including unreachable ones. A later quiet cycle can collect those objects.

## Model check

The TLA+ model was checked before the runtime change in commit `e12ca857af`.
It models one E, up to two whole-inventory commits, up to two crashes, abort,
root or edge changes, durable mark progress, and an exclusive F seal. An
independent reachability computation over F checks the survivor rule.
Publication and sealing are atomic model transitions. Physical block reuse,
the relocation protocol, and the storage implementation are exercised by
native tests.

TLC explored 1,457 generated states and 645 distinct states in the safe case.
All five injected faults produced their expected invariant violations. Three
additional checks witnessed a commit during tracing, recovery of a committed
update, and conservative retention of unreachable garbage.

Run from this directory with Java, Python, and a TLC jar. The output directory
must be new.

```sh
python3 check.py --jar /path/to/tla2tools.jar --output-dir /tmp/offset-interleave-check
```

The input hashes, results, and compressed TLC logs are in [evidence](evidence/).

## Native verification

| Addressing and collector | Single-version passed | MVCC passed |
| --- | ---: | ---: |
| Direct offsets, in-place GC | 12 | 11 |
| Direct offsets, moving GC | 47 | 46 |
| Object table | 10 | 9 |

These are selected Wasmtime library tests. They exercise transactions between
slices, abort and commit failure, identity and root changes, repeated process
crashes, acknowledgement loss, automatic scheduling, and physical block
retirement and reuse. The native offset regression computes reachability at F
separately from the collector. It also checks that the old E block stays readable
until closing, that its allocation generation advances on reuse, and that a
quiet cycle collects an unreachable object kept by the conservative F seal.

Run `cargo test -p wasmtime --lib` with the desired features and pass the
following test filters after `--`.

```text
interleaved_gc_
single_version_pre_lp_failure_restores_roots
retained_graph_interleaving_matches
transaction::direct_gc::tests
automatic_gc_sustained_calls
```

Moving builds also used `direct_trace_rebind`, `moving_offset_gc`, and
`direct_move`. Offset builds use a single native object region, so the
two-region fixture runs in the two object-table profiles.
