# Direct-offset barrier: bounded design gate

Design: [direct-offset-barrier-redesign](../../../docs/shisoft/2026-11-13-direct-offset-barrier-redesign.md).
Baseline: `3b0d1d7de9ccc711120a157bd87d099d018a5bc7`.
This is a protocol-design gate; it implements no runtime or performance change.

## Components and finite bounds

`Lifetime.tla` has two logical objects, two readers, two old source slots and
two copy destinations. One normalization epoch can close entry, drain registered
readers, copy/flush, select a durable bundle, install rewritten roots, retire
old sources and reuse both old slots for the other identities. Six explicit
reference domains are durable roots, heap edges, host roots, workspace roots,
stack roots and retained E. Each domain is a two-entry function, not an oracle
answer saying references disappeared. Installation actually rewrites those
entries; a skipped domain remains old and is later dereferenced. The old slots
have nonwrapping generation change, except in the intentional ABA control.

Each reader can complete at most two reads per process incarnation. One crash
can occur before or after any publication/retirement phase. Crash destroys
volatile registrations and roots; recovery chooses old/new durable root/heap/E
locations from the selected seal. Old bytes and reuse survive the crash. Thus
the recovery witness after reuse and the old-root control exercise a genuinely
future reader. A witness for each of the six domains requires an actual read
from that domain after reuse. There is one abstract handoff operation; it does
not model host, poll, trap and workspace implementations as separate protocols.

`Publication.tla` has two objects, two readers, old/new versions, one writer
publishing a two-member transaction, and at most **two global read attempts per
crash incarnation**, rather than two attempts for every reader. One crash resets
that attempt budget; total accepted reads across both incarnations are bounded
by four. The writer can initialize/link either member in either order, flush,
persist a terminal decision, Release-publish mapped terminal state, and advance
the visibility frontier. Both member routes must exist before terminal committed
state becomes observable outside recovery. Atomic cells are reconstructed before
admission opens. The decision record's initialization/mapping is abstracted with
its target's publication unit; independent descriptor placement/retirement is
an implementation obligation, not a separately checked allocator.

Segment registration is separate from an in-flight decoder and from transaction
snapshot registration. An idle segment protects its memo. Handoff clears that
memo before dropping segment protection. A registered old snapshot or unfinished
E separately retains old payloads while segments are absent. Payload retirement
in this component preserves routing anchors; actual anchor/slot reuse belongs
to `Lifetime`, never to this payload-only action. The E witness requires tracing
after a new committed visibility cut. The historical witness requires accepting
an old-snapshot value after the new commit.

One unrelated authority access can occur. Writer and successful exact-version
captures advance the same epoch monotonically; writer epochs are not hardcoded.
Canonical captures are atomic critical sections, enabled only outside the odd
writer interval. At most four accepted reads across a crash bound captures;
crash resets the process epoch after discarding all witnesses. Exhaustion and
weak-memory details are imported from the existing authority protocol, not
reproved by a fictitious wrapping counter here.

The `seen` history monitor observes canonical visibility over each individual
read interval. It resets on every read, including memo hits. It cannot enable
selection or acceptance. This permits a read that actually overlaps a commit
to linearize before it, while the NoPost/WrongExpected controls still expose
stale results with no valid point in their own read intervals. There is no
artificial pre-witness protocol invariant.

## Safety, controls and witnesses

Safe configurations check type domains, mapped/source lifetime, legitimate
future-reference resolution and identity; publication additionally checks no
pending/aborted body use, accepted values, fixed snapshots and committed route
coverage. They must fully exhaust with zero queued states, exit 0, exactly one
TLC completion message, no Error lines and a finished marker.

Each negative configuration enables its named broken action and checks the
specific expected invariant. It must exit 12 with exactly these two Error lines:

```text
Invariant <expected> is violated.
The behavior up to this point is:
```

It must also contain state-count output, an initial-state trace and a finished
marker. Parser errors, timeouts, other violations and nonzero safe queues fail
the gate. Witnesses keep **all** component safety invariants and append one
deliberately false reachability invariant; their exact named violation therefore
requires reaching the intended operation without an earlier safety failure.

Controls cover every omitted root domain, epoch-only reuse, generation ABA,
in-flight reclamation, writer remapping, escaped pointers, retirement before a
durable seal, recovery of an old root, early links, unmapped target headers,
missing terminal observation, incomplete member routing, absent post-validation,
wrong expected version, memo survival across snapshot/epoch changes, missing
snapshot/E retention and trusting old atomic cells after a crash.

`CommittedRouteCoverage` is a publication completeness invariant. It is distinct
from the accepted-value monitor: rejecting every read of an undiscoverable
member would not prove a commit can be read. No fairness or liveness theorem
is claimed. The witness suite establishes concrete reachability, not inevitable
progress, bounded pause time or bounded retention under an unbounded root lifetime.

