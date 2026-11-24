# Focused transaction read cost harness

Use the [Optane server protocol](../../../docs/shisoft/direct-offset-read-cost-optane-2026-11-13/PROTOCOL.md) for performance measurements. The local workstation is for exploratory diagnostics and correctness checks; see [MEASUREMENT-POLICY.md](MEASUREMENT-POLICY.md). Server runs use CPU14/NUMA0, separate Optane data, and normal-user perf with user-only callchains.

Standalone harness for baseline `d6ce0f3808`.
It uses the public Store/Module APIs, the dependency versions, features and
release optimization settings of the former offset-chain-comparison harness
(removed on 2026-11-24; the last tree that has it is `0a68873009`), and a checked-in standalone
Cargo.lock. All fixtures are local. No runtime edits are needed for ordinary
runs. The parent experiment owns runtime instrumentation, compilation, perf
collection, machine placement and result analysis.

The executable prepares persistent storage, commits a requested update history,
optionally captures a host alias before those updates, and repeatedly invokes
**one selected export**. Compilation, storage setup, warmup, native oracle
calculation and full graph validation are outside the read interval. No GC phase
is requested; automatic persistent GC is explicitly disabled.

## Build variants

The report records the measured build commands and retained binary hashes.
Run reproduction commands from the frozen repository worktree:

```sh
cargo build --release --locked \
  --manifest-path experiments/transaction-components/offset-read-cost/Cargo.toml
```

A shared `CARGO_TARGET_DIR` is supported; retain a separate binary copy after
each feature build because Cargo overwrites the executable path. Add
`CARGO_PROFILE_RELEASE_DEBUG=line-tables-only` for host source-line sampling;
release defaults remain opt-level=3, lto=false, codegen-units=16. A parent can
supply other profile overrides through Cargo environment variables.

| Runtime | Cargo options |
| --- | --- |
| Offset, single-version | default features |
| Offset, MVCC | `--features mvcc` |
| Table, single-version | `--no-default-features --features table` |
| Table, MVCC | `--no-default-features --features table,mvcc` |

`--features observe` adds `wasmtime/transaction-read-counts`, enabling the
parent's synchronous TLS mechanism counters. `start()` and `finish()` bracket
only the focused loop. Treat these binaries as mechanism diagnostics, and keep
their timings separate from bare binaries. No per-read timer is added.

`--features kernels` adds `wasmtime/transaction-read-cost` for batched native
kernels without TLS counting. Kernel CLI rejects binaries with `observe`.
The bare harness also recognizes `--kernel` but returns a clear feature error.

`--jit-perf true` selects `Config::profiler(ProfilingStrategy::PerfMap)` before
compilation. Unix + std already supports this; the larger Wasmtime `profiling`
feature is unnecessary. JSON reports the expected `/tmp/perf-PID.map` path.
Preserve that map while the process is alive if the perf workflow needs it.
This supplies guest function symbols, not guest source-line debug information.

## CLI

Every option takes a separate value, including booleans (`true` or `false`).
Unknown or duplicate options fail. All paths are passed directly to Rust file
APIs; the harness executes no shell commands.

```sh
BIN=/path/to/variant/wasmtime-offset-read-cost
"$BIN" --data-dir /scratch/new-empty-dir \
  --case scalar_precast --history 64 --parents 16 \
  --iterations 100000 --calls 1000 --temperature warm --warmup-calls 4 \
  --jit-perf true --label offset-single-bare
```

Choose `--calls N` (default 1) **or** `--duration-ms N`. Duration mode checks
elapsed time once per `--batch-calls N` transactions (default 64). It always
completes a batch and may exceed the requested duration by one batch. Fixed-call
mode reads the clock only at the start and end of the batch of all calls. There
are no per-read or per-call timestamp samples. Choose batch size and guest
iterations together to bound duration-mode overshoot.

Defaults are history=0, parents=16, iterations=100000, phase=fresh,
temperature=first, warmup-calls=1, log-blocks=512, host-old-alias=false,
jit-perf=false. History must be 0, 1, 8 or 64; guest iterations are 1..10000000;
parents are 1..16384. `round_robin` requires parents >8.

| Case | Focused work per iteration |
| --- | --- |
| `scalar_precast` | One scalar StructGet; one read cast per transaction |
| `scalar_cast` | One scalar StructGet and one read cast |
| `cold_transactions` | One scalar read per new transaction; requires iterations=1 and temperature=first |
| `alias` | One reference ArrayGet, one reference StructGet, one scalar StructGet; three read casts |
| `host_alias` | One reference StructGet and one scalar StructGet through a pre-update host alias; two casts |
| `round_robin` | One reference ArrayGet and one scalar StructGet across distinct parents; two casts |
| `array_scalar` | One scalar ArrayGet with a valid variable index and one cast |
| `array_large` | One scalar ArrayGet at index zero; one cast per transaction |
| `own_write` | Scalar reads after one staged same-value child write per transaction |
| `volatile` | One scalar StructGet on an object retained only by an ordinary global |
| `empty` | Same scalar rotate/add checksum loop with runtime value, zero gets |

