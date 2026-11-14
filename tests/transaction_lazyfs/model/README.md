# LazyFS external failure boundary review

Reviewed Wasmtime 8b6aef9e6315cd143d4213f7606a211eab37a913 and upstream LazyFS
3edad01aa936b81fed9bd64e47e725fc5ef6c977. This model is a transport/protocol gate,
not a proof of Wasmtime recovery or Linux implementation correctness. No runtime
change is proposed here. The four upstream implementation files below were
byte-compared with the pinned raw GitHub sources and matched.

## Primary-source contract

All LazyFS links below are pinned:

* [FUSE callbacks and faults](https://github.com/dsrhaslab/lazyfs/blob/3edad01aa936b81fed9bd64e47e725fc5ef6c977/lazyfs/src/lazyfs.cpp)
* [FIFO parser](https://github.com/dsrhaslab/lazyfs/blob/3edad01aa936b81fed9bd64e47e725fc5ef6c977/lazyfs/src/main.cpp)
* [Cache synchronization](https://github.com/dsrhaslab/lazyfs/blob/3edad01aa936b81fed9bd64e47e725fc5ef6c977/libs/libpcache/src/cache.cpp)
* [Backing writes](https://github.com/dsrhaslab/lazyfs/blob/3edad01aa936b81fed9bd64e47e725fc5ef6c977/libs/libpcache/src/engine/backends/custom/custom_cache.cpp)

`lfs_init` (line 670) sets metadata cache timeouts to zero but does not enable
direct IO. Those timeouts do not disable Linux's data page cache. The
[kernel FUSE I/O documentation](https://docs.kernel.org/filesystems/fuse/fuse-io.html)
describes cached mmap and writeback; ordinary write-through writes and mmap
stores must not be assumed to generate identical callback boundaries.

Wasmtime `block_region.rs` maps FileBacked shared; `flush_bytes` at line 824 calls
`flush_file_backed_mapping` at line 2451, which aligns the range and invokes
`msync(MS_SYNC)`. `fence_data_bytes` at line 872 calls `sync_data`; `fence_all_bytes`
at line 903 calls `sync_all`. Qualify the actual kernel's callback sequence:
MS_SYNC can generate FUSE writes and fsync, and LazyFS fsync persists the whole
cached owner, not just the application's requested msync range. Thus a fence
fault may actually hit a flush, and page/owner co-persistence reduces coverage.

`lfs_fsync` (1551) resets the torn-sequence write counter and pending write, then
calls `sync_owner` for cached owners. `sync_owner` (cache.cpp:355) calls
`sync_pages`; `sync_pages` (custom_cache.cpp:474) uses pwritev and ftruncate, then
close, without a backing fsync. The uncached branch does call fsync/fdatasync.
The authoritative domain in this campaign is therefore host-visible raw backing
bytes after a daemon crash, NOT host power-loss survival. Do not reboot the host
or interpret the underlying kernel cache as another fault layer.

There is no LazyFS fsyncdir override; the inherited FUSE callback pointer is
null. A directory sync may appear successful through FUSE's unsupported-operation
handling, but it does not validate directory durability. Create uses a backing
open immediately. Truncate has mixed behavior: cached extension through zero
writes, cached size changes, and direct ftruncate fallback paths. Namespace
operations and file size are not a complete filesystem crash model. Seed the
baseline outside the fault window, reopen and verify it, and claim only content
failure/recovery of existing files. Creation, rename, directory ordering and
metadata power-loss guarantees remain out of scope.

## Fault semantics and arming

* `clear-cache` takes the cache-command exclusive lock and clears the daemon
  cache. It neither invalidates Linux pages nor stops subsequent writeback.
  Only its completion FIFO emits `finished::clear-cache`. Open its reader before
  waiting for worker readiness: the worker opens the completion FIFO O_WRONLY.
* Dynamic `crash` installs a before/after callback-path-regex SIGKILL. It has no
  occurrence parameter or completion-FIFO acknowledgment. Paths are backing
  paths after the subdir translation. Escape regexes and match the intended file.
* The dynamic crash `VALID` log precedes insertion. With workload parked at GO,
  send one newline-terminated command, await that log, then separately send
  `lazyfs::display-cache-usage` and await its processing log. The single FIFO
  worker has then returned from installation. Only now release GO. A sleep or
  successful FIFO write is insufficient. Keep unrelated users off this mount.
* The parser treats one read as one command and discards the last byte. Never
  batch commands or omit the newline. Keep each command short and written once;
  serialize requests with observed processing boundaries and timeouts.
* Configured clear faults with `crash=true` kill directly instead of running a
  separate clear. Their counter starts at zero; before uses fetch_add's OLD
  value, after loads the incremented value. Consequently occurrence N targets
  before callback N+1 but after callback N. Profile and verify trigger evidence.
* Torn-op counts FUSE write callbacks per file. Selected fragments are pwrite'd
  to backing and the daemon kills itself after the write callback. Prefer exact
  `parts_bytes` matching the observed callback size, or evenly divisible parts:
  the unequal-division implementation adds the remainder to the last selected
  part, not necessarily the final logical part.
* Torn-seq selects writes within groups separated by fsync. A group is counted
  only at its second write; selected first writes are deferred until then.
  `persist=[1]` therefore requires a second callback. Use sorted, unique positive
  indices, one file/fault per run, and prove the selected group was reached.
  MS_SYNC may create one-write groups that never qualify. A missing trigger is
  unavailable coverage, never a passing crash test.

## External cut protocol

1. Use isolated raw backing, mount, FIFO and logs per case. Disable eviction and
   size the daemon cache generously. Verify filesystem type and actual daemon
   PID; run foreground. Seed, verify, and preserve a baseline.
2. Start the real fixture with BACKEND=file, HOLD=1 and an explicit GO gate after
   public storage configuration, before update/GC. Readiness is not commit ACK.
   Arm faults with the barrier above; retain actual trigger and exit evidence.
3. For a controller cut, SIGSTOP the entire workload process group/tree and
   confirm all threads/processes stopped. This stops new userspace work, not
   kernel writeback or already issued FUSE requests. The cut is NOT yet sealed.
4. SIGKILL the actual daemon and reap it. This is the sealing boundary. For an
   automatic fault, verify its trigger and daemon death instead. No sync,
   checkpoint, graceful daemon exit, or unmount while it can service writes.
5. SIGKILL and reap all workload processes. Daemon death must precede application
   teardown. Bound waits; a stuck task or inaccessible mount invalidates the run.
6. Detach/unmount the dead FUSE mount (fusermount -uz if necessary), verify its
   old mount ID is absent and no workload references survive. Hash/stat/copy raw
   backing only after daemon death and workload reaping. Never copy through FUSE.
7. Use a new mount point/connection and fault-free daemon over a disposable copy
   of that raw image, then a fresh recovery process. Preserve the original image
   because recovery may mutate it. A direct raw-path recovery on a separate copy
   is a useful cross-check. No old fd, mapping, cwd or mount namespace is reusable.

SIGBUS/EIO or nonzero workload termination after daemon failure is permitted.
For a seeded update with no observed ACK, successful recovery must yield 41 or
42 for faults within the qualified storage contract. An observed update ACK
requires 42; GC preserves the pre-GC committed value. Recovery errors, hangs,
missing files or a third value are failures, not alternative oracle outcomes.
The existing fixture prints ACK after the guest call and value check, and HOLD
keeps the Store alive. Its single scalar oracle is narrow: it does not establish
full graph consistency, multiple-transaction ordering, or complete GC coverage.

Atomic CPU u64 stores do not establish filesystem power-failure atomicity.
Sector/page-aligned fragments preserving aligned authority words are useful
qualified storage-fault cases. Arbitrary byte cuts through authority words are
adversarial corruption tests unless the FileBacked storage contract explicitly
supports them. Neither successful fsync nor LazyFS establishes a universal
512-byte/4096-byte atomicity guarantee. Always report the assumed unit, actual
callback offsets, persisted fragments, and whether the fault crosses that unit.

## Qualification and negative controls

Before runtime verdicts, independently test known byte patterns through real
MAP_SHARED mappings: unsynced writes must be absent from raw backing after the
cut; MS_SYNC-only, fdatasync-only, and fsync must each produce their expected raw
bytes after daemon death and fresh mount. Include repeated sync with no new
dirty data and a partial-page overwrite beside an unrelated dirty region.
Record callback paths/offsets/sizes and raw hashes. Verify unsynced pwrite loss
separately; do not treat it as proof of mmap coverage.

Demonstrate the clear-cache trap with a preexisting cached mapping: cache clear
alone is not a reliable recovery boundary. Contrast with the fresh-mount path.
For torn faults, independently verify the exact old/new byte mask, not merely
daemon death. Include a deliberately wrong path/unreachable occurrence and
require the harness to reject it as untriggered. A deliberately wrong expected
recovery value must fail. Exercise before/after fsync and post-ACK cuts; after
fsync but before guest ACK can legitimately recover the new value.

## Model and reproducibility

`LazyFSCut.tla` abstracts one overwrite, Linux cache, LazyFS cache, authoritative
backing, an already issued fsync, and ACK. It permits writeback while stopped or
dead and automatic daemon death before the controller stops the workload. It
does not claim that close itself invokes fsync. The AppFirst counterexample
uses an outstanding sync, showing why application death cannot seal the image.
The StaleMount counterexample abstracts reusing a surviving cached mapping;
opening a dead FUSE connection can instead fail with EIO, which is also invalid
recovery. Reaping and mount identity checks are implementation obligations
abstracted by the corresponding completed actions. No liveness proof is claimed.

Run `python3 check.py --jar /absolute/path/tla2tools.jar --evidence /external/cache`.
The runner copies inputs and writes logs, states, hashes, and summary outside the
repository. Safe must pass FrozenBacking, AuthoritativeRead and
AcknowledgedSurvives. StaleMount must violate AuthoritativeRead; ClearLive and
AppFirst must violate FrozenBacking. All three negative traces are required.
Initial TLC 2.19 run explored 48 distinct Safe states (58 generated), depth 9;
all expected counterexamples were found. This supports the protocol ordering;
actual FUSE qualification remains mandatory and belongs to the builder/harness.

`LazyFSArm.tla` separately checks FIFO installation before GO. ArmSafe waits for
the separately sent command's processing log; ArmEarly deliberately releases on
the pre-installation VALID log and must violate ArmedBeforeGo. This abstracts
one serial FIFO worker and assumes no active workload request races installation
at the GO gate. It does not prove upstream C++ data-race freedom or FIFO framing;
the controller must enforce the stated single-writer and message-size rules.