## Evidence and research history

Every invocation creates a fresh `evidence/run-NNN/`, copies all `.tla`, `.cfg`
and runner inputs into `inputs/`, and records SHA-256 hashes for those inputs,
all tracked production files under `crates/` and `src/` plus Cargo/build inputs,
the TLC jar and each raw log. It checks input/production/jar stability over the
run and records Java version, exact commands, selected cases and counts.
Subset runs cannot qualify as `full_run`; they preserve their own receipts.

Developmental runs are retained in full, not overwritten:

- `run-001`: publication semantic-analysis failure from an unparenthesized
  quantified conjunction; lifetime witness/ABA controls passed.
- `run-002`: publication coverage was accidentally asserted during closed crash
  recovery; the valid live lifetime safety case exhausted. The corrected guard
  applies to admitted execution, not half-reconstructed process state.
- `run-003`: syntax failure while adding the independent read-interval monitor.
- `run-004`: four corrected publication safety configurations exhausted.
- `run-005`: first complete 47/47 gate, six safe / 24 negative / 17 witnesses.
- `run-006`: final strengthened terminal-route invariant, post-commit E witness
  and old-snapshot witness: **48/48 expected outcomes, six safe / 24 negative /
  18 witnesses**. All six safe cases exhausted, totaling 12,794,350 generated /
  3,752,211 distinct / zero queued states. Each aggregate sums separate runs.

Final receipt: [run-006/checks.json](evidence/run-006/checks.json), SHA-256
`ee3dadd81d442559311162e2c05f67d8c8cb6c5a63ff00e239781b9ebce0e403`.
All 51 current runner/model/config hashes, all 51 frozen input copies and all
48 raw log hashes/contracts were independently verified. The 2,349 recorded
production/Cargo/build file hashes remained unchanged; production has no diff
against the baseline. Java: OpenJDK 25.0.5.0.3; TLC jar SHA-256:
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.

The failed runs are model-development history and do not count toward final
expected outcomes. Each preserves its exact input snapshot, failed log and
failed receipt. Earlier successful runs do not substitute for the final gate.

## Reproduction after committing the artifacts

`check.py` intentionally requires **HEAD equal to the baseline SHA**. Committing
the design/evidence changes HEAD, so rerunning in that committed worktree is not
the supported reproduction recipe. Create a separate worktree at the baseline,
overlay this exact suite into `tests/transaction_gc_tla/offset_direct_barrier/`,
then run from that baseline worktree. The suite is new at the baseline, so this
overlay replaces no production source. Copy from a published design commit or
from the final `inputs/` snapshot. Existing evidence may be copied too; the runner
allocates a fresh numbered directory and will not overwrite it.

```sh
git rev-parse HEAD
# Must print 3b0d1d7de9ccc711120a157bd87d099d018a5bc7 in the reproduction worktree.
git diff --exit-code 3b0d1d7de9ccc711120a157bd87d099d018a5bc7 -- crates src Cargo.toml Cargo.lock build.rs
python -B tests/transaction_gc_tla/offset_direct_barrier/check.py
```

The runner derives the repository root from the overlaid suite location. Default
jar: `~/.cache/wasmtime-gc-tlc/offset-abi-2026-11-10/tla2tools.jar`; override with
`TLA_JAR=/absolute/path/tla2tools.jar`. It uses Java, two independent TLC processes
at a time, one TLC worker each, 768 MiB heap each and a 60-second timeout per case.
`--list` prints cases; explicit case names run a nonqualifying subset. Timeouts
remain failures, even on a slower host. No Cargo, benchmark or production edit
is performed. Reproduction writes configs and fresh evidence only inside the
overlaid suite directory.

## Limits

These are separate finite components, not a refinement or composition proof for
the Rust runtime. Continuous native/source exclusion, sole-Store moving
admission, absence of active/suspended transactions at normalization, complete
root enumeration, canonical CC permission/abort/poison rules and trusted
publication/recovery integrity validation are imported contracts. Publication
models snapshot retention, but not the full MVCC rebase coordinator or timestamp
holes across many simultaneous writers. Lifetime's retained-E physical references
do not model the full incremental tracer/frontier or E's historical values;
publication supplies a separate old-body retention obligation.

There is no Rust reference/atomic-alias proof, OS remap proof, weak-memory model,
arbitrary graph/chain-length proof, all-policy/all-backend qualification,
generation-exhaustion proof, progress/fairness theorem or performance evidence.
The two-version publication core does not prove arbitrary forward shortening;
reuse the existing authenticated shortening rules and validate adaptation.
Safety flags and the read-history monitor only observe transitions; none is
an implementation-enabling oracle. Component protocols deliberately contain no
per-object native pin/lease/scope acquisition, but native mechanism counters
must establish that property in the later runtime implementation.
