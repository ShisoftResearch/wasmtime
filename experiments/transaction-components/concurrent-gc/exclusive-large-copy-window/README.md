# Step 10: exclusive large raw-copy window

**GO for Linux FileBackedMemory raw records strictly larger than 32 KiB, with
a logical body-flush work bound of 32 KiB.** No Rust edits or commits were made.
The final run matches 36/36 expectations: nine safe runs, thirteen fault
counterexamples, and fourteen reachability witnesses. See [RESULTS.md](RESULTS.md).

This design accumulates unsynchronized bytes only in the existing shared mmap.
It adds a synchronized-prefix cursor to the existing private reservation, with
no new data Vec, staging buffer, aggregate record, or cross-reservation batch.
It is independent of the small-record aggregate design. DAX, non-Linux file
backends, and raw records of length **at most** 32768 retain their current paths.

The GO is bounded protocol-model evidence and a native correspondence argument,
not a Rust refinement proof or benchmark result. Runtime implementation, native
fault tests, and performance measurement remain outside this task.

## Exact native adapter

Use an explicit backend gate in the shared `raw_copy_methods!` macro. Enable
windowing only for `FileBackedMemoryBlockRegion` on Linux and only when the
reserved raw-record length exceeds 32768. Do not infer eligibility from record
contents or apply the optimization to the DAX invocation of the macro.

Add a byte count such as `synced` to `RawCopyReservation`, initialized to zero.
It means the contiguous prefix of **this reservation** whose requested sync has
returned success. It is not a count of potentially persisted bytes, a raw tail,
or an append/certificate receipt. Keep `written`, `failed`, `finished`, claim
identity, and the preparation guard.

For a large eligible increment:

1. Retain all existing sequential offset, positive length, <=4096-byte, total
   record range, incarnation, generation, terminal-tail, and touched-span checks.
   Compute `end = written + bytes.len()` with the existing checked bounds.
2. Write those same input bytes at the existing destination address. Do not
   recopy old fragments into a staging buffer or rewrite earlier payload bytes.
3. If **`end - synced >= 32768`**, flush exactly 32768 logical bytes beginning at
   **record base + synced**, using checked address arithmetic. This range includes
   earlier dirty increments, not just the most recent write. Advance `synced`
   by 32768 only after the flush returns success. One window per increment is
   sufficient because the input increment is <=4096.
4. Set `written = end` only after the increment's required operations succeed.
   Below the threshold, an increment can return with dirty mmap bytes. That is
   intentional: the destination remains unpublished and the source stays live.
5. Preserve the existing error handler that marks the token failed. Errors after
   a physical write or successful kernel sync can leave bytes persisted, but
   must not acknowledge progress or permit continued use of the poisoned token.

For finish, keep the existing caller-side complete destination readback and
private reservation/proof checks in `finish_in_region`. In native finish, after
checking completeness and validating the full claim, **before the first tail
header mutation**, flush `Length - synced` bytes starting at record base + synced
when this suffix is nonzero. A correctly maintained suffix is strictly smaller
than 32768. Advance `synced` only on success; a failed suffix sync cannot change
the tail. Then execute the existing tail write, tail-header flush, final fence,
slot release, and finish acknowledgement without weakening their order.

The small/raw baseline branch must retain its current per-increment flush and
backend-specific fence. DAX keeps its local flush/fence pairing. Do not add a
suffix resync to those paths. Existing fresh-allocation and existing-tail
reservation header flush/fences also remain intact.

Only successful raw finish can make the destination proof published. Existing
certificate commitment, lost-certificate-ack recovery, installation, and source
retirement/pin checks remain separate. A durable raw tail is never a certificate.

## Bounds and what they mean

Let W = 32768, I = 4096, r = written - synced before an increment, and n be the
original incoming byte count. At a successful call boundary, 0 <= r < W and
1 <= n <= I. Then q = r + n < W + I < 2W. If q >= W, flush W and leave q - W;
otherwise flush nothing and leave q. Both cases leave a residual below W.
The exact-threshold case must flush: using `>` instead of `>=` is a fault.

- Each payload write remains the original n bytes, with end <= reserved length.
  A failure-free completed reservation writes exactly its original payload size.
- Each deferred body sync requests at most W logical bytes; each finish suffix
  is below W. No deferred body flush requires a loop or a record-sized buffer.
- Immediately after copying an increment, before its required sync completes,
  the unsynchronized prefix can reach **36863 bytes**. It is below W only after
  a successful increment returns. The model includes this transient explicitly.
