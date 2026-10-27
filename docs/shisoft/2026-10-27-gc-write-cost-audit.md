# Persistent GC write-cost audit — 2026-10-27

The completed V3 default and MVCC matrices each measured **155,778–913,632 GC mapping-write bytes
per case/size across four collections**, with all writes assigned to actual
primitive categories and no Unclassified GC bytes. Repeated page flush coverage
was **110,280,704–990,068,736 bytes** per row. The table below separates these
address-range counters from whole-scenario writes and device traffic.

The fresh-copy allocation optimization removed **six flush calls and six data
fences** across three collections (two measured rounds plus setup), while mapping
writes stayed exactly **401,338 bytes in 1,014 calls**. Requested flush coverage
fell by 168 bytes and expanded page coverage by 24,576 bytes. The focused
regression suite passed 79 tests. These results establish fewer synchronization
requests, not a latency or device-traffic improvement.

Raw-copy range attribution moved 249,696 bytes from Unclassified to RecordAppend
in the same comparison without changing total writes. The larger historical
40-round measurements below show the practical distinction: about 4.9–5.3 MB of
GC mapping writes accompanied 617–1,051 MB of repeated page flush coverage.

Scope: custom transactional/persistent GC, inspected at
`a51209150560a3b31f6269843703bc910671b052` plus the instrumentation and narrow
raw-copy optimization described below. Native Wasmtime collectors are outside
this report. Function names identify source locations if line anchors move.

## Final V3 workload matrix

Evidence directory:
`/home/shisoft/.cache/wasmtime-gc-measurements/completion-2026-10-27/qualified-v3/`.
Both online retention runs have completed successfully. The workload matrix is
separate: default and MVCC each run seven cases (`unchanged_heap`, `few_updates`,
`root_removal`, `churn`, `large_roots`, `large_array`, `cycle_graph`) at sizes 32
and 128, three measured rounds plus one setup collection per case/size. The
configured region has 1,024 blocks of 524,288 bytes. Allocation profiling is
disabled for this matrix; the independent twelve-cell allocation-profile matrix
in the [memory-cost report](2026-10-27-gc-memory-costs.md) is a different workload.

Both matrices completed successfully with exit status 0: each contains 42
measured rows and 14 scenario summaries. The independently aggregated default
and MVCC results are identical for every cell in both tables below. Each table
therefore applies to **both builds**, rather than duplicating identical rows.
GC-call counters include setup and measured rounds; whole-scenario totals remain
separate. Earlier V2 and pre-repair profiles are not substituted.

### V3 default and MVCC write costs

Each row sums one setup collection and three measured rounds for **each build
independently**. Whole-scenario writes include GC and are not additive to it.

| Case / size | GC mapping bytes / calls | Requested flush bytes | Expanded page bytes | Flushes / data fences | Whole-scenario mapping bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| unchanged_heap / 32 | 195,376 / 1,110 | 124,929,008 | 127,250,432 | 813 / 813 | 2,332,256 |
| few_updates / 32 | 218,096 / 1,344 | 151,671,940 | 154,566,656 | 1,005 / 1,005 | 2,356,896 |
| root_removal / 32 | 191,884 / 1,090 | 108,679,756 | 111,181,824 | 827 / 827 | 2,357,532 |
| churn / 32 | 310,140 / 2,232 | 266,517,504 | 271,966,208 | 1,854 / 1,854 | 2,549,692 |
| large_roots / 32 | 224,016 / 1,622 | 192,044,528 | 195,407,872 | 1,197 / 1,197 | 2,364,480 |
| large_array / 32 | 204,976 / 1,112 | 124,938,608 | 127,270,912 | 815 / 815 | 2,351,456 |
| cycle_graph / 32 | 155,778 / 971 | 108,150,560 | 110,280,704 | 734 / 734 | 1,768,850 |
| unchanged_heap / 128 | 418,096 / 3,222 | 426,958,448 | 433,991,680 | 2,541 / 2,541 | 2,573,792 |
| few_updates / 128 | 423,292 / 3,288 | 433,251,800 | 440,492,032 | 2,604 / 2,604 | 2,580,908 |
| root_removal / 128 | 379,148 / 2,754 | 326,826,700 | 333,500,416 | 2,267 / 2,267 | 2,896,540 |
| churn / 128 | 913,632 / 7,476 | 971,287,296 | 990,068,736 | 6,462 / 6,462 | 4,221,472 |
| large_roots / 128 | 532,752 / 5,270 | 695,420,528 | 706,637,824 | 4,077 / 4,077 | 2,702,784 |
| large_array / 128 | 456,496 / 3,232 | 426,996,848 | 434,073,600 | 2,551 / 2,551 | 2,650,592 |
| cycle_graph / 128 | 335,490 / 2,699 | 359,843,360 | 365,899,776 | 2,174 / 2,174 | 1,967,378 |

