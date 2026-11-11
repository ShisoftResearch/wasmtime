# F validation gate addendum: stream eligibility

2026-11-11 source clarification. This supplements the frozen
`F-VALIDATION-GATES.md` without rewriting its original evidence hash.

No-C `NonobjectMetadata::scan_untrimmed_streams` filters with
`is_application_log_stream` **before** typed root/size normalization. Selected-C
typed metadata scans and ordinary activation replay likewise use application
streams. Carried roots/sizes enter separately through the validated selected
bundle, once for the cohort.

No-C `replay_stream` processes a broader set: physical GC_COPY and `0x1fff_fffe`
logs are included. Its ResidentWinnerBuilder receives every committed TObjectPub
in those streams. However, its generic body-header fallback skips object and
root/size domains regardless of stream eligibility.

Consequently a committed root/size publication on one of those reserved streams
participates in generic winner/duplicate checks, but is **not** a typed root/size
body candidate and does **not** trigger the generic fallback body validator.
An unconditional typed normalization of Boyle's all-publications feed would
strengthen the old behavior without authorization. Gate typed admission on the
authenticated origin's stream, validated to match the enclosing cursor stream.
Keep generic duplicate admission independent; keep the no-C fallback predicate
exactly nonobject/non-root/non-size. Do not invent a reserved-root rejection.

Source anchors: `recovery/nonobject_metadata.rs::scan_untrimmed_streams` and
`scan_inner`; `recovery/control_activation.rs::recover_selected`; and
`recovery.rs::replay_stream`. Boyle, Popper and parent received this clarification.
No native changes or tests were performed in this audit.

## Reserved-stream object provenance

This rule concerns TStruct/TArray, separately from the root/size rule above.
`recover_relocations` filters to application streams before `capture_copy_origins`.
No-C ordinary `replay_stream` nevertheless sends a reserved-stream object entry
through `RelocationIndex::redirect_metadata`. That function requires a regional
canonical application origin for the same object/version and equality of the
entire log entry. It does not compare the reserved replay position/publication
identity. An orphan reserved object fails; an exact entry duplicate can pass.

The staged reader must not mint new ordinary origins from reserved-stream object
entries. It may hold those entries privately until every application stream has
been scanned, then check them against the regional ordinary-origin map. A carried
candidate alone is not that map. If a relocation chain exists, preserve its
original-entry/kind checks and replacement block/offset/generation redirection
before generic winner admission. Generic equality retains the original physical
origin as well as the redirected winner. Selected-C ordinary replay excludes
these reserved streams. Do not replace these rules with blanket rejection.
