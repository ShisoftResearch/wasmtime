# Eager scan-recovery semantic oracle

Standard-library-only Python 3.10+ reference for the active scan-recovery
design. This is an independent test artifact. **No Rust recovery code is invoked
or validated by its self-tests.** It does not implement a storage format, a Rust
scanner, a durability gate, or the full completion plan.

Sources of requirements:

- [Scan-recovery authority contract](../../docs/shisoft/2026-10-26-scan-recovery-authority-contract.md).
- [Current completion plan](../../docs/shisoft/2026-10-26-persistent-gc-completion-plan.md).
- The isolated `GcPublicationOrigin` / `GcCopyCertificate` field vocabulary in
  `crates/wasmtime/src/runtime/transaction/persist/gc_copy/certificate.rs`.

Only schema **1**, describing the active design, is accepted. There is no
backward-compatible reader, directory/radix interpretation or migration path.

## Run and export

From the worktree root:

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s tests/transaction_gc_scan_oracle -v
python3 tests/transaction_gc_scan_oracle/histories.py --seeds 0,1,2,3,17,18446744073709551615 --steps 64 --output /tmp/scan-oracle-fixtures.jsonl
```

The exporter creates a new file exclusively and refuses to overwrite it.
Each JSONL line is a named fixture with `schema`, `seed`, `steps`, `history`,
`scan_input`, and `expected_logical`. SplitMix64 has explicitly masked 64-bit
arithmetic, so operation choices do not depend on Python's random implementation
or host word size. Repeating seed/step inputs produces the same JSON content.
There are no network calls, subprocess shell interpolation or third-party imports.

For an individual history JSON file:

```sh
python3 tests/transaction_gc_scan_oracle/oracle.py /tmp/history.json
python3 tests/transaction_gc_scan_oracle/oracle.py /tmp/history.json --scan-view
```

## Independence and assumptions

`history` is the **complete semantic publication history**, including facts whose
physical evidence has since retired. `events` are ordered logical publication
events, with whole-transaction `committed` facts supplied by the fixture writer.
The oracle intentionally has this eager advantage over a real recovery scanner.
It first interprets ordinary application objects, roots, layouts and scalar
frontiers. It separately validates copy publications and retained eligibility,
then verifies the live graph against the final physical body view.

Generated expectations come from the writer's application dictionaries and a
set-closure graph calculation **before** physical filtering. The writer does not
call `recover()` or derive expected semantics from copy placement, certificate
selection or physical-body enumeration. The oracle instead uses canonical-origin
bookkeeping and a stack traversal. Literal hand-authored expectations cover cycles,
aliases, conflicts and errors so agreement between two generated paths is not the
only evidence. A test prevents the generator from calling `recover()`.

Commit status, complete/verified copy publication, and retention flags are
semantic inputs, not conclusions drawn from raw headers, CRCs or acknowledgement.
In particular, a complete committed copy event means its full destination was
verified at publication; corruption/removal afterward is represented in `bodies`.
`acknowledged` may be recorded diagnostically but has no authority. A retained
committed certificate with missing proof data is an error even for a dead object.

This oracle does **not** recover a missing original LP by following old addresses:
it already knows the original application's semantic event. Its `scan_input`
projection removes that retired event and all original logical object payloads
from transaction/certificate metadata. Thus a future Rust adapter must establish
eligibility using its actual retained evidence; it cannot borrow the reference's
omniscient history.

## Input and result API

Import `recover(history)`, `outcome(history)`, `logical_state(result)`,
`retained_scan_view(history)` and the fixture builders in `oracle.py`.
`recover()` accepts a well-formed semantic history and raises `OracleError` for
modeled protocol/recovery errors. `outcome()` is the JSON-facing wrapper, returning
`{"ok": true, "result": ...}` or `{"ok": false, "error": {"code": ..., "detail": ...}}`;
it also classifies malformed JSON shapes as `invalid_input`.

A history has `schema: 1`, an `events` list and a `bodies` list. Use the builders
or hand-authored examples in `test_oracle.py` to construct it:

- A `transaction` carries a scoped `key` (incarnation, region, stream, txid,
  exact final-LP block/generation/sequence/entry), `committed`, `retained` and an
  ordered list of entries. Object entries have an abstract `object` and `source`.
  Other entries publish complete root values, abstract layout kinds, or an
  exclusive scalar allocation frontier. Entry index is the publication ordinal.
- An abstract object contains `id`, `version`, `kind` (`struct`/`array`), `layout`,
  integer `values`, and ordered nullable-ID `refs`. These are complete logical
  scalar/reference slots, not a Wasm ABI representation.
- Sources are symbolic exact tokens: incarnation, region, chunk, block,
  generation and offset. Equal raw addresses at another generation are distinct.
- A `copy` carries `serial`, `epoch`, `predecessor_serial`, `kind`, canonical
  `origin`, `expected`, `replacement`, and commit/retention/completeness/proof
  facts. Origin field names match the isolated codec: stream, txid,
  `final_log_block`, `final_log_generation`, `final_log_sequence`,
  `final_log_entry`, `publication_ordinal` and `initial`. Every copy retains the
  first ordinary origin. Zero predecessor means an ordinary source; otherwise
  it must match the preceding accepted copy and be below the new serial.
- Reference fields carry symbolic source plus object/version/layout and a
  SHA-256 logical-content digest. This digest is **not** the Rust binary record
  checksum, encoded length or commit evidence. Codec kind/layout IDs, incarnation
  words, ABI lengths/checksums and actual file positions belong to the adapter.
- `bodies` contains final `{source, object}` pairs, including optional raw orphan
  data. Missing sources represent unavailable/retired bodies. Only a selected
  reachable body's logical slots are checked; unreachable/orphan payloads may
  even be malformed. A missing/corrupt reachable selected body is an error,
  without falling back to an older value or physical copy.

Exact duplicate transaction/certificate replay is idempotent. Distinct ordinary
origins for one ID/version conflict even when contents match, the ID is dead, or
a newer version exists. Full semantic history also detects stale/forked copy
publication, changed logical contents/layout/kind and uncommitted canonical
origins. Only committed retained authority supplies a physical candidate.

Recovery returns sorted `live` objects, complete `roots` (including empty
replacements), `allocation_frontier`, and `recorded_version_floors`. Live entries
also carry selected source, canonical ordinary origin and certificate serial/epoch.
`logical_state` removes placement/proof identity for application-state comparison.

Allocation frontier is exclusive and preserves recorded historical allocation
facts through retained candidates/scalar facts, including high dead IDs. Losing
the last such fact is `lost_allocation_frontier`. Version floors use only retained
eligible metadata, not raw orphan versions or process-local burns lost at restart.
The oracle does not invent durable-before-return reservations.

## Future Rust integration

1. Generate named fixtures and preserve their seeds/files. For negative fixtures,
   author a literal `expected_error` code instead of `expected_logical`.
2. Write a Rust adapter that materializes the workload in real storage, establishes
   actual commit/copy facts, performs the stated retirements/reuse, reopens, and
   invokes the real scan implementation. Reconstruct original publication events
   from `history` **only during workload creation**. Recovery must see only the
   physical state represented by `scan_input`/`bodies`, not expected object values.
3. Map symbolic source/layout/LP tokens to actual encoded references. The decoded
   scan-view format is an export/debug contract, not a proposed on-disk format.
   Commit flags cannot replace real LP checks in that adapter.
4. Export one JSONL result per name:

   ```json
   {"name":"seed-17-steps-64","ok":true,"result":{"live":[],"roots":[],"allocation_frontier":0}}
   ```

   Fill the actual complete live entries/roots/frontier; the empty values above
   are shape placeholders. On failure export `ok:false` plus `error.code`.
   Normalize semantic objects/root fields as above and translate runtime errors
   explicitly to oracle error categories. Preserve full runtime diagnostics in
   a separate log. Do not produce these rows by running this Python oracle.
5. Compare independently exported output:

   ```sh
   python3 tests/transaction_gc_scan_oracle/compare.py /tmp/scan-oracle-fixtures.jsonl /tmp/rust-scan-results.jsonl
   ```

The comparator rejects missing/extra/duplicate case names and compares logical
values, every reference/root slot, liveness and frontier, or the expected error
code. It accepts arbitrary enumeration order for live IDs and root keys, while
preserving slot order and aliases. Physical source selection and recorded version
floors are available in oracle results for additional adapter assertions; the
generated application-state projection does not conflate them with object values.
Comparator unit tests use synthetic output and provide no runtime evidence.

## Exclusions and remaining work

No trim-prefix/receipt validation or rollover protocol, sequence-gap validation,
durability ordering, torn-write/checksum codec, binary parsing, actual physical
retirement authorization, leases, generation-exhaustion enforcement, mixed undo
or linear-memory effects, active host/workspace roots, live-process resurrection
admission, MVCC snapshots, multi-region commit coordination, migration, memory
caps/spill, or performance/storage-envelope claims are modeled. Retiring a whole
mixed transaction is legal in these fixtures only when the necessary retained
root/layout facts remain; this is not a proof that the Rust prefix can be trimmed.
Sparse logical IDs are modeled directly. Integer ABI overflow and source-length
validation remain the adapter/runtime's responsibility.

There is no runtime adapter yet. A passing unittest suite establishes only the
reference artifact's tested semantics. Both real default/MVCC scan integration,
actual file deletion/generation reuse/reopen, fault injection and independent
protocol gates remain required before claiming runtime correctness.