Successful GC mapping bytes by actual primitive:

| Case / size | RecordAppend | LogAppend | Visibility | Allocator | Retirement | Bootstrap | Unclassified |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| unchanged_heap / 32 | 173,392 | 6,304 | 13,728 | 1,088 | 864 | 0 | 0 |
| few_updates / 32 | 191,148 | 7,744 | 16,452 | 1,408 | 1,344 | 0 | 0 |
| root_removal / 32 | 169,228 | 5,216 | 12,768 | 1,536 | 3,136 | 0 | 0 |
| churn / 32 | 264,272 | 11,872 | 25,356 | 1,536 | 7,104 | 0 | 0 |
| large_roots / 32 | 191,792 | 10,400 | 19,872 | 1,088 | 864 | 0 | 0 |
| large_array / 32 | 182,992 | 6,304 | 13,728 | 1,088 | 864 | 0 | 0 |
| cycle_graph / 32 | 136,242 | 5,312 | 11,984 | 1,216 | 1,024 | 0 | 0 |
| unchanged_heap / 128 | 355,024 | 21,664 | 39,456 | 1,088 | 864 | 0 | 0 |
| few_updates / 128 | 358,696 | 21,856 | 40,116 | 1,280 | 1,344 | 0 | 0 |
| root_removal / 128 | 322,060 | 15,456 | 30,816 | 1,536 | 9,280 | 0 | 0 |
| churn / 128 | 760,940 | 42,592 | 83,028 | 1,536 | 25,536 | 0 | 0 |
| large_roots / 128 | 428,720 | 38,048 | 64,032 | 1,088 | 864 | 0 | 0 |
| large_array / 128 | 393,424 | 21,664 | 39,456 | 1,088 | 864 | 0 | 0 |
| cycle_graph / 128 | 282,546 | 17,600 | 33,104 | 1,216 | 1,024 | 0 | 0 |

All four class sums equal their total write counters in each GC delta and whole-scenario snapshot; counter overflow and mapping-registry overflow are absent. For each build independently, GC backward transitions across the rows total 25,703 and nonadjacent transitions total 37,398. Their predecessor may lie outside the GC call; these are address-order observations, not device seek counts.

### V3 evidence bindings

All files below are in the evidence directory. Both runner indices record exit
status 0, complete ledgers, 42 measurement rows and 14 scenario summaries.

| Build | Ledger | Ledger SHA-256 |
| --- | --- | --- |
| default | `matrix-default.jsonl` | `cdeb551770efb11c9c83aa6b32a79350fc6869afb342b2c9a7ca1e08be620ce1` |
| MVCC | `matrix-mvcc.jsonl` | `1820741c74692d20ed4b6626360960e3a032713c04cbd4d0b4e2d5e5156d300b` |

| Build | Compiled-source manifest SHA-256 | Binary SHA-256 | Verified inputs |
| --- | --- | --- | ---: |
| default | `8b5345bdc7527e70c226f09309c0ec1aef7b43fece9ebc68ffaa51ea26fb3446` | `be9e1ec8d357963814bf198f122a399f7763935f6fb373a380fc21e500cda399` | 397 |
| MVCC | `6fd6fa07fb372bdf8e435a1cf5d6e3547e22a1a46c6c205f5ac726b9b8a30bab` | `e80d6dc4cb0eb9ec184c97a5534a9cfec2b15246f6f111b91d906fbd443720ae` | 403 |

