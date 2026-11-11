#!/usr/bin/env bash
# Run from the controller: ./setup.sh prepare|mount-ro|mount-rw|mount-docker|verify-dax
# No formatting, namespace changes, fstab edits, source transfer, or builds.
set -euo pipefail
mode=${1:-prepare}
case "$mode" in prepare|mount-ro|mount-rw|mount-docker|verify-dax) ;; *) exit 64 ;; esac
ssh -o BatchMode=yes -o ConnectTimeout=15 "${BENCH_HOST:-192.168.89.253}" bash -s -- "$mode" <<'REMOTE'
set -euo pipefail
mode=$1
workspace="$HOME/.cache/wasmtime-gc-comparison"
mountpoint=/mnt/wasmtime-optane-gc
device=/dev/pmem0
expected_uuid=3c9eeb99-3f24-46f3-b5ef-9bb69d7315f0
bench="$mountpoint/wasmtime-gc-comparison-shisoft"

verify_mount() {
    test "$(findmnt -n -T "$mountpoint" -o TARGET)" = "$mountpoint"
    test "$(findmnt -n -T "$mountpoint" -o FSTYPE)" = xfs
    test "$(findmnt -n -T "$mountpoint" -o UUID)" = "$expected_uuid"
}

if [ "$mode" = prepare ]; then
    umask 077
    for path in "$HOME/.cache" "$workspace" "$workspace/src" "$workspace/target"; do
        test ! -L "$path"
        if [ ! -d "$path" ]; then mkdir "$path"; fi
        test -d "$path"
        test -O "$path"
    done
    stat -c '%A %U:%G %n' "$workspace" "$workspace/src" "$workspace/target"
    printf 'NO_SOURCE_TRANSFER_NO_BUILD\n'
    # This validates binding of this short-lived command only; no other process
    # is moved and no benchmark is run.
    numactl --physcpubind=0-7 --membind=0 python3 - <<'PY'
import os
print("binding_smoke_test_allowed_cpus", sorted(os.sched_getaffinity(0)))
PY
    exit 0
fi

if [ "$mode" = mount-docker ]; then
    # A fresh cached utility container only. Override its Jenkins entrypoint and
    # user; enter PID 1's mount/root/cwd namespaces, then run the exact host
    # commands below. No existing container or daemon configuration is changed.
    docker run --rm -i --read-only --network none --pid host --privileged \
        --user 0:0 --pids-limit 64 --memory 128m \
        --entrypoint /usr/bin/nsenter \
        sha256:02d35f095a8157c7dc563489a22d57dd045b0a46c7eb15290385406f43698fd1 \
        --target 1 --mount --root --wd -- /bin/bash -s <<'HOST_ROOT'
set -euo pipefail
device=/dev/pmem0
expected_uuid=3c9eeb99-3f24-46f3-b5ef-9bb69d7315f0
mountpoint=/mnt/wasmtime-optane-gc
bench="$mountpoint/wasmtime-gc-comparison-shisoft"
test "$(id -u)" = 0
test "$(readlink /proc/self/ns/mnt)" = "$(readlink /proc/1/ns/mnt)"
check_device_idle() {
    test "$(blkid -p -s TYPE -o value "$device")" = xfs
    test "$(blkid -p -s UUID -o value "$device")" = "$expected_uuid"
    python3 - <<'CHECK_MOUNTS'
import glob, json, os, subprocess
s = os.stat('/dev/pmem0')
major_minor = '%d:%d' % (os.major(s.st_rdev), os.minor(s.st_rdev))
seen = set()
matches = []
for path in glob.glob('/proc/[0-9]*/mountinfo'):
    try:
        pid = path.split('/')[2]
        namespace = os.readlink('/proc/' + pid + '/ns/mnt')
        if namespace in seen:
            continue
        lines = open(path).read().splitlines()
        seen.add(namespace)
        for line in lines:
            fields = line.split()
            if fields[2] == major_minor:
                matches.append(dict(pid=int(pid), namespace=namespace, mountpoint=fields[4]))
    except (FileNotFoundError, ProcessLookupError):
        continue
print(json.dumps(dict(device='/dev/pmem0', major_minor=major_minor,
                      mount_namespaces_checked=len(seen), matching_mounts=matches)))
if matches:
    raise RuntimeError('pmem0 is already mounted; refuse to alter it')
p = subprocess.run(['fuser', '/dev/pmem0'], capture_output=True, text=True)
print(json.dumps(dict(argv=['fuser', '/dev/pmem0'], returncode=p.returncode,
                      stdout=p.stdout, stderr=p.stderr)))
if p.returncode != 1:
    raise RuntimeError('pmem0 is busy or fuser check failed')
CHECK_MOUNTS
}
check_mount() {
    test "$(findmnt -n -T "$mountpoint" -o TARGET)" = "$mountpoint"
    test "$(findmnt -n -T "$mountpoint" -o FSTYPE)" = xfs
    test "$(findmnt -n -T "$mountpoint" -o UUID)" = "$expected_uuid"
    findmnt -T "$mountpoint" -o TARGET,SOURCE,FSTYPE,OPTIONS,UUID
}
check_device_idle
test ! -L "$mountpoint"
if [ -e "$mountpoint" ]; then
    test -d "$mountpoint"
    test -z "$(find "$mountpoint" -mindepth 1 -maxdepth 1 -print -quit)"
