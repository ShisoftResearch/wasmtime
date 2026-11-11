# Optane GC comparison host setup

Setup completed 2026-11-11 on `shisoft@192.168.89.253` (`shisoft-selene`).
The existing `/dev/pmem0` XFS filesystem is mounted with effective file DAX.
No source transfer, builds, tests, or benchmarks were performed by the setup
worker. The parent subsequently began transferring committed source `8795edc61a`.

## Ready paths and placement

| Purpose | Remote path |
| --- | --- |
| Optane mount | `/mnt/wasmtime-optane-gc` |
| Isolated benchmark data | `/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft` |
| Benchmark `TMPDIR` | `/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft/tmp` |
| Build source | `/home/shisoft/.cache/wasmtime-gc-comparison/src` |
| Build target | `/home/shisoft/.cache/wasmtime-gc-comparison/target` |

The workspace, source/target directories, data directory and `tmp` are owned by
`shisoft:shisoft` and mode `0700`. Source and target were empty at setup
verification; later transfer/build activity belongs to the parent. Source and
build outputs are on root ext4/NVMe. Only benchmark data and benchmark temporary
files should use Optane. No existing data under `wasmtime-dcpmm` was modified or
used; that directory is excluded from this work.

`pmem0` is `namespace0.0`, fsdax, approximately 496 GiB, NUMA node 0,
filesystem UUID `3c9eeb99-3f24-46f3-b5ef-9bb69d7315f0`. It has about 490G free.
The final mount is XFS with `rw,relatime,attr2,dax=always,inode64,logbufs=8,logbsize=32k,noquota`.
`pmem1` / `namespace1.0` is a separate approximately 496 GiB XFS fsdax namespace
on NUMA node 1 and remains unmounted. Its UUID is
`c3def8f7-c27d-41ff-947a-78c98d9e54fc`. No devdax devices were active in the
`daxctl` or sysfs inventory. Neither namespace was reformatted or reconfigured.

## DAX evidence and its limit

A new file created and fsynced by unprivileged `shisoft` inside the isolated
benchmark directory reported:

```text
statx attributes      = 0x200000
statx attributes_mask = 0x203070
STATX_ATTR_DAX        = 0x00200000
DAX reported         = true
Effective file DAX   = true
```

The file was deleted after verification. The statx flag value was checked against
the host's `/usr/include/linux/stat.h`. A negative-control file on root NVMe
correctly reported DAX supported in the attributes mask but not active. Namespace
mode and block queue DAX support were also recorded, but are not substituted for
the effective file attribute.

This verifies fsdax placement. It does **not** prove that checked public
`FileBacked` storage selects the native `DaxPmem` backend or executes its explicit
CLWB/CLFLUSH persistence primitives. That public adapter does not advertise
`DaxPmem`. Real-PMem backend qualification is a separate follow-up protocol and
was not executed during setup.

## Exact setup and reproduction

`setup.sh` contains the executed SSH, Docker/nsenter, mount, directory ownership,
and statx commands. `mount-docker.raw.json` contains the exact local invocation,
exit code, and complete stdout/stderr. The setup invocation was:

```sh
bash experiments/transaction-components/concurrent-gc/reference-gc/remote-setup/setup.sh prepare
bash experiments/transaction-components/concurrent-gc/reference-gc/remote-setup/setup.sh mount-docker
```

The first command created the private empty build directories and checked a
short-lived `numactl --physcpubind=0-7 --membind=0` command. It moved no other
process. Ordinary `sudo -n true` and `sudo -n -l` both failed with a password
requirement; the attempted `mount-ro` mode stopped at that privilege check,
before creating a mountpoint or mounting anything. No password was requested.

The authorized alternative used the working rootful Docker daemon, with a fresh
`--rm --read-only --network none --pid host --privileged --user 0:0` utility
container. Its entrypoint was overridden to `/usr/bin/nsenter`, targeting PID 1's
mount/root/cwd. It used the already cached image ID
`sha256:02d35f095a8157c7dc563489a22d57dd045b0a46c7eb15290385406f43698fd1`;
no image was pulled. The existing healthy Jenkins container was neither entered,
stopped, restarted, nor reconfigured. Final Docker inspection shows only that
original container, with both utility containers removed.

