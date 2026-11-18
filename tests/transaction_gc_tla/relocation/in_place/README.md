# Moving an in-place object home

`InPlaceHome.tla` checks the quiescent compaction that Undo/Redo stores run on
mixed chunks (`PagedPostmark::InPlaceCompact` in
`crates/wasmtime/src/runtime/transaction/state.rs`).

An in-place home is one durable record. A transaction writes it in place
after logging an undo image of the old record, and its commit makes the image no
longer required. In-place writes never change the record version.

The move:
1. copies the home to a new chunk at a higher record version;
2. publishes the copy with an LP and installs it in the object directory;
3. retires the old chunk.

Recovery selects the highest-version committed record that is not retired, and
repairs it from a pending image. Pending images stay in the log, so a later
recovery meets them again.

The runtime runs the move inside one GC call under exclusive admission: one
attached Store, no user commit, and no active transaction (`Guard`). A writer
that locks later reads its home from the directory (`Refresh`). Recovery skips
an image taken from an older record than the winner (`SkipSuperseded`,
`repair_object_homes`).

| Case | Expected |
| --- | --- |
| `safe` | `NoLostUpdate`, `DirectoryIsWinner` and `RecoveryApplies` hold |
| `no_guard` | GC steps interleave with a held lock; `NoLostUpdate` fails |
| `stale_slot` | writers keep the pre-move home; `NoLostUpdate` fails |
| `reapply_superseded` | recovery applies a pre-move image to the copy; `RecoveryApplies` fails |
| `write_after_move_witness` | a write commits at the new home after the move (reachable) |

`reapply_superseded` is the bug the first implementation had:
1. A commit is cut.
2. Recovery repairs the home from the transaction's image.
3. The collection moves the home.
4. The next recovery applies the same image to the copy, and the header check
   refuses it.

`cxl_failure_tests` found it under Undo.

Bounds: 3 writes, 2 crashes, one move. Run `python3 check.py`; results are in
`evidence/checks.json`.

This is a finite protocol model, not a proof of the Rust code. It abstracts
copy and in-place writes as atomic. Torn in-place writes are covered by Undo/Redo
recovery and the `in_place_home_tests` cut enumerations.
