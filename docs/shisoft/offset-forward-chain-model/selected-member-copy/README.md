# Copying committed selected members after ordinary LP retirement

**Bounded design GO: add explicit selected-member authority for E-only moving
copies.** An exact selected committed ChainMember can authorize copying that
node's own payload. It does not become an ordinary LP, authorize siblings with
an equal publication key, establish current-head selection, or authorize copying
an aborted routing payload. The native integration is not implemented by this
reviewer and is not certified by these TLC results.

The previous moving model assumed source-copy authority; the checkpoint model
preserved exact membership. Neither explicitly composed copying from that
membership through another seal, carry, reclamation and second move. This model
supplies that bounded composition. No previous model receipt was changed.

## Minimal native contract / handoff to Gibbs

Keep `GcCopyContext` and ordinary `GcPublicationOrigin` semantics unchanged.
Change moving descriptors to an explicit tagged authority:

```rust
enum DirectMoveSourceAuthority {
    Ordinary(GcPublicationOrigin),
    SelectedCommittedMember {
        batch: ControlBatchId,
        member: ChainMember,
    },
}
```

For the new variant initially require `roles == MOVE_RETAINED_E` (no CURRENT
bit, including no combined CURRENT|E role). Current and shared current/E copies
keep the existing ordinary-origin path. This restriction is a subset of the
model's source-capability rule; the model checks selected-member authority for
both E and current sources, while separately requiring the correct selected
role source. Existing ordinary current-copy correctness is a composition premise.

A source capability must be constructed from the **currently validated selected
bundle**, under existing source pins and quiescent movement admission:

1. Find an exact member with `member.reference == expected`. Do not match only
   object/version, publication key, or checksum alone. Require `member.committed`.
2. Validate scope/backing, physical generation, full immutable source reference,
   kind/layout, footer publication key/timestamp/predecessor and source checksum.
   Record the current selected batch ID. A decoded struct or caller boolean is
   not this capability. Require exact frozen-E inventory membership separately;
   membership by itself does not assign a current/E role.
3. Read/normalize/copy the source's own payload using the existing graph proof.
   Preserve object/version/layout, scalar values/logical child identities,
   original transaction key and visibility timestamp. Only already-authorized
   normalization may rewrite physical child words and set predecessor zero.
   Allocate a fresh auxiliary cell excluded from the immutable digest.
4. Before selecting the new seal, compare output against the admitted source and
   semantic digest. Require all output bundles durable. Include the move record,
   exact destination committed ChainMember with detached-E role, and E rebind in
   the same selected checkpoint. Keep source/control inputs until that seal and
   required installations authorize retirement.
5. Cold admission validates the selected seal's closed outputs, exact destination
   reference/checksum/metadata/digest, committed member outcome/key/stamp, scope,
   and E role. It must not reread a retired source or require its original LP.
   The embedded source member and parent batch are carried provenance; the
   producer's checked transition and selected complete seal are the authority.
   A bare older batch ID or an arbitrary embedded committed boolean proves nothing.

For a **second move**, derive a fresh SelectedCommittedMember capability from the
current selected checkpoint's exact destination member. New normalized captures
already emit these destination ChainMembers. Thus the new record names the
immediate selected batch and exact current source; it need not recursively load
older controls or inherit an obsolete source reference. A nonmoving/forget-only
checkpoint carries unchanged move facts and exact members. Its new selected
bundle can then issue the next fresh capability. Do not rewrite an old descriptor's
provenance in place during an unchanged carry.

If a prior selected moving witness is consulted, its exact replacement/kind and
selected batch must match; use its current destination ChainMember for the fresh
capability. Do not treat the witness's original `expected` address as the new
source. Missing or conflicting member authority is an error, not a reason to
fabricate an ordinary origin or suppress a provenance error.

### Agreed tagged wire contract

Use strict tag-dependent lengths with new `GCMV0003` framing; no backward
compatibility is required. Common magic/kind/roles/epoch = 24 bytes, followed by
authority tag u32 and reserved-zero u32 = 8. Ordinary authority is the existing
96-byte origin; SelectedCommittedMember authority is 36-byte ControlBatchId plus
104-byte ChainMember = 140. Common expected reference = 64, replacement reference
= 64 and semantic digest = 32 follow the authority. Therefore total encoded sizes
are **288 bytes Ordinary** and **332 bytes SelectedCommittedMember**. No union
padding is needed. These are wire sizes, not Rust enum layout sizes.

