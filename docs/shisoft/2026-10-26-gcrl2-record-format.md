# GCRL2 copy-certificate representation

Status: isolated codec and validation, not yet wired into publication/recovery.
The final runtime will use only the new format. There is no GCRL1 fallback,
legacy-directory reader or migration requirement. The old runtime path remains
unfinished replacement work, not an intended supported mode.

The fixed little-endian payload is 264 bytes inside the existing checksummed,
committed GC-record envelope. Decoding this payload does **not** establish that
an application publication or GC decision committed. A raw copy or a valid
checksum alone is never recovery authority.

| Offset | Bytes | Meaning |
| --- | --- | --- |
| 0 | 8 | `GCRL2` and three zero reserved bytes |
| 8 | 8 | Nonzero certificate serial |
| 16 | 8 | GC epoch |
| 24 | 8 | Predecessor certificate serial; zero means ordinary origin |
| 32 | 4 | Logical object kind: TStruct or TArray |
| 36 | 4 | Zero reserved bytes |
| 40 | 4 | Original application stream |
| 44 | 4 | Original stream-scoped transaction ID |
| 48 | 4 | Original final-LP block |
| 52 | 4 | Original final-LP generation |
| 56 | 4 | Original final-LP block sequence |
| 60 | 4 | Original final-LP entry |
| 64 | 8 | Publication ordinal within original transaction |
| 72 | 64 | Original object record reference |
| 136 | 64 | Expected current object record reference |
| 200 | 64 | Replacement object record reference |

The existing 64-byte object reference carries storage incarnation, region,
chunk/block/generation/offset/length, ObjectId, logical version, layout and raw
record checksum. The origin remains unchanged across successive physical moves.
Its old addresses become identity; decoding requires neither origin storage nor
predecessor certificate bytes. Nonzero predecessor serials must precede the new
serial. A first certificate must start at the original source. Copies preserve
incarnation, region, logical identity, version, layout, length and checksum.

Validation rejects wrong length, unsupported magic, nonzero reserved bytes,
invalid transaction IDs/kinds/serial order, and altered logical identities.
This initial codec inherits the existing reference's 64-KiB copy limit; lifting
that limit remains required by the completion plan.

## Required caller obligations

Before publication, establish that the exact expected source has an ordinary
committed origin or a committed predecessor certificate. Compare the complete
canonical origin and expected source under exclusive maintenance, preserve the
kind, verify all destination bytes/header/layout, and flush the destination
before publishing the certificate's GC LP. A serial comparison alone does not
prove the predecessor exists or is the current winner.

Recovery must establish the GC envelope's commit, stream/region/incarnation and
ordering before accepting the payload. Validate kind/content against the selected
body, detect retained forks and distinct ordinary equal-version origins, and
perform root-graph liveness selection before reading missing unreachable bodies.
A supported kind changed from struct to array cannot be detected by the standalone
codec without a body or predecessor: this remains a mandatory caller check.
The envelope checksum protects certificate bytes; the raw record checksum is
integrity evidence, not a cryptographic identity or commit proof.

The final protocol still needs a checked serial allocation/recovery rule,
provenance propagation through ordinary commits and resident winners, exact
lost-ack resolution, class-aware prefix receipts, and independent control-log
rollover. This codec authorizes none of those operations by itself.
