# Result: safety GO, current-fixture implementation NO-GO

**54/54 real TLC expectations matched**: 13 exhaustive safety runs, 21 injected
fault counterexamples and 20 execution witnesses. Every safe search completed
with zero queued states. Every negative case returned exit 12, the exact named
invariant, and a real multi-state trace. Input and complete-log hashes were
verified after the run. No Rust edits, native tests, or commits were made by
this task.

The checked design is an optional **sealed-source E materialization receipt**
used only to replace `F_inventory.materialize` after exact candidate/backing
matching under exclusive admission. Current F selection, directory/heap/ABI
admission, roots, seal and retirement remain mandatory. Astra reviewed the
native contract and final model: [review record](ASTRA-REVIEW.md).

The user's final fixture observation is decisive: 1024 objects fit a current
writable data tail with 512 KiB blocks. The sealed-only handoff can have
near-zero hits there. **Do not implement it for this fixture on the strength of
the aggregate ~398 ms offset close time.** First create/profile the proposed
sealed-source rollover fixture and split F materialization from the unchanged
admission calls. The worker may add validation work and extend trace time; a
safe handoff alone does not establish net benefit.

The active-tail immutable-body-proof plus exclusive header/generation/tail
revalidation alternative is concrete but unmodeled. It requires a native
validator split and append-compatible source-read contract. It has no GO from
these results. [Exact contract, fixture and alternatives](README.md)

## Exhaustive safety results

| Configuration | Distinct states | Complete depth |
| --- | ---: | ---: |
| Parallel table | 3,707,364 | 32 |
| Parallel table + MVCC | 3,707,364 | 32 |
| Parallel offset | 3,707,364 | 32 |
| Parallel offset + MVCC | 3,707,364 | 32 |
| Retained table / table+MVCC / offset / offset+MVCC, each | 79 | 18 |
| Capacity one, including unfinished reservation | 3,798,272 | 31 |
| Capacity zero | 3,122,432 | 30 |
| Optional preparation error | 2,823,904 | 31 |
| Active tail excluded; unrelated appends permitted | 6,900,360 | 32 |
| Retained moving-offset + MVCC | 79 | 18 |

Addressing/MVCC labels share protocol transitions and are not native feature
tests. Retained configurations exercise the no-pool exclusive path. No state
constraints were used; constants bound the events/domain described in README.
Deadlock checking is disabled for intentional terminal success/failure states;
this is safety and reachability evidence, not a temporal liveness theorem.

## Fault and witness coverage

Faults reject omission of store, control authority, E binding, region,
physical location/generation, record version, private publication origin or
canonical backing/translation. Other faults cover partial/invalid receipts,
active-tail reads, E-as-F census reuse, post-check commits, skipped native
admission, ignored runtime roots, retirement before seal, unbounded cache,
retries, early source release, unjoined results and receipt survival on recovery.

Witnesses reach successful hits; overlap with admitted commits; reuse after an
unrelated commit; changed/relocated/authority/store/E-binding/mapping misses;
new F-delta survivors; root rejection without a commit; limited/disabled cache;
current preparation failure; superseded E error followed by valid F fallback;
lost E acknowledgement; crash before join; retirement after recovery;
active-tail fallback with sealed-source hits; and native-admission rejection of
an otherwise matching receipt. These use intentionally negated reachability
invariants and must not be counted as safety passes.

## Frozen evidence and baseline

- [Machine report](evidence/report.json), [tool/input hashes](evidence/freeze.json)
- [Model](TracePreparation.tla), [case manifest](checks.json), [runner](check.py)
- [Native source hashes](native-source-hashes.json), [baseline observation](baseline.json)
- Frozen copies of all 54 configurations, model and runner are in
  `evidence/inputs/`; all 54 full TLC logs are compressed in `evidence/`.

The audited baseline is `e835cc015d3497d74ea9277fc4dbf9926f84df01`. Other workers
advanced the shared worktree during this task. The runner records its observed
HEAD separately; source hashes retain the audited commit identity. The later
optimization ledger changed in the profiling lane. This task made no edits to
that ledger, other model folders, or runtime sources and did not reset others'
changes. Conclusions here do not validate the independent fence changes.

Use Java and the exact jar hash in `freeze.json` to replay `check.py` into a new
output directory. No runtime implementation or measured speedup is claimed.