Every iteration computes `sum = rotl64(sum, 7) + value + iteration` modulo 2^64.
The native oracle executes that recurrence outside measurement. The empty
control retains the same recurrence and runtime input as scalar cases, without
inserting a guest host-call or memory operation per iteration. No general claim
about equal optimized machine instruction counts is made. The varying indexed
values in `round_robin` and `array_scalar` have their own exact native oracles.

Each host call to an exported tfunc opens and exits a transaction. The loop's
reported `transaction_calls` is exact. `cold_transactions` describes transaction
boundaries, not cold CPU or OS caches. `first` makes no selected read call before
the gate; setup writes and alias capture may already have touched caches, and
only the first measured call is a first touch. `warm` invokes only the selected
export warmup-calls times before the gate. The graph oracle runs afterwards.
Receiver-cache misses and cast effects must be established using the separate
mechanism counts and source sampling.

Use `--host-old-alias true` to capture/root parent zero before history updates.
`host_alias` requires that flag. The host-root conversion occurs before the
measurement gate. Other selected cases can also retain this root; post-validation
checks that it still reads the expected child value. Host roots do not survive
recovery. Historical MVCC snapshots are omitted: one Store cannot hold
independent overlapping exported tfunc transactions. MVCC runs use current
snapshots; a pre-update host alias is an old reference, not an old snapshot.

`own_write` deliberately commits a same-value write on every measured call and
every warmup call. JSON reports these separately. Its history grows during the
read interval, unlike the read-only cases. Setup history means committed update
count, not an observed physical version-chain length. Updates change the child,
every parent scalar and every scalar-array element; parent child edges are not
rewritten explicitly.

## Large payload certification

```sh
"$BIN" --data-dir /scratch/large-new \
  --case array_large --large-elements 262144 --allocator-block-bytes 524288 \
  --history 64 --iterations 100000 --calls 100 --temperature first
```

A dedicated `$large` pglobal receives a `tarray.new` after graph history setup.
No explicit guest loop seeds it. Default 262144 elements have 5242880 bytes of
encoded value slots (20 bytes per slot), equal to ten 512 KiB reference blocks
before record/header overhead. The scalar values themselves occupy 8 bytes each.
`--large-elements` accepts 1..1000000. `--allocator-block-bytes` defaults to
524288 and is a caller-supplied reference size, not a Store query.
`large_array.payload_blocks_ceil` is the ceiling of encoded slot bytes divided
by that reference size, not a measurement of allocator block placement.

The large receiver is cast once per transaction before the guest loop, and each
iteration reads index zero. No ArrayLen is in that loop. Length, first value and
last value are checked in Wasm and returned length/last value checked natively
**after** the interval. This is a single-version large array, seeded after the
other graph's updates. Mechanism counters/sampling determine whether the first
read performs whole-payload certification. Construction can itself populate
caches, so recovery plus temperature=first is useful for first certification.
There are four declared persistent root slots in every fixture; `$large` is
null except in this case. JSON counts its live object only when present.

## Recovery

```sh
"$BIN" --data-dir /scratch/large-new --phase recover \
  --case array_large --large-elements 262144 --history 64 --parents 16 \
  --iterations 100000 --calls 100 --temperature first
```

Fresh requires an empty directory and never deletes storage. The harness saves
`fixture.json` and exact `fixture.wat`. Recovery reuses existing storage, with a
new Engine/Module/Store, and requires matching source hash, addressing, MVCC,
parents, history and large-array configuration. It runs the same full native and
Wasm oracles after measurement. It does not evict OS caches. Do not run two
harness processes against the same directory. A failed run may leave partial
storage; use a new directory for another fresh run.

## External measurement gates

`--ready-file PATH --go-file PATH` writes setup details/PID to a new ready file,
then polls for go-file existence every 10 ms. Both files must be absent at start;
remove stale files externally before another run. Poll until the ready JSON is
complete before parsing it: file creation precedes its contents. The parent can
attach perf to the ready PID, then create the go file. Gate waits are outside
read timing. Without FIFO control, an attached perf interval can also include
post-read validation unless the parent filters its interval.

For a closer perf interval supply both `--perf-control CTL_FIFO` and
`--perf-ack ACK_FIFO`. The parent creates these with `mkfifo` and starts perf
with `--delay=-1 --control=fifo:CTL_FIFO,ACK_FIFO`. For example, using a parent
supervised command and fresh storage:

```sh
perf stat --delay=-1 --control=fifo:/scratch/ctl,/scratch/ack \
  -e cycles,instructions,branches,branch-misses -- \
  "$BIN" --data-dir /scratch/perf-new --case scalar_precast \
  --iterations 100000 --calls 1000 \
  --perf-control /scratch/ctl --perf-ack /scratch/ack
```