- The mapping helper aligns the start down to the host page boundary. For a
  32768-byte logical flush on 4096-byte pages, the syscall length can be 36863
  and page coverage can be **36864 bytes**. The model witnesses this case.
  Generally coverage is ceil((offset mod page_size + length)/page_size)*page_size;
  a 32 KiB physical-page-work bound is not claimed on any page size.
- The retained header flush and file-wide final fence have their existing
  semantics. The bound is on deferred **body range requests**, not total kernel
  writeback, total finish I/O, fence scope, memory pressure, or elapsed latency.

**No-go if the requirement is interpreted as <=32 KiB of physical page I/O or
<=32 KiB of dirty backlog at every internal instant.** That stronger interpretation
is disproved by concrete witnesses, rather than assumed away.

## Persistence and failure boundaries

The Linux [MS_SYNC contract](https://man7.org/linux/man-pages/man2/msync.2.html)
waits for the requested update to complete. The model treats an acknowledged
body sync as a durable-range guarantee. Dirty mmap bytes may also persist in any
order without an explicit sync. Error/acknowledgement loss may happen before or
after persistence; an error never grants the prefix guarantee to the caller.

Before tail mutation, the old durable tail remains unchanged even if dirty
payload bytes have reached disk. The suffix must be synchronized **before**
touching the header: background persistence of a dirty new header cannot be
undone by deciding not to call its explicit flush.

After tail mutation starts, a failed tail flush/fence may leave a durable new
tail. It is safe only because the entire payload was already synchronized and
read back. It remains an orphan until existing certificate publication/recovery
establishes authority; the source cannot be retired merely because the tail
survived. A lost final-fence acknowledgement still fails raw finish.

Drop poisons/abandons the reservation without I/O. Refresh failure does not
release it. Only successful refresh allows a new claim. Refresh reads the mapped
image: when the **visible** tail advanced, choose a fresh extent; when the tail
is unchanged, the abandoned range may be overwritten. The reuse model retains
old dirty/durable scratch in that case and requires every byte of the new epoch
to be written and synchronized. Original claim/incarnation/generation checks
must still reject stale tokens. Existing reservation header fences are retained.

## Model scope

`LargeCopyWindow.tla` has one mmap image and one durable image, copied/synchronized
cursors, visible/durable tails, token lifecycle, readback, finish acknowledgement,
certificate/installation/source-retirement states, and up to two reservation
epochs. Background persistence is independently enabled per byte and for the
tail, including after errors. Crash discards volatile bytes. There is no new
runtime buffer represented by this model; the separate durable image represents
storage, not a proposed allocation.

Safe cases cover arbitrary 1..2-unit increments with a 3-unit window, one and two
windows, exact multiples, an 8:1 window/increment ratio, two-attempt dirty reuse,
small Linux records, and unchanged DAX/non-Linux operation ordering. Lower-level
DAX hardware behavior is not re-proved: its existing increment fence is retained
as a required event. Source/pin and certificate internals are abstracted; source
retirement is checked against necessary installed-certificate conditions, not
claimed to become authorized solely by raw finish or by this model.

`WindowBounds.tla` exhausts all 32768 possible starting residual byte counts,
increment endpoints {1,4096}, and representative page offsets {0,1,4095}. The
algebra above covers intermediate increments. Safe protocol cases explore all
increments in their smaller finite domains. No liveness or hardware atomicity
proof is claimed. Tail visibility is abstracted as old/new; existing framing,
CRC, allocation, and recovery validation remain prerequisites.

The fault suite removes earlier-prefix coverage, advances synced beyond its
flushed range, flushes the entire crossing backlog, uses a strict threshold,
omits the suffix/readback, ignores finish failure, treats tail as certificate,
retires early, reuses without refresh, permits stale tokens, and extends the
optimization to small or DAX paths. Every fault has its exact expected trace.

## Frozen evidence

[evidence-final/report.json](evidence-final/report.json) is authoritative. It
contains per-case commands, exact expected invariants, state counts, and log
hashes. Complete compressed logs retain all counterexample/witness states.
The executed models/configs/runner, native source snapshots, and TLC jar are
included. `freeze.json` records source hashes, repository HEAD, Java, and tool
identity. `SHA256.json` covers evidence files. `ARCHIVE_SHA256.json` covers the
final models, reports, and evidence; `archive.sha256` identifies the tar archive.

Reproduce from this directory into a fresh owned subdirectory:

```sh
python3 check.py --output evidence-recheck --jar evidence-final/tools/tla2tools.jar
```

Safe cases require exit 0 with a fully drained queue. Fault/witness cases require
exit 12, the exact named invariant, and a multi-state trace. Timeouts or parser
errors never count as matched negative tests. All final source snapshots stayed
unchanged during the final run. No scratch draft directory is part of the final
handoff; this folder can be staged whole.