Manifest files are `matrix-default-compiled-sources.json` and
`matrix-mvcc-compiled-sources.json`; runner indices are
`matrix-default-runs.jsonl` and `matrix-mvcc-runs.jsonl`. Ledger hashes,
manifest hashes, all recorded input hashes and both binary hashes were verified
against the actual files. The measured equality is specific to these workloads;
it is not a claim that default and MVCC have equal costs for all programs.

## What the counters mean

**Mapping write bytes** count bytes supplied to successful mapped writes, including repeated writes of the same address. Attempted calls/bytes also include failures. **Requested flush bytes** describe requested address ranges; **expanded page bytes** describe the page coverage of successful flushes, including repeated coverage. Neither is unique dirty data, filesystem traffic, nor device bytes. The exact `msync` argument length is separately available. Data/all fences count successful or attempted synchronization calls, not storage commands.

The [observer](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region/io_measurement.rs) tracks fixed-size mapping history, not events. Registry overflow and counter saturation are explicit. It follows registered mappings across threads; mappings used only on background threads require prior attribution to the run. DAX is excluded, not counted again through its wrapped file mapping. File creation, `set_len`, directory synchronization and real device bytes remain outside the observer.

`PrimitiveCallsiteV1` adds seven test-only categories. `Snapshot.by_class` is a fixed array in `WriteClass::ALL` order; each element has attempted/successful write calls/bytes. TLS guards allocate nothing, restore nesting, and capture the class at operation start. Existing totals and persistence ordering are unchanged. Flush/fence counters are deliberately not categorized.

| Category | Actual attribution |
| --- | --- |
| RecordAppend | Native encoded data append, raw-copy range writes and reserved control record bytes; includes object, undo and GC envelopes, not just object payload |
| LogAppend | New LP bytes, including reserved carrier/seal LPs |
| Visibility | Data/log headers, tail/count/link changes and final-LP rewrite; includes empty allocation headers |
| Allocator | Block metadata writes except Retired state, including generations |
| Retirement | Block metadata writes whose destination state is Retired |
| Bootstrap | Native region header and metadata descriptor table writes |
| Unclassified | Everything not tagged, including untagged linear-memory writes and layout payload writes |

These are primitive categories, not a complete semantic object/GC split. Historical Unclassified totals cannot be retroactively divided. The new smoke comparison below supplies an actual categorized measurement for its stated scope. The existing actual-mapping test now checks nested category restoration and all four category sums against unchanged totals. Harness serialization exposes per-class deltas. The focused regression run passed 79 tests including the new actual-IO regression and GC copy/raw-copy/capture tests.

## Production write ledger

Sequential means increasing payload positions within an extent. It does **not** mean the entire file or device sees sequential writes: each payload append can return to headers, allocator cells and a separate log tail. Allocation reuses earlier physical extents.

