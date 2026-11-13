# Table single-version transaction-local backoff: model gate

## Decision and evidence

**GO for the eligibility-only implementation below.** Fresh TLC execution passed
31/31 expected outcomes: seven exhaustive safe checks, ten negative controls,
and fourteen reachability witnesses. Every safe check exhausted with zero queued
states. Every negative control and witness exited 12 for its exact configured
invariant. Parser errors, timeouts, and incomplete exploration are not passes.

Runtime baseline: `b6f31214376ba6b2b15e6abf98680cd76aee2890`; the parent subsequently
preserved the stage-one report at `f06dee8b1e`. This lane changes only this document
and `tests/transaction_gc_tla/table_borrowed_backoff/`. No production changes or
Cargo execution belong to this gate.

Receipt: `tests/transaction_gc_tla/table_borrowed_backoff/evidence/checks.json`.
SHA-256: `7169fd49ab17e5203b960e2de55a0e058e45024bba6072f178c91377ebad60d5`.
The receipt binds all model/config/runner hashes, exact commands, log hashes,
Java version, and TLC jar hash. `run.log` records all outcomes. Initial 73-case
evidence in `table_borrowed_view/` is unchanged and was not rerun or overwritten.

Reproduction (use a separate copy to preserve this frozen batch):

```sh
python3 tests/transaction_gc_tla/table_borrowed_backoff/check.py
```

| Safe case | Generated | Distinct | Queued |
| --- | ---: | ---: | ---: |
| Semantic commit | 2041 | 1069 | 0 |
| Unrelated authority activity | 2041 | 1069 | 0 |
| Pending terminal authority | 5746 | 2813 | 0 |
| Odd authority stamp | 5746 | 2813 | 0 |
| Exhausted zero stamp | 1859 | 972 | 0 |
| Revoked permission | 1859 | 972 | 0 |
| Original policy rejects changed read | 1955 | 1001 | 0 |

## Exact implementation contract

Scope is table addressing, single-version visibility only. Leave MVCC selection,
permission checks, and warm eligibility unchanged. No grant elision, new CC
semantics, new collector behavior, or weakening of source admission is approved.

Use a separate private `TableMutatorState.backoff: bool`, with a matching saved
boolean in `TransactionWorkspace`. The model's map over two transaction IDs is
the abstract representation of these saved workspace bits, not a request for a
runtime map or set lookup on the hot path.

1. Check disabled/suppressed/exhausted/backoff eligibility through exclusive
   `Mutex::get_mut` access at the beginning of the borrowed read attempt, before
   snapshot extraction, `owns_granule_read`, or `ensure_active`. An ineligible
   attempt returns `Ok(None)` to the existing full read path. Existing staged
   and transaction-local priority remains above the attempt. This early return
   skips only optimization bookkeeping; it never bypasses semantic checks in
   the original reader.
2. On failed single-version witness capture (`None`, including pending or
   exhausted authority) or any failed stamp check, discard all entries, drop
   actual segment admission, clear `resume_needed`, and set backoff true.
   Return `Ok(None)`. Discard any decoded value rejected by the post-check.
   Cover warm pre/post and cold pre-refresh, post-refresh, post-pin, and final
   post-decode checks, in addition to the witness factory result.
3. Preserve existing error propagation. A factory/permission/source error is
   not permission to return a cached value or convert the error into success.
   This gate does not require backing off for every unsupported source or
   ordinary cold miss; the required triggers are failed authority witnesses.
4. Ordinary cache clear, workspace mutation, poll suspension/regrant, host
   disable/enable, and invalidation must preserve backoff. Poll resume must not
   acquire a new segment for a backed-off workspace. Clearing `resume_needed`
   when backing off prevents a deferred regrant.
5. Save the bit before workspace take clears state; restore the saved bit on
   workspace install, including failed-enter restoration. Restoring a previously
   backed-off transaction must remain disabled. A default/new workspace starts
   false, and genuinely new transaction activation resets it false. Do not
   interpret every install, host reentry, or workspace revision bump as a new
   transaction. Ended transactions cannot donate their bit to a new workspace.
