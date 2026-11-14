# Performance host policy

Use `shisoft@192.168.89.253` (Optane server) for project performance measurements.
The local workstation is noisy and is suitable for builds, smoke/correctness
checks and exploratory diagnostics. Label any local timing result accordingly;
do not use it as the final performance result.

Record the source/compiler/binary hashes, host and placement, storage backend
and actual filesystem/device, raw outputs, oracles and descriptive variability.
Serialize benchmarks and keep builds outside measurement intervals. Bind the
benchmark CPU and RAM to the NUMA node local to the selected Optane device.
Record the SMT sibling and other host activity; do not silently change global
host/security settings to get counters.

Use a fresh owned child under
`/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft` for data. Keep source,
builds and evidence on server NVMe. Preserve pre-existing datasets and jobs.
Confirm effective file DAX when the workload uses this mount. FileBacked on a
DAX filesystem and the native CLWB/SFENCE backend are distinct; state the actual
API exercised. A warm read-path benchmark does not establish media latency or
power-loss durability.

Keep uninstrumented timing, event counting, hardware profiles and standalone
helper kernels separate. Report combined/unresolved work honestly instead of
inventing additive costs for inlined checks. Preserve failed attempts and
exclude multiplexed or lost/throttled profiles from qualified conclusions.