| Path and source | Writes and placement | Durability dependency |
| --- | --- | --- |
| [Object/undo publisher](../../crates/wasmtime/src/runtime/transaction/persist.rs#L3185), object publication at `3230` | Encoded bodies append sequentially within data chunks; LPs append within log blocks | Data flush/fence precedes publication LP; undo durability precedes protected linear writes |
| [Native data append](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs#L6780) | Record bytes, then entire 28-byte data header for tail; rollover also rewrites predecessor link | Tail visibility and later flush must cover the appended bytes; predecessor links point to initialized successors |
| [Native LP append](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs#L6884) | 32-byte LP, then 20-byte log header count; rollover rewrites predecessor link | Exact LP flush/fence **before count publication** prevents exposing stale CRC-valid entries on reused storage |
| [Final LP](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs#L6975) and [publisher](../../crates/wasmtime/src/runtime/transaction/persist.rs#L3351) | Validates receipt/preimage, rewrites entire 32-byte final entry with commit bit; random relative to latest data append | Log flush/fence acknowledges commit; uncertain result cannot be treated as an ordinary failed append |
| Allocation: `alloc_chunk_for_kind_with_initializer`, `alloc_log_block`, `alloc_data_chunk_for_kind` in [native region](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs#L6576) | First-fit extent reuse, empty framing header, one allocator cell per block; generation advances on Retired reuse | Fresh header flush/fence precedes Active cells; metadata-range flush/fence precedes allocation acknowledgment. These are distinct necessary barriers |
| [PGC pages/manifests](../../crates/wasmtime/src/runtime/transaction/persist/gc_pages.rs#L344) | Encoded GC data records; unpublished pages stage dependencies without a per-page LP | Published manifest flushes affected data dependencies before final GC LP and log fence |
| [Raw object copy](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region/gc_copy.rs#L141) and [GCRL2 publisher](../../crates/wasmtime/src/runtime/transaction/persist/gc_copy/publisher.rs#L12) | Range writes to destination, tail publication, genuine certificate append; 264-byte certificate payload occupies a 304-byte GC record | Destination validation/readback precedes certificate publication. Reads/checksums are not write bytes |
| [Reserved control publication](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region/control_reservation.rs#L963) | Fresh stream headers and allocator cells, predecessor links, packed carrier records/LPs and seal last | Reservation initializes before visibility; exact record/header flushes and LP-before-count ordering remain. Selected closure readback precedes acknowledgment |
| [Retirement](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region/control_retirement.rs#L7) | Retired allocator cells, not zeroing payload; metadata addresses are separate from append tails | Metadata flush/fence before RAM availability. Retry may need fence even when cells already read Retired; retired capacity is not bytes written |
| [Region header](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs#L7331), metadata descriptors/layout storage | Header/table/layout writes are fixed-location metadata writes; bootstrap can initialize many allocator cells | Reopen depends on durable region identity, geometry and layout registry; these costs belong in whole-scenario totals |

[Batch object publication](../../crates/wasmtime/src/runtime/transaction/persist.rs#L3285) already groups bodies before a data flush/fence and groups pending log blocks before an outer flush. Pending chunk/block sets avoid duplicate flush requests within that batch. However each native LP append still has its own entry-before-count flush/fence. Do not describe the batch as one barrier total. Block size is 524,288 bytes; current [data and log flush helpers](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs#L7036) flush whole allocated data spans and whole log blocks.

## Observed costs, before category instrumentation

The [ext4 MVCC physical ledger](gc-evidence/2026-10-27-resume-reuse-ext4-mvcc-physical.json) binds a qualified binary/source set and raw ledger hash. Each case has 40 measured rounds plus one setup GC, array length 4096. The following are **GC-call totals including setup**, not whole-scenario totals. They are already contained in whole-scenario counters; never add the two.

| Backend / live population | Successful mapping bytes / calls | Requested flush bytes | Expanded page bytes / flush calls | Data fences | Backward / nonadjacent transitions |
| --- | ---: | ---: | ---: | ---: | ---: |
| file / 4 | 4,874,626 / 8,381 | 596,988,024 | 617,406,464 / 6,150 | 6,150 | 4,665 / 7,561 |
| file / 8 | 5,162,530 / 10,965 | 936,783,704 | 963,764,224 / 8,414 | 8,414 | 6,446 / 10,145 |
| multi / 4 | 4,958,114 / 9,385 | 668,326,800 | 691,740,672 / 7,026 | 7,105 | 5,261 / 8,502 |
| multi / 8 | 5,288,950 / 12,097 | 1,020,707,024 | 1,050,996,736 / 9,391 | 9,473 | 7,112 / 11,216 |

Whole-scenario mapping bytes respectively are 10,354,370; 23,824,418; 12,621,666; 26,134,646. Those include setup, ordinary publication and reopen-related work. Each case reports 80 reused current certificates: reuse is already implemented, not a proposed optimization. File/4 reports 3,365,472 copied bytes and 39 automatic-forget batches. Copied bytes omit allocator/header/LP/control overhead and therefore cannot stand in for total writes.

The [default ledger](gc-evidence/2026-10-27-resume-reuse-default-physical.json) and [MVCC ledger](gc-evidence/2026-10-27-resume-reuse-mvcc-physical.json) use tmpfs; they demonstrate protocol accounting, not SSD performance. The ext4 run also does not measure device bytes or power-loss behavior. Locality counters compare consecutive writes to each mapping; nonadjacent includes forward gaps and overlap, and is not a random-device-IO count. Physical snapshots miss within-call transient peaks. Timing includes different observer overhead at scenario versus GC-call level; no latency benefit is established here.

## Implemented narrow improvement and remaining opportunities

1. **Replace whole-span flush coverage with actual dirty ranges.** The cited native flush helpers cover 512 KiB per log block and all data-span blocks even for a small record/header change. Track the body, header/link and LP ranges already known by the publisher, then coalesce page ranges before flushing. Preserve all dependency fences and include rollover predecessor headers. This directly targets the observed gap between mapping bytes and repeated flush coverage; it does not establish equivalent device write amplification or a speedup.
2. **Implemented: remove repeated unchanged fresh raw-copy header flushes.** In [gc_reserve_copy_extent](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region/gc_copy.rs#L141), the fresh-allocation branch no longer flushes/fences the header immediately after allocation, and the common post-validation flush/fence now runs only for an existing chunk. Both native allocators already persist the empty header before Active metadata. No persistent write intervenes before the new claim is installed. The initializer-before-Active ordering, claim validation, existing-tail synchronization and copy-completion durability are unchanged. The [actual-file regression](../../crates/wasmtime/src/runtime/vm/memory/tmemory/block_region/gc_copy/tests.rs) checks fresh allocation's two remaining flush/fence pairs, the existing tail's one pair, payload category accounting and reopened metadata/payload integrity.
3. **Batch LP content persistence only at an actual batch boundary.** Batch publication currently invokes a native per-entry flush/fence and later whole-log flushing. A concrete future implementation can write the batch's entries, flush/fence those entries together, then publish the count and final commit with their required durability. Simply removing the per-entry fence from the existing interleaved count path is incorrect. Measure calls and coverage before undertaking this change.

Only item 2 is implemented; items 1 and 3 remain proposals. Sequential payload append remains important; these proposals target metadata/flush work around that existing append path, without a directory, new working-buffer caps or a replacement storage format.

## Measured before/after: fresh-header optimization

Both Profile32 file runs were reported VALID; the focused suite passed **79 tests**. The table sums `gc.application_io.counters` from the two raw ledgers. Scope is population 32, file backend, two measured rounds **plus one setup collection: three collections total**. These are GC-call counters, not whole-scenario totals.

| Successful counter | Before | After | Delta |
| --- | ---: | ---: | ---: |
| Mapping write bytes | 401,338 | 401,338 | 0 |
| Mapping write calls | 1,014 | 1,014 | 0 |
| Flush calls | 799 | 793 | −6 |
| Requested flush bytes | 110,395,264 | 110,395,096 | −168 |
| Expanded page coverage bytes | 112,775,168 | 112,750,592 | −24,576 |
| Data fences | 799 | 793 | −6 |
| RecordAppend bytes | 132,634 | 382,330 | +249,696 |
| Unclassified bytes | 249,696 | 0 | −249,696 |

The category shift is the newly tagged actual raw-copy write primitive, **not additional payload or reduced mapping traffic**. Zero Unclassified applies only to these GC-call totals, not all runtime paths. The flush deltas match removal of two 28-byte header flush/fence pairs per fresh allocation across three collections, with six fewer 4096-byte page coverages. This establishes reduced synchronization requests in this workload, not reduced device bytes or latency. Profiling instrumentation is active; no timing improvement is claimed.

Evidence (temporary local ledgers, identified by content hash):

- Before: `/tmp/transaction-gc-profile-smoke-1.jsonl`, SHA-256 `25f94df3a5dc351b41818f31863f506f0f487c0577d8545bb476b6b26be6332e`.
- After: `/tmp/transaction-gc-profile-smoke-2.jsonl`, SHA-256 `04ae2f4088fa9cfc5cef3fd58292f95c7af9aa597de0d3a69e0d2f51b845c1a3`.

## Measurement limits

Mapping bytes and repeated flush coverage do not measure device traffic. The
category table identifies primitive write sites, not object liveness or pure GC
payload. Zero Unclassified in the three-collection comparison applies only to
its GC-call totals. File creation/truncation and DAX are outside this observer.
Timing from instrumented runs is not used to claim a speedup. The counters have
explicit overflow indicators; class sums are checked independently.

Dirty-range flushing and LP batch persistence are optional future optimizations,
not requirements for the measured fresh-header improvement. They remain
unimplemented in this report.

The older [resource/write ledger](2026-10-26-gc-resource-write-ledger.md) is historical: removed persisted-directory and scratch-index paths are not active costs in this audit.