6. Keep terminal `suppressed` independent. Backoff does not clear it, and ordinary
   host enable does not clear either flag. Preserve sticky restore-revision
   exhaustion; new transaction eligibility remains conditional on all existing
   safety gates, not an unconditional enable.

Why not reuse `suppressed`: `enter_transaction` installs independent workspaces
without `activate_transaction`'s reset. A global suppression bit would leak
backoff to another transaction; clearing it on every switch would lose the
original transaction's backoff. A saved boolean gives exact ownership without
an additional hot-path collection lookup or changes to terminal suppression.

## Model coverage and limits

`Backoff.tla` splits a cold attempt into capture, refresh, pin, pre-decode, and
post-decode stages, and a warm attempt into pre/post stages. A single authority
change may interleave at every stage. Changes include semantic publication,
unrelated authority access (such as repeated casts), pending/odd/zero stamps,
and permission revocation. Pending/odd authority may later settle; zero remains
zero. Two transaction identities can switch away and return with separately
saved bits. A cache generation changes at boundaries, while views are discarded.

The boundary action abstracts host disable/enable, a completed poll handoff,
or ordinary cache/workspace invalidation. These synchronous reads do not yield
inside decoding. Physical mapping, User lifetime, admission, and atomic-stamp
contracts are inherited from the original gate; they are not reproved here.

The fallback is an atomic abstraction of the unchanged original reader: it
either returns the policy-authorized current value or rejects. The two policy
settings permit or reject a changed read to exercise both outcomes; they do not
assert that any particular concrete CC policy accepts a concurrent commit.
An actual implementation must call the original reader rather than implement
this abstract oracle itself. No accepted fallback uses a discarded candidate.

Safe invariants cover result correctness, no accepted cache read while disabled,
early bypass of optimization stages, matching transaction/generation/guard,
sticky per-transaction backoff, no bit leakage, and preserved terminal
suppression. Ten negative controls independently detect:

- Returning a result rejected by its stamp check, or feeding a stale candidate
  into fallback.
- Ignoring disablement, both at final acceptance and early eligibility.
- Resetting backoff on an ordinary boundary or workspace restoration.
- Sharing one backoff bit across independent transactions.
- Restoring old cached views across a boundary or transaction switch.
- Clearing terminal suppression during a boundary.

Fourteen witnesses reach warm acceptance, successful fallback after backoff,
fallback rejection after revocation, rejection by the original changed-read
policy, a new transaction's eligible read after the first backed off, fallback
after returning to the original transaction, a fresh read after a boundary, and
failure at each of the seven modeled cold/warm authority stages. Thus neither
always rejecting reads nor globally disabling every transaction satisfies the
intended operational evidence.

These are finite protocol checks with at most two completed read outcomes, one
authority change, one ordinary boundary, and a two-switch round trip. There are
no state-space constraints or fairness assumptions. This is not a composed
proof of all GC/CC policies, Rust/OS memory ordering, native workspace wiring,
durability, or liveness, and it establishes no timing improvement.

## Native and performance handoff

The parent reports stage one passed 10,445 native/policy outcomes and 324/324
benchmark outcomes. The reported single-version mixed-alias ratio versus old
table is 1.397–1.489 across nine cohorts; MVCC improves at 0.714–0.918. Those
measurements motivate suppressing repeated cold recertification after the first
invalidated witness. They are not new measurements performed by this lane.

After implementation, native tests should check all failed witness branches
discard results and establish sticky backoff; fallback still returns the
expected value or original policy error; poll/host/staged mutation preserve
the bit; take/install and failed-enter restoration preserve exact transaction
ownership; new transactions can warm again; terminal suppression remains intact.
Retain actual warm-counter assertions for unaffected scalar and MVCC workloads.
Then freeze a fresh exact source gate and rerun matched single-version mixed
alias cohorts plus scalar/MVCC controls. The model permits implementation now;
the regression mitigation is only qualified after native and benchmark evidence.