Immediately before each mount, root `blkid -p` checked the actual XFS type and
exact UUID. All 13 observed process mount namespaces had no mount of device
`259:7`, and `fuser /dev/pmem0` returned no users. A fresh dedicated mountpoint
was then used:

1. Mount `ro,norecovery,dax=always`, verify source/type/UUID, inspect XFS metadata
   and at most 20 root entries. The only existing root entry was `wasmtime-dcpmm`.
2. Unmount only that setup-created read-only mount.
3. Repeat UUID, namespace-mount and device-user checks.
4. Mount `rw,dax=always` and create only the new benchmark directory and `tmp`.
5. Verify effective DAX on an unprivileged test file, then delete that file.

Normal rw XFS mounting may replay its existing journal. No repair tool, format,
namespace operation, fstab change, daemon configuration change, or reboot was
performed. The mount is intentionally left available for the comparison.
`setup.sh mount-docker` refuses to alter an already mounted device or overwrite
an existing benchmark directory; it is not an idempotent remount command.
For a non-mutating mount check plus a fresh private DAX test file, use:

```sh
bash experiments/transaction-components/concurrent-gc/reference-gc/remote-setup/setup.sh verify-dax
```

## CPU, memory and toolchain recommendation

The host has two Xeon Platinum 8276M sockets, 28 physical cores per socket and
SMT2: 112 logical CPUs. OS-visible RAM is approximately 172.5 GiB. Node 0 owns
CPUs `0-27,56-83`; node 1 owns `28-55,84-111`. Keep every collector on the same
resource budget and storage locality, for example:

```text
numactl --physcpubind=0-7 --membind=0
TMPDIR=/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft/tmp
```

These are eight distinct physical cores local to `pmem0`, without SMT siblings.
The binding smoke check succeeded. Namespace `target_node` values 2/3 are not
usable online DRAM nodes; bind memory to 0/1 instead. A separate node-1 experiment
could use CPUs `28-35`, memory node 1, and `pmem1`, but it must be labeled separately.
No affinity or global governor of an existing workload was changed. The governor
remains `schedutil`. Check contemporaneous load before measurements, run the three
collectors serially with identical settings, and retain process-thread observer
overhead in the comparison metadata. `perf_event_paranoid=4` may restrict
unprivileged counters; no perf policy was changed.

Remote tools: Rust `1.98.0-nightly` (`c397dae80`, 2026-07-02), Cargo
`1.98.0-nightly`, LLVM 22.1.8, GCC 13.3, glibc 2.39, CMake 3.28.3, Make 4.3,
pkg-config 1.8.1, OpenSSL 3.0.13, ndctl/daxctl 77, numactl 2.0.18, perf 6.8.12,
and xfs_io 6.6.0. Clang, lld and Ninja were not found; libpmem pkg-config metadata
was absent. No dependency or compiler was installed. The declared repository
MSRV is 1.96.0; this alone does not establish actual build compatibility. Local
qualification used Rust `1.100.0-nightly` (`5db7f4be8`, 2026-09-01), LLVM 23.1.0.
The parent should record the exact chosen remote toolchain and avoid mixing
binaries/toolchains between collector measurements.

## Evidence

`inventory.json` summarizes final state and hashes the underlying setup script
and raw evidence. `inventory.raw.json` retains initial namespace, mount, fstab,
NUMA and tool inventory; process command arguments are intentionally omitted from
retained process output. `prepare.raw.json` and `mount-ro.raw.json` preserve the
initial preparation and blocked sudo attempt. Docker inspection, utility probe,
actual mount and final verification each have raw JSON records and stdin logs.
The first verification Python probe had a syntax error before remote actions;
its stderr is retained, and the corrected v2 probe succeeded. No raw failure log
has been relabeled as a passing run. These artifacts contain setup evidence only,
not GC benchmark measurements.
