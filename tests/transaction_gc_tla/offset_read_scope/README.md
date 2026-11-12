# Scoped direct-offset read checks

These bounded models precede the User-only fast reader. They isolate obligations
rather than prove an unbounded composition, the full MVCC protocol, or recovery.
The existing strict GC readers and publication/recovery contracts are retained.

Run from this directory with `TLA_JAR` pointing to `tla2tools.jar`:

```
python3 check.py
python3 source_check.py
python3 cache_check.py
python3 geometry_check.py
```

The first three runners cover admission/lifetime, post-lease physical source
validation, and exact touched-block cache coverage. Geometry covers fixed-table
native growth, mapping before publication, complete target extents, remapping,
and backend/runtime source identity. Production accepts one native region;
Geometry also stress-tests two abstract independent regions.

Evidence JSON records source/config hashes, jar identity, Java version, exact
log hashes and state counts. Safety cases must finish with an empty queue;
negative controls must hit their named invariant; witness cases intentionally
violate an absence invariant to establish reachability. A timeout is never pass.
All 66 initial checks met their expected outcome before implementation.

Astra reviewed the actual sources and evidence before approving implementation.
The implementation additionally enforces session identity on record selection;
sharing a Rust permit lifetime alone does not establish the same source/session.
