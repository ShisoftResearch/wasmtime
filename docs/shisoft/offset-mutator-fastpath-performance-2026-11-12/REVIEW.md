# Final Astra review record

Astra reviewed the model gate and native source before adoption, then independently
recomputed matched medians and checked all 324 comparison evidence hashes.
No additional benchmarks, model runs or source edits were performed by this
final review workstream.

The approved claims retain these qualifications:

- Repeated alias duration falls 40.0–49.3% with MVCC and 42.8–52.8% with
  single-version visibility, across workload-level matched medians.
- Pre-cast scalar duration falls 39.1–41.6% with MVCC and 38.0–60.2% with
  single-version visibility. Managed offsets still take 2.0–3.1 times table
  duration on that path.
- Update medians range from 2.4% lower to 1.5% higher than the previous offset
  reader, with broad individual spreads; no write-speedup claim is supported.
- First-read results remain mixed. The two MVCC/64-update workloads have 13.7%
  and 17.4% higher matched median duration; the warm gains do not erase this.
- Both profiles satisfy their contracts, match frozen binaries and lose zero
  samples. Whole-process self shares motivate investigating capability lookup,
  fact copying/cache locking, mapping and CC checks. They do not isolate scalar
  loads or identify every memmove caller.
- Zero independent leases applies to the tested warm capability-hit path.
  Whole-process leases remain. No raw-pointer/table-parity, all-CC, new GC
  service, or full-system/unbounded-proof claim is made.

The least invasive plausible next target is fewer immutable-fact clones and
repeated cache lookups, preserving the same protection contract. No speedup
estimate for that follow-up is justified by the current evidence.
