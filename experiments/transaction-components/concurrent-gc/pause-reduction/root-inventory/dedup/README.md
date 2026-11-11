# Exact-successful-handle memoization

GO for an original-order, call-local BTreeSet<TransactionRefBits> containing
only raw handles that have successfully resolved AND normalized. NO-GO for
unconditional sort_unstable/dedup of the raw input under today's best-effort
lookup semantics. This lane made no native edit, Cargo run or commit.

## Exact native patch contract

In TransactionState::durable_persistent_gc_with_collector, immediately before
the existing collector_handles loop, create a local successful set. Keep the
input vector and iteration order. For each raw handle:

```rust
if successfully_normalized.contains(&handle) {
    continue;
}
if let Some(object) = self.known_object_id_for_transaction_ref_handle(objects, handle) {
    let canonical = objects.transaction_ref_handle_for_object_id(object)?;
    collector_handles.push(canonical);
    successfully_normalized.insert(handle);
}
```

Use BTreeSet<TransactionRefBits> without masking, truncating, decoding, or
canonicalizing its key. A None result must not enter the set. A normalization
error must leave through the existing ? path before insertion. The set must not
outlive this invocation. Do not modify actual slot enumeration, registry,
permission/source admission, or slot repair. Two different full raw words are
independent keys, even if they resolve to one object. Neither collector nor
addressing mode needs a broader interface.

## Native source audit

state.rs known_object_id_for_transaction_ref_handle calls the fallible object
resolver and erases every error with .ok(). In offset mode, that resolver obtains
runtime user admission and a direct source lease before authenticating physical
metadata/header/extent. persist/direct_address.rs::read_absolute authenticates
the backing key then reads mapped bytes. block_region.rs::
file_storage_coordination_key calls File::metadata on Unix: mmap use does not
make the complete path infallible. Permits and source lease acquisition also
return Result. No native contract makes all repeated None outcomes identical.
Thus dropping raw duplicates before lookup can lose a later successful retry.
Existing mapping fault injection has write/flush/fence hooks rather than a read
hook, but that does not justify assuming an infallible resolver.

object_table.rs::transaction_ref_handle_for_object_id is not pure: it refreshes
the shared directory/layout/slot and can allocate an internal u32 handle. An
already successful canonical conversion is idempotent at the supported
quiescent sole-Store boundary. Existing associations are not remapped. An
unknown volatile raw token may become an internal alias during normalization;
that alias names an object already normalized/rooted, so cannot add a new object
obligation. Keeping original order avoids changing first-use assignment order.

The normalization loop precedes the later GC barrier. Its stable successful
identity is justified by exclusive Store execution, the existing storage owner
and source/admission protections, not by claiming that later barrier already
holds. No application mutation, relocation, retirement/reuse or independent
supported writer may change a successfully resolved identity inside this call.
No persistent source lease is cached by this change. Each first successful raw
key still takes the normal resolution/admission route. Full bits preserve all
native generation/tag distinctions; no per-slot permission is being removed.

Skipping later successful duplicates changes resolver counters and redundant
refreshes. It can change global nth-I/O failure schedules and avoid a later
redundant normalization error. The claim is bounded root-set safety under stable
successful identity, not byte-identical error traces or identical operation
counts. The existing policy of silently omitting roots whose every lookup fails
is NOT repaired or newly justified by this optimization. Fail-closed handling
of unresolved mapped roots is a separate correctness question.

## Model and evidence

All 12 TLC outcomes matched: 3 safe cases, 4 faults and 5 witnesses. Success-mode
cases nondeterministically fail or succeed at every original input occurrence.
Reference scanning always looks up; the proposed scan skips only a fullbits key
already successfully normalized. At every prefix the object root-ID sets agree.
Failed lookups are not cached. A third conditional safe case shows all-input
memoization works only with stable successful/no-error observations; it is not
native approval for that broader candidate.

The model includes null/unknown omission, exact aliases, distinct high-tag
identities, and an unknown token becoming an alias for an already-rooted object.
Faults catch caching None before a later success, truncated keys, dropping a
distinct root, and a previously successful identity changing during the call.
Witnesses show fewer lookups, failure then retry success, distinct high keys,
omitted nonobjects, and the newly allocated alias.

Abstraction limits: arbitrary failures are coupled by original input position,
not global nth-operation I/O schedules. A successful abstract result includes
successful canonical normalization; errors from that conversion abort natively
before caching and are not separate model actions. Successful physical identity
is assumed fixed; the mutation fault demonstrates why. FrozenSlots asserts input
immutability and does not prove native exclusion. Native handle allocation is
abstracted to its root identity, not its allocated numeric u32 value. Sets and
bounded sequences up to length three establish the finite lemma; the general
argument is prefix induction: before a success both scans attempt every
occurrence, after success each skipped occurrence can add only an already-held
root. Scalar/extern/invalid nonobjects are represented by omitted observations.

High=65536 is a symbolic distinct-key representative, not a native u64-to-u32
truncation proof. A native offset regression should include full raw words that
share low32 bits, as well as repeated aliases. No native tests were run here.
The first tooling run attempted High=4294967296; TLC's integer parser rejected
that constant. Its complete inputs/logs are retained in rejected-tooling-run.
The final evidence directory contains all 12 matching outcomes and frozen inputs.

Reproduce with the recorded JAR hash and:

    python3 evidence/inputs/check.py --jar /path/to/tla2tools.jar --output-dir /fresh/output

Evidence stores exact commands, JAR identity and compressed full logs. The
native receipt records source hashes reviewed before implementation. Astra's
source and model reviews are recorded separately. Existing frozen114 evidence,
parent benchmark traces and earlier models were untouched. Parent reports final9
910 tests and all six schema2 profiles/90 trials green before this candidate;
those are pre-change parent results and not qualification of this optimization.
The parent owns related-profile reruns and post-change performance measurement.
For mostly distinct handles, measure the added set overhead as well as the
expected savings for repeated alias handles.
