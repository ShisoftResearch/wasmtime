# File backend failure tests with LazyFS

This runs the actual Wasmtime FileBacked backend through a real LazyFS FUSE
mount. It exercises mmap writes, MS_SYNC, file fences, committed transactions,
and persistent GC recovery. It does not substitute an in-memory log model.

## Run

Requirements: Linux with usable `/dev/fuse`, `fusermount3`, Python 3.11 or newer,
cmake, a C++17 compiler, dpkg-deb, apt-get download access, and the Rust toolchain
for this checkout. The setup downloads pinned, hash-checked dependencies into
`~/.cache/wasmtime-lazyfs-failures`; it does not install system packages.

From the repository root:

```sh
python3 tests/transaction_lazyfs/setup.py
cargo test --offline --locked -p wasmtime --lib \
  --features transaction-address-offset,transaction-gc-retained \
  cxl_native_guest_fixture --no-run
```

Use the test executable path printed by Cargo as `FIXTURE`. Use the `binary`
path in `~/.cache/wasmtime-lazyfs-failures/build-manifest.json` as `LAZYFS`:

```sh
python3 tests/transaction_lazyfs/qualification.py "$LAZYFS" \
  "$HOME/.cache/wasmtime-lazyfs-failures/my-new-qualification"
python3 tests/transaction_lazyfs/campaign.py --fixture "$FIXTURE" --addressing offset
```

For object-table addressing, build without `transaction-address-offset`, then
run that executable with `--addressing object-table`. The persisted layout is
checked, so accidentally using the same executable for both profiles fails.
`--quick` runs the three acknowledged-cut controls and eight dynamically armed
faults. The full campaign adds selected early/middle/late fsync cuts, two halves
of selected sector-aligned write callbacks, and three successive interruptions
starting from the previous pre-recovery GC crash image.

Each run prints its private evidence directory. It contains configuration,
launch arguments, executable hashes, mount IDs, operation logs, teardown
ordering, raw crash-image hashes, and fresh-process recovery logs. Evidence
stays outside the source tree. A missing trigger, unexpected recovery value,
failed recovery, timeout, or incomplete GC fails the campaign.

## Oracle and failure boundary

The guest seeds a persistent node with 41, creates garbage, then updates the
node to 42. An acknowledged update must recover 42. An unacknowledged update
may recover 41 or 42. GC must preserve 42 and resume to completion; the positive
GC control must reclaim real chunks. This fixture checks one persistent value
and GC completion, not arbitrary graph consistency or every component policy.
These builds use the retained collector, lock-based transactions, and no MVCC.

A controller cut stops every workload thread, kills and reaps the actual
LazyFS daemon, then kills and reaps the workload and detaches the old FUSE
mount. Automatic faults must show an exact operation/timing trigger and the
daemon's own SIGKILL marker. Recovery uses a new daemon, FUSE connection and
process; old mmap pages never count as recovered data. Raw images are copied
only after the cut and preserved before recovery mutates its working copy.

Dynamic rules are armed while the guest waits at an explicit GO gate. A
second FIFO command establishes that installation completed; the first VALID
log alone is too early. Static rules use exact backing paths and compensate
for pinned LazyFS's different before/after occurrence numbering. Successful
torn fragments must match the actual write offset and size. Split boundaries
are aligned to 512 bytes; no universal sector atomicity is inferred.

The primitive qualification separately demonstrates unsynced-data loss,
synced-data survival and the stale-mmap trap: clearing LazyFS's cache does not
clear the kernel's existing mapping. Wrong-path rules are negative controls,
not passing injected crashes. See [model/README.md](model/README.md) for the
pinned source review and TLA+ checks of cut ordering and fault arming.

## Scope

The surviving domain is host-visible raw backing-file content after LazyFS
daemon failure. LazyFS's cached synchronization writes backing bytes without
necessarily syncing the underlying filesystem. Its namespace operations are
eager and it has no fsyncdir callback. Results therefore establish neither
directory durability nor survival of actual host power loss. Kernel mmap
writeback and LazyFS whole-owner synchronization also co-persist writes, so
this is not an enumeration of every hardware persistence ordering.

The [checked-in report](../../docs/shisoft/2026-11-14-lazyfs-file-backend-failures.md)
records exact coverage and excluded harness-development attempts. No production
persistence algorithm is changed by this test harness.
