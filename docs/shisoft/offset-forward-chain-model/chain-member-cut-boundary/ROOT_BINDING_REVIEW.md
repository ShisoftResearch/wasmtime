# Winning-root binding follow-up

GO for the reviewed exact-winning-root source binding. This supersedes the
specific missing-raw-root-check finding in README.md; it is not a whole-runtime
proof or a claim that this reviewer ran the native suite.

`validate_winning_root_words` runs before the ID/head DFS. For ordinary winners,
it matches logical ID and version, reads the actual framed 16-byte slots, and
checks exact physical membership, current-chain role and cached identity. It
does not demand that a routing alias itself be committed. The subsequent DFS
requires its identity to have a committed current head and validates that head's
application edges. Thus it closes the recorded id-only-root counterexample.

Selection precedence is consistent with native canonical selection:

- `NonobjectMetadata::selected/finish` picks the highest version per key only
  after same-key/version evidence conflicts are rejected by `insert`.
- Selected-control activation builds `recovered.winners` from validated ordinary
  suffix replay; covered old ordinary records are not alternative root sources.
- An ordinary winner must match the already-selected root's logical ID/version.
  A lower ordinary version cannot override a higher carried or physical root.
  Ordinary and carried/physical evidence at the same version conflict upstream;
  the helper's ordinary-first branch does not silently decide that conflict.
- Without a matching ordinary source, matching selected PhysicalRoot slots are
  checked exactly. `include_carried` gives PhysicalRoot precedence over its
  same-key/version logical carried companion.
- Remaining logical carried roots contain identities, not hidden raw words.
  Their IDs feed the committed-current-head DFS. The reviewed global cold-binding
  path refreshes the persistent source, then State obtains a source-admitted
  physical reference; it does not reuse a discarded root raw address. This is
  recovery materialization, not a new ordinary live lookup directory.

Private validated recovery construction, stable pinned backing during planning,
region-local addressing, old application snapshot destruction, exact E inventory,
and the existing authenticated current-source installation remain premises.
No change to interleaved tracing or quiescent physical retirement is required.
No additional protocol variant or TLC rerun was needed: the raw-word branch now
binds the checked membership predicate; logical carried roots materialize a
validated current reference instead of supplying an old raw alias.

Parent reported the consecutive-moving native test passing. This review did
not run Cargo and does not independently attest the full post-patch test suite.
Previous model inputs, logs and receipts are unchanged.

## Reviewed source SHA-256

- `crates/wasmtime/src/runtime/transaction/persist/direct_chain_recovery.rs`: `c0b361fe6a8ec7f0aadbe0fc46198c5054307ba8c288a0aba6229189464e6d9b`
- `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/nonobject_metadata.rs`: `7e1cd4a4e76ccde2b9cc92ff68e7bccfc7c60e314ece51a37e1da30da7ff0f6a`
- `crates/wasmtime/src/runtime/vm/memory/tmemory/recovery/control_activation.rs`: `ad416b8b81d8e1fa4ee70612f54ee48a05f3cded07fe8358e80f961b4d885e12`
- `crates/wasmtime/src/runtime/vm/libcalls.rs`: `4922dd38b058f43c7d56c8f365cf19295d6faad82264e5be5309af75bc99a3d9`
- `crates/wasmtime/src/runtime/transaction/state.rs`: `a68af95a3b9635f3d0d169a03d4a2207302f8267913c71cacea004f4af939b43`
