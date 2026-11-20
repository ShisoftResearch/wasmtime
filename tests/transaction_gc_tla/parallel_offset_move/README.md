# ParallelSnapshot marking under the offset moving epoch

Finite TLC model for item E (`transaction-gc-parallel` with
`transaction-gc-offset-moving`). The design is in
[the moving offset GC note](../../../docs/shisoft/2026-11-10-moving-offset-gc.md#item-e-parallelsnapshot-under-offset-moving).
The model checks the protocol, not the Rust implementation.

## What is modelled

- A fixed logical E graph: root cycle 1 -> 2 -> 3 -> 1, plus E object 4,
  which is unreachable.
- One coordinator job. Its workers claim objects and scan their edges from
  the physical backing generation `jobView` that the job's views were cloned
  from. Scanning a retired generation sets `badRead` and returns arbitrary
  children.
- Completed marks are logical IDs. They are imported idempotently into the
  durable collector; `FinishImport` requires `imported = marks`.
- Exclusive relocation: `Begin` (reserve and copy the whole inventory), then
  `Seal` (select the replacement backing), then `Retire` (the old generation
  may be reused). With `Interleave = FALSE` it is the unfinished-trace rebind
  (`Roots` phase). After `Close` it is the completion epoch.
- Interleaved commits publish objects 5 and 6, during marking and after the
  cycle completes, but never while the admission of a move is held. The
  shared F closing keeps E marks plus objects published since E.
- `Crash` drops the volatile job, frontier and completed marks, and abandons
  an unsealed copy.

The safe hand-off (`quiesce_for_relocation`) lets `Begin` start only when
no job is running. A running job is joined, and its completed marks are kept
across the move.

## Checks

| Config | Expected | Fault |
| --- | --- | --- |
| `SafeExclusive` | no error | up to 2 moves, 1 crash |
| `SafeExclusiveCrashes2` | no error | up to 2 moves, 2 crashes |
| `SafeInterleaved` | no error | commits, completion epoch, 1 crash |
| `NoJoin` | `NoRetiredRead` | relocation begins while workers still mark |
| `StaleRestartView` | `NoRetiredRead` | a restarted job reads the pre-move backing |
| `KeepCancelledMarks` | `MarksExact` | cancel workers and import the partial frontier as complete |
| `CommitDuringMove` | `PublishedBacked` | a commit lands between copy and seal |
| `ForgetPublished` | `SurvivorsCoverLive` | F closing drops objects published during marking |
| `WitnessKeptMarks` | `NoKeptMarksWitness` | reachability: marks kept across a move finish the import |
| `WitnessRestartAfterMove` | `NoRestartAfterMoveWitness` | reachability: a job restarted after a crash reads the new backing |
| `WitnessCompleteEpoch` | `NoCompleteEpochWitness` | reachability: interleaved cycle with commits ends in a completion move |

Run `python3 check.py` (set `TLA2TOOLS` to the jar path if it is not at
`~/.local/lib/tla2tools.jar`). Logs and `evidence/checks.json` record
the results and source hashes.