For source sampling, use the parent's perf record options with the same control
arguments. The harness sends `enable\n`, waits for `ack\n`, runs only the chosen
export loop, sends `disable\n`, and waits for another ACK before validating.
Paths stay open throughout that interval. ACK waits are outside read elapsed
and TLS observation. Perf still covers the small timer/counter boundary work;
it does not become a guest-instruction-only interval. On guest error the loop
still attempts TLS finish and perf disable. Linux FIFO I/O is nonblocking; ACK
and go waits have `--gate-timeout-ms` (default 60000). Unexpected ACKs fail.

## Native kernels

```sh
/path/to/kernels-binary --kernel raw_i64 --iterations 10000000 --calls 20
/path/to/kernels-binary --kernel direct_decode --iterations 10000000 --calls 20
```

Names: raw_i64, abi_decode, decoded_projection, table_decode, direct_decode.
Only direct_decode requires offset addressing. The kernel API's internal native
oracle validates its opaque slot inputs and checksum. The harness makes one
unmeasured one-iteration warmup call, then invokes the selected batched kernel
through the same external gates. No Wasm compilation/storage setup occurs.
`kernel_elapsed_ns_sum` adds API-provided times; `read.read_elapsed_ns` is the
outer loop including API and host overhead. Kernel results use `kernel_calls`
and `iterations_per_kernel_call`, not transaction counts. Native kernel timers
are once per batch inside the parent API, never per decoded element.

## JSON contract and validation

One stdout line, schema `offset-read-cost-v1`. Success has ok=true; failure has
ok=false, error, and nonzero exit. Read-only experiments report:

- `setup`: engine/compile/open/seed/history/volatile/native-oracle/warmup times,
  and total_before_gate_ns; all are nanoseconds.
- `gate_wait_ns`, `read.read_elapsed_ns`, and `validation_post_ns` separately.
- `read.transaction_calls`, iterations_per_transaction and total_iterations;
  expected checksum per call, wrapping aggregate checksum and mismatch count.
- `operation_counts.per_transaction` and total: exact executed Wasm operation
  contracts including scalar/reference gets, explicit casts, globals and write.
  StructGet/ArrayGet combine scalar+reference; ArrayLen is zero for all focused
  cases. These are not native machine load counts or implicit runtime accesses.
- `read.mechanism_counts`: null in a bare binary, event/count pairs with observe.
- `fixture`: source FNV-1a64, exact persisted source, history and object/root
  counts. The FNV hash is provenance identification, not a security digest.
- `validation`: full field checks, scalar sums, child-alias identities and GC
  status. Optional host alias and large-array validation also run after timing.

The host loop accumulates a returned checksum and a mismatch count per call;
that small guard is in read_elapsed_ns. Full graph verification and final
mismatch enforcement occur after the timed interval. Reported failed runs must
not be included in cost comparisons. Build validation and live smoke coverage
are owned by the parent; consult its logs for the final tested matrix.


## Recorded 2026-11-13 cost study

The result and all aspect dispositions are in
[the report](../../../docs/shisoft/direct-offset-read-cost-2026-11-13/REPORT.md).
`measure.py` runs separate `timing`, `counts`, `hardware`, `kernels` and
`perturbation` campaigns against the frozen `build-v5/build.json` manifest.
Its defaults identify this study's worktree/cache; set `WASMTIME_READ_COST_ROOT`
and `WASMTIME_READ_COST_CACHE` when relocating. The archived build script and
manifests contain all ten feature variants and exact commands. Do not use an old
manifest with newly rebuilt or edited executables: every execution checks hashes.
The separate snapshot supplement measures genuine registered historical cuts.

Hardware events use three groups (core, memory, cache), each required to report
100% availability. `memory` mode reruns only memory/cache. This study replaced
28 earlier multiplexed six-event memory runs with 56 smaller-group runs;
qualified tables exclude the originals. Flat and stack profiles are separate
cohorts. Profile period is 2,000,003 cycles; raw lost/throttle records are checked.
The driver copies JIT maps/code before enabling perf counters and brackets the
read region through perf's FIFO control/ACK protocol.

```sh
python3 experiments/transaction-components/offset-read-cost/validate.py --self-test
python3 experiments/transaction-components/offset-read-cost/check_fixture.py
python3 experiments/transaction-components/offset-read-cost/summarize.py --self-test
python3 experiments/transaction-components/offset-read-cost/measure.py timing --output /scratch/timing-new
python3 experiments/transaction-components/offset-read-cost/summarize.py /scratch/timing-new --output-dir /scratch/timing-summary-new
```

Counts and kernel timings are diagnostic; never add phase estimates together or
substitute counting-run timings for uninstrumented end-to-end timings. Hardware
counters are perf-reported values; a multiplex flag warns of perf scaling.
