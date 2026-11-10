# Persistent collector selection and baseline

Checked file storage installs `TransactionComponentConfig::persistent_collector`
before backend setup. The same selection dispatches cold recovery, manual
collection, and automatic maintenance. The convenience create/open APIs use
the compiled default. `RetainedGraph` is the implemented collector. Store
admission, root enumeration, publication, and reclamation remain coordinated
by the runtime. The moving direct-offset build adds the physical reference
transformation after retained tracing or through its explicit relocation call.

The checked `.module` manifest is now version 4. Its recovery tag distinguishes
retained-graph object-table, in-place offset, and moving offset storage. Reopen
compares the tag before opening the backend. The binding covers the lifetime
of the store because a completed cycle can leave reclamation authority in the
log. Version 3 stores require recreation. There is no migration reader.

## Reproduction

The ignored library test `retained_collector_baseline` creates a fresh
256-block file-backed store per trial. It seeds a 4,096-element array and
eight unrooted objects. It runs one interleaved cycle and executes 16
read-only calls or 16 scalar updates during open tracing slices, with three
trials per workload. All configurations start with 12 objects, four of which
are reachable. The two measured builds are single-version and lock-based.

Point `TMPDIR` at an existing directory on the filesystem to measure. Run the
commands serially. Add `--release` for a separately labeled optimized baseline.

```sh
cargo test -p wasmtime --lib -- retained_collector_baseline --ignored --nocapture --test-threads=1
cargo test -p wasmtime --features transaction-address-offset --lib -- retained_collector_baseline --ignored --nocapture --test-threads=1
```

## Measured baseline

Debug test build on an AMD Ryzen 9 9950X3D2 with ext4 on NVMe. Timing
columns are medians of the three per-trial statistics. A transaction p95
is the slowest call in a sample of 16.

| Addressing | Workload | Transaction p50 (ms) | Transaction p95 (ms) | GC step p95 (ms) | Longest exclusive GC step (ms) | Transaction writes (bytes) | GC writes (bytes) | Control retirement (MiB) | Sampled peak occupied (MiB) | Final objects |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Object table | quiet | 0.60 | 1.04 | 2.76 | 33.88 | 0 | 121,490 | 19 | 23.5 | 4 |
| Object table | writes | 13.23 | 14.35 | 2.79 | 56.15 | 5,120 | 125,522 | 35 | 39.5 | 4 |
| Direct offsets | quiet | 0.72 | 5.14 | 4.91 | 31.78 | 0 | 37,318 | 17.5 | 21 | 4 |
| Direct offsets | writes | 33.05 | 37.13 | 4.40 | 58.20 | 1,347,136 | 70,284 | 33.5 | 37 | 12 |

Both quiet cycles collected all eight unrooted objects. The offset write
cycle republished the inventory and retained all eight under the conservative
survivor rule. It still retired superseded physical records.

Write bytes count successful requests to the native file-backed mapping
during measured GC and transaction calls. Control retirement counts the
gross bytes of retired blocks, including reused capacity. Occupancy is
sampled between calls and can miss a within-call peak. The measurement
excludes setup and does not measure device traffic. The full per-trial data
includes final occupancy and call counts. [Raw observations](component-evidence/2026-11-10-collector-baseline.json)

## Verification

| Configuration | Single-version passed | MVCC passed |
| --- | ---: | ---: |
| Object table | 23 | 23 |
| In-place direct offsets | 23 | 23 |
| Moving direct offsets | 33 | 33 |

The 158 selected library tests include profile setup, automatic scheduling,
physical pinning, and interleaved crash recovery. The crash tests open through
the selected component after interrupted tracing, before the closing seal, and
after the seal. Each first presents an incompatible manifest tag, verifies zero
native mapping reads, writes, and fences during refusal, restores the original
manifest, and retries on the same Store.

The scheduler pinning fixture uses a superseded record in offset builds so its
pin guards an actual reclamation candidate. The moving scheduler fault fixture
establishes its initial control authority before injecting a retryable tracing
write failure. The measurement test ran separately in each baseline build.

To repeat the selected suite, pass these filters to `cargo test -p wasmtime --lib`
after `--`. The builds add `transaction-mvcc`, `transaction-address-offset`, or
`transaction-gc-offset-moving` as appropriate.

```text
interleaved_gc_
transaction::components::tests
automatic_gc_
direct_gc_interleaving
moving_offset_gc
```