Decode must reject unknown tags, nonzero reserved fields, truncation, trailing
bytes, and a length inconsistent with the selected tag. Retain the common expected
reference and require equality with the embedded selected member's reference.
The tag, authority and all common fields are part of the canonical carrier bytes
covered by existing control framing/hash validation. This encoding refinement
changes no modeled authority or ordering transition and needs no TLC rerun.

There is an external size consumer: `gc_control/ranged.rs::fixed_payload_limit`
currently uses `DirectMoveRecord::ENCODED_LEN`. Its check is an upper bound before
calling the synchronous codec, so update it to a maximum encoded length of 332
(or an equivalent bounded tagged-frame reader); leave exact 288/332 enforcement
to the codec. `ControlPayload::encoded_len` and `encode_into` already use the
record's actual encoded bytes. Do not retain a fixed 280/288-byte ranged limit
that silently rejects valid selected-member descriptors. The old fixed 336-byte
proposal is superseded by this tag-dependent contract.

### Source integration points and limits

- `state/direct_moving_gc.rs`: replace `.origin`-only preparation for E sources;
  do not use a catch-all fallback that hides ordinary provenance conflicts.
- `persist/direct_move.rs::PreparedDirectMoveBatch`: branch source validation by
  authority; fresh selected capability must match the actual predecessor bundle.
  Preserve all current-directory and frozen-E role/graph comparisons.
- `recovery/control/semantic/direct_move.rs`: ordinary branch retains ordinary
  origin checks; member branch validates the selected closed output contract
  above. Unchanged carried moves may name older provenance batches; distinguish
  carrying a checked descriptor from preparing a fresh move.
- `semantic.rs` member-coverage checks and `object_metadata/direct_chain.rs` must
  obtain transaction identity from the authority variant. Never synthesize LP
  coordinates, ordinal, or a `GcPublicationOrigin` for the member branch.
- **E-only moves do become ObjectCandidates.** `control_activation.rs` and
  `retained/snapshot.rs` call `ObjectCandidate::from_moving` for them;
  `is_current_role` filters current selection later. `relocations.rs::join` and
  direct-chain/retained provenance adapters therefore still need enum-aware
  handling. Existing current candidates can retain the ordinary-proof path.
  Exact duplicate selected evidence is idempotent; conflicting same-version
  evidence must remain fail-closed unless an explicit validated lineage join
  applies. Comparing original ordinary-origin fields is invalid for the new
  variant. This model does not prove the complete native candidate reducer.

The smallest safe implementation renews provenance through each selected exact
member instead of designing a new recursive ordinary-origin substitute. A
subsequent requirement to authorize CURRENT copies solely from member evidence
would need a separate implementation review; it is not part of this E-only GO.

I have no direct agent-message tool in this session. This section is the concrete
Gibbs handoff through the parent; no claim is made that a separate message was sent.

## Model

Initial selected control 1 certifies committed E payload 10/stamp 1, committed
current payload 30/stamp 3, and an aborted routing node. An unselected node has
the E node's publication key but different bytes. Ordinary LP authority is
explicitly removed before any copy. Plans retain exact source membership and
batch identity; durable body writes and seal selection are separate actions.

Two moves create controls 2 and 3, with an optional unchanged carry yielding
controls 2, 3 (carry), and 4 (second move). Old controls and source bodies may be
retired, original slots reused at a new generation, and recovery may occur twice.
E and current observations remain distinct. The carry witness reaches control 4
with only control 4 retained, both prior source pairs retired, and recovery after
the second move. The two-recovery witness observes recovery at both copy stages.

The model's semantic tuple is own payload, original key and timestamp. Exact
source reference/generation and committed outcome are checked separately. The
selected seal is an atomic durable authority transition; body copying is abstract
and deterministic, not a byte/CRC/power-cut implementation proof. Parent closure,
source digest validation, actual allocator issuance, graph edge normalization,
RAM fixups, full source pinning and durable flush/fence ordering come from the
existing source contracts and earlier models. The model is finite and proves
no unbounded liveness or hostile-writer authenticity property.

## Related read-only source reviews