else
    install -d -m 0755 "$mountpoint"
fi
mount -t xfs -o ro,norecovery,dax=always "$device" "$mountpoint"
trap 'umount "$mountpoint"' EXIT
check_mount
xfs_info "$mountpoint"
python3 - <<'INSPECT_ROOT'
import itertools, json, os
print(json.dumps(dict(read_only_root_entries=list(itertools.islice(os.scandir('/mnt/wasmtime-optane-gc'), 20))), default=lambda x: x.name))
INSPECT_ROOT
umount "$mountpoint"
trap - EXIT
check_device_idle
mount -t xfs -o rw,dax=always "$device" "$mountpoint"
check_mount
test ! -e "$bench"
install -d -o 1000 -g 1000 -m 0700 "$bench"
install -d -o 1000 -g 1000 -m 0700 "$bench/tmp"
stat -c '%A %U:%G %n' "$bench" "$bench/tmp"
printf 'HOST_MOUNT_READY_NO_SOURCE_NO_BUILD\n'
HOST_ROOT
fi

if [ "$mode" = mount-ro ] || [ "$mode" = mount-rw ]; then
    # Noninteractive privilege test first: never request a password.
    sudo -n true
    test "$(lsblk -dn -o FSTYPE "$device")" = xfs
    test "$(lsblk -dn -o UUID "$device")" = "$expected_uuid"
    if findmnt -rn -S "$device" >/dev/null; then
        printf 'Device already mounted; refuse to alter an existing mount.\n' >&2
        exit 1
    fi
    test ! -L "$mountpoint"
    if [ -d "$mountpoint" ]; then
        test -z "$(find "$mountpoint" -mindepth 1 -maxdepth 1 -print -quit)"
    else
        sudo -n install -d -m 0755 "$mountpoint"
    fi
    sudo -n mount -t xfs -o ro,norecovery,dax=always "$device" "$mountpoint"
    # Undo only the read-only mount this invocation just created if inspection
    # fails. Never unmount somebody else's existing mount.
    trap 'sudo -n umount "$mountpoint"' EXIT
    verify_mount
    findmnt -T "$mountpoint" -o TARGET,SOURCE,FSTYPE,OPTIONS,UUID
    ls -ld "$mountpoint"
    ls -A "$mountpoint"
    if [ "$mode" = mount-ro ]; then
        trap - EXIT
        printf 'READ_ONLY_MOUNT_LEFT_FOR_INSPECTION\n'
        exit 0
    fi
    sudo -n umount "$mountpoint"
    trap - EXIT
    # Ordinary XFS rw mounting may replay its existing log. No repair/format or
    # namespace operation is performed; writes below stay in our dedicated dir.
    sudo -n mount -t xfs -o rw,dax=always "$device" "$mountpoint"
    verify_mount
    test ! -e "$bench"
    sudo -n install -d -o "$(id -u)" -g "$(id -g)" -m 0700 "$bench"
    mkdir -m 0700 "$bench/tmp"
fi

# Never create the test file on the root NVMe filesystem by accident.
verify_mount
test -d "$bench"
test -O "$bench"
python3 - "$bench" <<'PY'
import ctypes, json, os, struct, sys, tempfile
parent = sys.argv[1]
fd, path = tempfile.mkstemp(prefix=".dax-verification-", dir=parent)
try:
    os.write(fd, b"wasmtime Optane DAX verification\n")
    os.fsync(fd)
    libc = ctypes.CDLL(None, use_errno=True)
    result = ctypes.create_string_buffer(256)
    statx = libc.statx
    statx.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_uint,
                     ctypes.c_void_p]
    statx.restype = ctypes.c_int
    if statx(-100, os.fsencode(path), 0, 0x7ff, ctypes.byref(result)):
        raise OSError(ctypes.get_errno(), "statx")
    raw = result.raw
    attributes = struct.unpack_from("=Q", raw, 8)[0]
    attributes_mask = struct.unpack_from("=Q", raw, 56)[0]
    dax = 0x200000  # STATX_ATTR_DAX from linux/stat.h
    evidence = dict(path=path, attributes=hex(attributes),
                    attributes_mask=hex(attributes_mask),
                    dax_reported=bool(attributes_mask & dax),
                    effective_dax=bool(attributes & dax))
    print(json.dumps(evidence, indent=2))
    if not evidence["dax_reported"] or not evidence["effective_dax"]:
        raise RuntimeError("Effective DAX not verified: do not run Optane comparison")
finally:
    os.close(fd)
    os.unlink(path)
PY
findmnt -T "$bench" -o TARGET,SOURCE,FSTYPE,OPTIONS,UUID
printf 'BENCH_DATA=%s\nTMPDIR=%s/tmp\nBUILD_SRC=%s/src\nBUILD_TARGET=%s/target\n' "$bench" "$bench" "$workspace" "$workspace"
REMOTE
