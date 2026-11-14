# Persistence safety checks

Run `check.py --jar VERIFIED_JAR --output EXTERNAL_DIRECTORY` for the six small
core checks. `concurrency-run.py` runs the larger two-context model using the
existing hash-verified TLC jar in this research host's cache. Neither runner
accepts timeout, parser failure or an unexpected invariant violation as a pass.
The core runner fixes TLC seed and fingerprint; logs record model/config hashes.

`CxlPersistence` checks immutable transaction bodies followed by commit markers,
allowing eviction, independent word persistence and two power cuts, including
cuts during recovery. Acknowledged commits must be durable; a durable marker
must have a durable body. This is a small publication oracle, not a model of all
production log codecs, concurrency control choices or collectors.

`WritebackOrder` checks repeated writes and immutable flush snapshots. The first
version considered only writeback request order; the final model permits
out-of-order completion and uses a backing-wide durable coherence stamp to
suppress stale snapshots. The negative variant persists new bytes, then
incorrectly restores an old snapshot and violates `NeverResurrect`.

`Concurrency` expands this to two owners, two words in one cache line, CAS,
partial completion, spontaneous eviction, snapshots, supersession, captured
fence watermarks, requests issued after fence entry and two crash epochs.
Recovery aborts the bounded application workload; this does not model arbitrary
new transactions forever. No liveness or timing claim is made. Safety uses no
fairness assumption.

Recorded checks:

| Group | Checks | Expected outcome |
| --- | --- | --- |
| Core safety | data/marker protocol; writeback versions | Exhaustive search with no violation |
| Core negative controls | omit body fence; falsely acknowledge fence; restore stale snapshot | Named safety violation |
| Core witness | two crashes followed by recovery | Named witness reached |
| Concurrency safety | provenance, versions, fence coverage, epoch checks, CAS | Exhaustive search with no violation |
| Concurrency negative controls | version regression; drain current instead of captured bytes; false fence acknowledgement; stale epoch acknowledgement; non-linearizable CAS | Named safety violation |
| Concurrency witnesses | partial line; superseded request; late request; repeated recovery; rejected competing CAS | Named witness reached |

The concurrency safe configuration completed 7,775,149 transitions / 2,117,865
unique states, depth 27. The small safe configurations completed 151 and 29
unique states. The five concurrency negative controls and five witnesses passed
by finding their specifically expected counterexamples. A witness is a
reachability result, not another safety proof.

The native QEMU transport remains single-vCPU even though the abstract model
covers two contexts. Model results establish bounded design properties;
production tests and actual instruction-route qualification provide separate
implementation evidence.

## Metadata failure discovered by the implementation tests

The first exhaustive production commit sweep failed after event 19 of 25:
only the first eight bytes of a 32-byte BlockMeta descriptor had persisted.
That published Active state with a stale chunk address. The test retained this
cut; the fix changes the storage format to TRG5 rather than assuming atomic
cache-line or descriptor writes. Older research images are rejected.

`Metadata.tla` checks the replacement protocol on two spans with two body words
per span and two crashes. Persist the empty header, stage/fence descriptor
bodies, then publish/fence aligned eight-byte gates before references. Reuse
first converts authorized Retired(g) gates to durable Free(g+1) across the whole
extent before overwriting old framing. Ordinary authorized free preserves the
current generation and changes only the gate. Free decoding ignores inactive
body bytes. Interrupted reuse conversion is completed after global preflight.

Ten checks cover fresh allocation/reuse safety, six deliberate ordering/decoder/
generation mistakes, and publication/repeated-recovery witnesses. The model
assumes retirement authorization, atomic gates and coherent persistence. It does
not prove the complete production allocator or GC; matching implementation
regressions are required. Run `python3 tests/transaction_cxl/model/metadata-run.py`.