The root-validation BTreeMaps are ephemeral recovery catalogs. Canonical resident
winner reduction rejects same-version conflicts, and selected payload-key closure
establishes physical-root uniqueness. Under these existing private-construction
premises, replacing repeated finds with exact keyed lookups preserves precedence.
No durable or ordinary live lookup directory is introduced.

The narrow installed-moving-retirement resume predicate may also admit an
I/O-interrupted cursor, not only source-pin backpressure. The existing
`retire_control_history_step` validates owner identity and uninterrupted
PreparationExclusion. With a retained pending token it skips general inventory
reconstruction and stabilizes only the same already-authorized extent, then
finishes the token committed/rejected. Without a pending token it revalidates
the selected envelope before new retirement work. Resumption must retain cursor,
topology and native claim, reacquire GC/MVCC/sole-Store guards, keep applications
closed, and never repeat movement or clear latches before completion. This is
an existing retirement protocol binding, not a new guessed publication outcome.
The model abstracts retirement atomically and does not claim to prove the
backend's interrupted-write stabilization implementation.

## Evidence and scope

No runtime source edits or Cargo tests were performed by this reviewer. Native
suite status remains the parent's report. The final receipt is authoritative;
archived failed iterations are retained rather than relabeled as passes.

## Actual final TLC results

All 17 expected outcomes matched.

| Case | Exit | Generated | Distinct | Queue | Result |
| --- | ---: | ---: | ---: | ---: | --- |
| [mutant-E-to-current](mutant-E-to-current.log) | 12 | 4 | 4 | 1 | RoleAuthority |
| [mutant-aborted-copy](mutant-aborted-copy.log) | 12 | 5 | 5 | 2 | CommittedCopyOnly |
| [mutant-change-payload](mutant-change-payload.log) | 12 | 9 | 9 | 4 | CopySemantics |
| [mutant-fake-ordinary](mutant-fake-ordinary.log) | 12 | 4 | 4 | 1 | NoFakeOrdinary |
| [mutant-key-is-proof](mutant-key-is-proof.log) | 12 | 5 | 5 | 2 | ExactSource |
| [mutant-omit-E-member](mutant-omit-E-member.log) | 12 | 42 | 28 | 6 | SelectedClosure |
| [mutant-retire-before-seal](mutant-retire-before-seal.log) | 12 | 3 | 3 | 1 | SelectedClosure |
| [mutant-reuse-selected](mutant-reuse-selected.log) | 12 | 88 | 57 | 16 | SelectedClosure |
| [mutant-seal-before-body](mutant-seal-before-body.log) | 12 | 19 | 15 | 6 | SelectedClosure |
| [mutant-stale-control](mutant-stale-control.log) | 12 | 85 | 54 | 13 | ExactSource |
| [safe](safe.log) | 0 | 2359 | 970 | 0 | safe, exhausted |
| [witness-E-copy-without-LP](witness-E-copy-without-LP.log) | 12 | 42 | 28 | 6 | WitnessAbsent |
| [witness-carry-copy-recover](witness-carry-copy-recover.log) | 12 | 1430 | 656 | 133 | WitnessAbsent |
| [witness-copy-twice-retire-recover](witness-copy-twice-retire-recover.log) | 12 | 953 | 472 | 122 | WitnessAbsent |
| [witness-retire-recover](witness-retire-recover.log) | 12 | 133 | 84 | 25 | WitnessAbsent |
| [witness-reuse-original](witness-reuse-original.log) | 12 | 957 | 475 | 122 | WitnessAbsent |
| [witness-two-recoveries](witness-two-recoveries.log) | 12 | 1804 | 803 | 121 | WitnessAbsent |

Run `python3 run.py` from this directory. `receipt.json` records exact Java/TLC
commands, hashes of model/config/runner/logs/jar, raw exits and state counts.
Witnesses deliberately fail `WitnessAbsent` with exit 12; these are reachability
receipts, not safe runs. Java was OpenJDK 25.0.5.0.3; TLC version 2.19.

`iterations/01-parse-error` preserves the initial conjunction/disjunction parse
error (exit 150). `02-action-quantifier-error` preserves an unparenthesized
existential guard that left the next state unspecified (exit 75, except the
independently reached early-retirement mutant). `03-two-moves` is the successful
365-state predecessor without the explicit unchanged-carry action. Final inputs
add carry and prior-control forgetting and rerun all cases. Generated state
binaries were removed; all iteration inputs, receipts and logs remain.
