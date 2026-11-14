# Local exploratory evidence

The user requested the Optane server as the default performance host after
these local measurements. These results remain exploratory. The server rerun
is recorded separately in [the Optane report](../direct-offset-read-cost-optane-2026-11-13/REPORT.md).

[Raw evidence archive](native-evidence.tar.gz): 33,381,949 bytes.
SHA-256: `22a5383feedb42cc88121ae1eb2a2a0bc22a3036b0b86852042f39e7970c2443`.

The archive contains an `evidence-index.json` with 41,356 file
paths, sizes and SHA-256 digests. [archive-verification.json](archive-verification.json)
records verification of every stored member, including hard-link resolutions.
[verification.json](verification.json) independently revalidates native oracles,
operation denominators, original receipt hashes, all 12 final executable hashes,
420 unmultiplexed hardware-event rows, and 189,955 profile samples.

The archive preserves raw commands, stdout/stderr, perf data, leaf samples,
stacks, raw record checks, JIT maps and tiny machine-code captures/disassembly,
source inventories, lockfile/input snapshots, build logs, scripts, developmental
failures and excluded pilots. `hardware-qualified-v1/provenance.json` identifies
the original 28 multiplexed memory runs that were excluded and their 56
smaller-group replacements. Primary endpoint timings use counting-disabled
binaries. Diagnostic, kernel and hardware timings remain separate.

Native ELF executables and sparse storage images are external; their full bytes
are not in this archive. Final binaries remain under
`/home/shisoft/.cache/wasmtime-offset-read-cost-20261113/build-v5/bin/`
and `snapshot-v1/build-v2/`. Storage images are disposable; exact creation and
oracle commands are preserved. Build output/targets and Python caches are also
excluded. The archive is an evidence bundle, not a self-contained compiler.

Main compile inputs match source tree `ed16ca0ee0a2cc18774887c4924a7c3a4896d219`.
The registered-snapshot supplement was built from
`69536461fd362ea8424bbf4fa213ad33927c1051`; it is integrated on this branch as
`6e49520060` with its standalone lockfile tracked separately.
The parser revision is `048b5f89b4a1801ce24a7c2b470cc15d48d9ec2c`.
The raw build-launch metadata and exact-tree verification receipt both remain
in the bundle; the exact input hash comparison resolves the ACK-fix commit
made during build completion.

Reproduce using the two frozen source commits, sibling parser checkout, recorded
compiler, standalone lockfiles and build commands. The cache-root scripts
`build-v5.py`, `measure-v6.py`, `counts_matched.py`, `qualify_hardware.py`,
`profile_analysis.py`, `make_report.py` and `verify_all.py` preserve the study's
actual orchestration. Their absolute paths describe this workspace; change roots
and generate new manifests rather than relabeling old hashes. Extract the archive
into a separate directory to inspect evidence, without executing scripts blindly.

These measurements are from a warm, file-backed local NVMe mapping on an AMD
workstation. They establish no Optane/PMEM, concurrent-writer, collector-pause,
crash-durability or exact additive phase-cost claim.
