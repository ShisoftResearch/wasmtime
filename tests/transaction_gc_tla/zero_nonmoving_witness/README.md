# Survivor witnesses in a Zero object-table control capture (item D)

Model for `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`, "Item D: NonMoving
reclamation for Zero + object table". It checks that a Zero cycle may certify an
object-table survivor where it lies (a GCIP1 witness the seal carries), instead of
copying it (GCRL2). After a crash at any step, recovery must still find every live
object at its existing record. A later compacting cycle must still move every
survivor out of the application chunks.

`scan_capture_supersession` and `scan_recovery` treat survivors as a set of copied
identities and retire object chunks wholesale, so they cannot express a survivor left
in a chunk below the floor. This model adds that case.

## What is modelled

- **Records.** Objects `1..4`; `1` is the root and `2` is its child. Chunk 1 holds
  live `1` beside dead `3` (a mixed chunk), chunk 2 holds only dead `4`, and chunk 3
  holds only live `2`. Chunks `1..3` are below the object floor. Chunk 4 is the
  writable application tail, never retired. Chunks 5 and 6 are the GC_COPY chunks of
  cycles 1 and 2.
- **The record ledger** `recs` is append-only, and record ids double as LP
  positions. An ordinary record has one LP; a copy record has its standalone GCRL2
  LP. `cont` holds the bytes. Zero writes every version out of place.
- **Mutator.** `Write(o)` and `Drop` (unlink `2`, which writes a new version of `1`)
  are bounded by `MaxWrites = 2`. They run only between cycles or during marking: the
  postmark holds the exclusive cleaner admission.
- **Cycle.** `StartMark` takes the survivors (live at E) and the E records.
  `EndMark` is the F handoff. `WholeDeadChunk` retires a below-floor chunk only when
  every record in it belongs to a non-survivor; any version of a survivor keeps the
  chunk.
- **Preparation.** `Prepare(o)` carries forward a committed certificate for the
  current record: a copy always, a witness only in a `NonMoving` cycle. Otherwise it
  witnesses (`NonMoving`) or copies (`Compacting`), and a copy commits its standalone
  LP and redirects the resident directory.
- **Seal and retirement.** `Seal` checks that the carriers name every survivor's
  resident record (the `Check` phase), then selects the seal atomically; it covers
  every LP so far. `RetireLp` retires covered LPs. `RetireChunk` retires a
  below-floor or used copy chunk unless a selected carrier or a survivor's resident
  record lies in it. `Finish` ends the cycle.
- **Crash.** `Crash` happens once, anywhere. RAM (resident directory, proposed
  carriers, phase) is rebuilt from recovery. A cycle with a selected seal resumes
  retirement from that seal; otherwise the cycle restarts from a fresh mark.
- **Recovery.** `Recovered(o)` is the newest record named by a retained ordinary
  LP, by a selected carrier, or by a committed copy of a named record (up to three
  hops). Each invariant is evaluated in every state, so each one also states that
  recovery from that state is correct.

Mixed-chunk cleaning, ForgetControl and MVCC are not modelled. A compacting
capture's copies stand in for `Mixed` (same end placement). Step 7 has its own model
(`../mvcc_snapshot_gc`).

## Properties

| Name | Meaning |
|---|---|
| `LiveRecoverable` | Recovery finds every live object at a record in an unretired chunk, holding its newest committed value. |
| `CarriersMatchBytes` | Every selected carrier of a live object matches the bytes it names. |
| `NonMovingCopiesNothing` | A copy record exists only in a `Compacting` cycle's copy chunk. |
| `CompactingMovesSurvivors` | When a `Compacting` cycle finishes, no live record lies in a below-floor application chunk. |
| `Progress` | Every configured cycle completes. |

## Cases

`Mode1`/`Mode2` give the reclamation mode of the two cycles: `nn`, `nc`, `cn`, `cc`.

| Case | Fault | Expected | Result (TLC 2.19, exhaustive) |
|---|---|---|---|
| `safe_nn` | none | all hold | 17,246 distinct states |
| `safe_nc` | none | all hold | 60,443 |
| `safe_cn` | none | all hold | 570,677 |
| `safe_cc` | none | all hold (old behaviour) | 579,924 |
| `bad_no_protect` | retirement protects only copy destinations, as if every carrier were a GC copy | `LiveRecoverable` | violated, 9-state trace |
| `bad_drop_carried` | cycle 2 drops a carried witness and skips the inventory check | `LiveRecoverable` | violated, 19 states |
| `bad_mutable_homes` | commits overwrite the witnessed record in place (in-place homes) | `CarriersMatchBytes` | violated, 16 states |
| `bad_early_retire` | covered LPs retire before the seal is selected | `LiveRecoverable` | violated, 11 states |
| `bad_stale_witness` | witness the E record, not the current resident record | `LiveRecoverable` | violated, 10 states |
| `bad_reuse_witness` | a compacting capture reuses a witness instead of copying | `CompactingMovesSurvivors` | violated, 20 states |
| `witness_superseded_retired` | none | reach: a `NonMoving` ControlRetire frees the chunk of superseded and dead records | reached, 11 states |
| `witness_keep_mixed` | none | reach: `NonMoving` keeps the mixed chunk of a live record (fragmentation) | reached, 20 states |
| `witness_crash_after_seal` | none | reach: a crash after the seal, resumed from it | reached, 11 states |

The design rules each control checks:

- Seal-named records protect their chunks (`bad_no_protect`).
- Carried witnesses are reused verbatim, checked by `Check` (`bad_drop_carried`).
- Witnessing needs immutable records, the logging fact `CERTIFIED_COPY_ALLOWED`
  (`bad_mutable_homes`).
- History retires only after the seal (`bad_early_retire`).
- The capture certifies the current resident record (`bad_stale_witness`).
- A compacting capture copies witnessed survivors (`bad_reuse_witness`).

## Reproduce

```sh
python3 tests/transaction_gc_tla/zero_nonmoving_witness/check.py           # all cases
python3 tests/transaction_gc_tla/zero_nonmoving_witness/check.py safe_nn   # one case
```

It needs Java and `~/.local/lib/tla2tools.jar` (or `TLA_JAR`). A control passes only
when TLC exits 12 on its named invariant. `evidence/` holds each TLC log and
`checks.json` with the source and jar hashes.
