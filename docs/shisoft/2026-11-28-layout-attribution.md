# Layout attribution of Zero A/B shifts (2026-11-28)

Question (user): "Make sure performance degradation comes from layouts, not from different abstraction layers."
Several Zero speed regressions were accepted as "code layout" on indirect evidence: the case does not run the
changed code, or cases moved both ways between builds. This document defines a protocol that separates the two
causes, validates it with controls, and applies it to the accepted shifts. Tools: `scripts/layout-attribution/`
(prefix `la-`). Selene directory: `/mnt/nvme-scratch/shisoft/layout-attr-20261128/` (`ev/` holds the evidence).

STATUS: protocol built, validated by controls, applied to the accepted shifts, the gate case and F2; the N1
read-path cost is fixed on `fix/direct-read-inlining-2026-11-29` (2026-11-29 follow-ups at the end).

## Protocol

For a Zero A/B case (variant `offset | mvcc | table`, harness case) that regresses from a base to a tip build:

1. **Changed code** (`la-discmp.py`). Per-function normalized disassembly of the release harness binary (it
   links the runtime statically) of base and tip, unshuffled link. Successor of `rh-discmp.py`/`n1f-discmp.py`,
   which erased every immediate and every call target, so a call to a different function or a changed constant
   compared equal. Here a body is compared at two levels. *Strict*: run addresses, rip-relative displacements,
   objdump's `# addr <sym>` comments, trailing padding and interior nop runs are erased; direct call/jump
   targets keep the callee's (demangled, hash-stripped) name, intra-function jumps their offset; all other
   immediates and displacements stay. *Loose*: strict plus every hex literal erased (the old level); a function
   that differs only strictly is `imm-only` (only constants differ: field offsets, sizes, folded flags).
   Names that only one side has are paired by identical body multisets (`renamed`, not a change); an optional
   rename table (`regex<TAB>replacement`) handles renamed generics, as `rh-norm.py` did. Output: the differing
   functions with both bodies and the direct call graph.
2. **Executed code** (`la-build.sh`, `la-cov.sh`, `la-hot.py`). A second build of the same tree with
   `RUSTFLAGS=-C instrument-coverage` (same release profile) runs the case twice with the timing runs' arguments
   but 1 and 21 measured calls. Everything else (compile, storage setup, warmup, validation) is identical, so a
   function whose counters grow between the two runs executes inside the measured transactions (`hot`); nonzero
   but not growing is `process` (setup only). Counters come from `llvm-profdata show --all-functions --counts`
   of the `llvm-profdata merge` output (the per-function counts that `llvm-cov export` reports, without its
   multi-GB JSON). Mapping to release symbols: coverage counters are inserted in MIR, before inlining, so a
   function counts wherever it is inlined, and its release symbol executes only if the function executes. A
   changed release function is therefore on the path iff its normalized name is hot in base or tip coverage.
   A changed function inlined into a hot caller in release shows up as a change of that hot caller. The gap is
   code without counters (std generics instantiated here, drop glue, shims): a changed uninstrumented function
   counts as `maybe` on the path if a hot function reaches it by direct calls through uninstrumented functions
   only (conservative, as cold paths count too).
3. **Generated guest code** (`la-jitcmp.py`). The coverage build also writes `Module::serialize()` of the
   harness's own module (one added line after the harness's `Module::new`, in the coverage build only, env
   `LA_SERIALIZE`); Cranelift's output does not depend on how Cranelift itself was compiled. The ELF text of base
   and tip is compared per guest symbol with the strict normalization; the fixture's export order maps a case
   to its function index.
4. **Layout noise** (`la-cc.sh`, `la-run.py`, `la-stats.py`). The release build links through a wrapper linker
   that, for the harness binary only, relinks the same inputs once per seed with rust-lld and
   `-Wl,--shuffle-sections=*=<seed>` (rustc emits one section per function and per data object; lld shuffles
   input sections before placement). Seeds 1..K are random layouts of the identical code; seed 0 is the
   ordinary unshuffled link. All runs of a case (trees x seeds x reps) run in one random order on CPU 14 under
   `timing-guard3.sh`. Statistics per case: the default-link shift (s0, the ordinary A/B's view), and the
   Stabilizer-style comparison: per tree, the mean over layouts of each layout's median, tip/base with a
   two-level bootstrap 95% CI (layouts, then reps), and base's own spread over layouts (pure layout noise).

**Verdict rule** (`la-verdict.py`), with R the randomized tip/base CI:

| verdict | condition |
| --- | --- |
| layout (a+b) | no executed function differs (steps 1-3) and R includes 0 or lies within +-1% |
| layout (a) | no executed function differs, R excludes 0 by more than 1% (noted: data/heap placement, not code) |
| layout (b) | executed code differs, R includes 0 or lies within +-1%, and R's upper bound <= +3% (the Zero bar) |
| abstraction cost | executed code differs and R's lower bound > +1%; the functions and instructions are named (`la-fndiff.py`) |
| unresolved | anything else, e.g. R too wide to exclude a 3% cost |

### Implementation notes (found while building the tools)

- rustc 1.100 already links x86_64 Linux with its bundled rust-lld (`-fuse-ld=lld -B<sysroot>/.../gcc-ld`
  on every link line), so the ordinary A/B binaries and the s0 link here use the same linker. `la-cc.sh` adds
  only `--shuffle-sections` for the seeded relinks. The wrapper must be named like a C compiler: a linker path
  ending in `-ld` makes rustc switch to the raw-ld flavor (`--as-needed` without `-Wl,`).
- cargo 1.100's build-dir layout links the binary as `.../build/<pkg>/<hash>/out/wasmtime_offset_read_cost`
  (no `deps/<name>-<hash>`); the wrapper recognizes both.
- `-C instrument-coverage` makes rustc use v0 symbol mangling, while release builds use legacy mangling: the
  coverage and release names differ in form (generic arguments, crate disambiguators, closure spelling).
  `la_common.coarse()` maps both to one key: disambiguators and hashes dropped, `{{closure}}`/`{closure#N}`
  unified, generic arguments dropped, `<Type>::item` written `Type::item`. Every instance of a generic function
  shares its key, so a hot instance makes all instances count as executed (conservative).
- Coverage profiles must be merged without `-sparse`: a sparse profile drops never-run functions, which would
  then look uninstrumented and inflate the `maybe` set.
- Instrumented build scripts and proc macros run during the coverage build and write `default_*.profraw` into
  their crate directories unless `LLVM_PROFILE_FILE` points elsewhere (the build sends them to the target dir).
- Trees on Selene are `git archive` copies without `docs/` and `reports/` (0.5 GB, no build input), made over
  the slow link as a copy of an existing tree plus the differing paths, and verified file by file against
  `git ls-tree` with `git hash-object` (`la-mktree.sh`).

## Priority case: zero-offset-gate, table cold_transactions (blocks a merge)

`feat/zero-offset-gate-2026-11-28` tip `ba527b6c0b` against its merge base, the main line `85afd4f89d`. The
branch's own A/B measured +9.4% [+7.3, +10.9]. It also measured +7.4% after moving the new fields to the end of
their structs. Evidence: Selene `ev/gate/` (runs, jit-table.json, cov/) and `ev/gate/final/` (disassembly
diffs, hot sets, statistics, verdict).

| case | changed fns (all) | executed changed (hot / maybe) | JIT changed | default link | randomized tip/base | base layout spread | verdict |
| --- | --- | --- | --- | --- | --- | --- | --- |
| table cold_transactions | 354 | 30 / 2 | 0 | -2.0 [-6.0, +5.7] | -0.4 [-2.5, +1.9] | 6.7% (CV 2.0%) | **layout (b)** |

(10 random layouts plus the unshuffled link per tree, 5 runs of 4000 transactions each; 165 runs, all ok.)

- **Executed changed code.** 27 of the 30 hot changed functions are `imm-only`: field offsets moved because
  the gate fields grew `TransactionRegionRuntime` and the table `TransactionStateG` (e.g. `0xc760 -> 0xc790`,
  admission flags `0x44 -> 0x54`). `ensure_collective_source_admission` and
  `ensure_durable_gc_mutation_allowed` have reordered blocks with the same calls. The one instruction-level
  addition is in `begin_user_transaction_region`. Base reads the `user_permits::thread_stripe::STRIPE`
  thread-local inline (`mov %fs:0x0,%rax; lea -0x3a0(%rax),%rcx; cmpb $0x0,-0x398(%rax); mov (%rcx),%rdi`).
  Tip calls std's outlined accessor `thread_stripe::STRIPE::{K#0}::{closure#1}` (22 instructions; `xor %edi,%edi;
  call; test %rax,%rax; mov (%rax),%rdi`). That is one call and return per transaction, about 1-2 ns of a
  transaction of about 5 us. The two `maybe` functions are std TLS accessor closures without coverage
  counters. CURRENT_TRANSACTION's accessor differs only in its TLS offset (`-0x3c8 -> -0x3a0`); it is out of
  line in both builds. `ObjectHeap::prepare_record`/`commit_record` (inlining of `RecordCells::prepare` and
  `insert_prepared`) are changed but not executed by this case.
- **Guest code**: all 64 guest symbols identical.
- **Timing**: the layout-randomized difference is -0.4% [-2.5, +1.9] (first report: [-3.2, +1.7] with the
  two-level bootstrap, see Statistics below). With the same commits built in this
  campaign's directories, the unshuffled link gives -2.0% [-6.0, +5.7], so the branch's +9.4% does not
  reproduce. The case is very layout sensitive: base's unshuffled link (4547 ns/call) is about 9% faster than
  the mean of its random layouts (about 5010 ns/call), and its layouts spread 6.7%.
- **Targeted experiment** (scratch commit `ab10949e7f`, never merged): `#[inline]` on `fn thread_stripe()` does
  not restore the inline TLS read. The tip still calls the same std accessor, because the outlined code is
  std's lazy-initialization path of the `thread_local!`, not `thread_stripe`. Timing: +0.0% [-2.3, +2.7] vs
  base, +0.4% [-1.6, +3.5] vs tip. Restoring the inline read would need a const-initialized thread-local
  without lazy init (e.g. a `Cell<usize>` that starts at `usize::MAX` and is assigned on first use). That is
  untested and not needed: the call has no measurable cost.
- **Verdict**: layout (b). Code on the path differs (field offsets, one outlined TLS accessor call), but the
  layout-randomized comparison includes 0 and stays under the 3% bar. The +9.4% is a link-order effect of this
  particular build.

## Using it for a new change (e.g. the addressing-interface refactor)

Run in the repository (local) and on Selene (`R=/mnt/nvme-scratch/shisoft/layout-attr-20261128`,
`G="bash /mnt/nvme-scratch/shisoft/build-guard2.sh numactl --cpunodebind=1 --membind=1 nice -n 10"`):

```sh
# local: trees (10-character names keep build-path lengths equal, see "A/A" below)
bash scripts/layout-attribution/la-mktree.sh <base> <base10> [<from-tree> <from-commit>]
bash scripts/layout-attribution/la-mktree.sh <tip>  <tip10>  <base10> <base>
# Selene: builds (release + 10 shuffled relinks + coverage + serialized module), about 3 min per variant
$G bash $R/scripts/la-build.sh <base10> offset mvcc table
$G bash $R/scripts/la-build.sh <tip10>  offset mvcc table
# steps 1-3
$G bash $R/scripts/la-analyze.sh <label> <base10> <tip10> 'offset:scalar_precast,alias mvcc:array_scalar'
# step 4, one guarded batch (< 30 min; la-run.py is resumable and stops at --max-minutes)
bash /mnt/nvme-scratch/shisoft/timing-guard3.sh layout python3 $R/scripts/la-run.py $R/ev/<label>/runs \
  --trees <base10>,<tip10> --variant-cases 'offset:scalar_precast,alias mvcc:array_scalar' --reps 3
# statistics, verdict table, instruction diffs of the executed changed functions
$G bash $R/scripts/la-report.sh <label> <base10> <tip10> $R/ev/<label>/runs 'offset mvcc'
cat $R/ev/<label>/verdict.md $R/ev/<label>/fndiff-hot.txt
```

More layouts: rebuild with `LA_STEPS=rel LA_SEEDS='11 12 ... 30'` (s0 is rebuilt byte-identically; check the
md5) and pass `--seeds 11,...,30` to `la-run.py`. Delete `t/`, and `bin/` once the comparison is concluded.

## Campaign (Selene, 2026-11-28/29)

Trees are `git archive` copies (verified), all audit trees named by their 10-character hash, so their build
paths have equal length. Each variant is built once in release (CGU 16, the harness profile) and relinked with
seeds 1..10 (controls, item 2 and item 3: also 11..30, from a byte-identical rebuild: every s0 md5 matched the
first build). Timing: `la-run.py` on CPU 14 under `timing-guard3.sh`, history 8, parents 16. Warm cases:
1000 iterations x 400 calls, 3 runs per layout. Cold cases: 4000 calls, 5 or 9 runs per layout. All
3,951 runs were ok. Evidence: `ev/<label>/` (runs/, stats.md, verdict.md, verdict.json, fndiff-hot.txt,
dis-*.json.gz, jit-*.json, cov/*.hot.json), `ev/build/` (logs, md5s), `ev/xcheck/` (llvm-cov export
cross-check).

**Statistics.** The randomized CI resamples layouts; each layout contributes its median over runs. The first
version also resampled the 3 runs inside each layout. With n=3 that produced medians of repeated outlier runs and
CI tails such as [-3.4, +12.3] (a5 mvcc scalar_precast) with no corresponding layout spread, so it was dropped.
The s0 CI (3 runs) is indicative only.

**llvm-cov cross-check.** For base `table cold_transactions` (21 calls), `llvm-cov export` and
`llvm-profdata show` agree exactly: 13,153 executed functions in both. The export lists 120,866 function
records, the profile 65,244. The difference is functions with a coverage mapping but no profile record; la-hot
counts them as uninstrumented, which errs toward `maybe`.

## Validation (controls on 85afd4f89d, offset, 30 random layouts)

| control | case | changed fns | executed changed (hot / maybe) | default link | randomized | verdict |
| --- | --- | --- | --- | --- | --- | --- |
| A/A (`aa85`, same commit, other directory) | alias | 119 | 5 / 0 | -1.3 | +0.1 [-0.8, +1.1] | layout (b) |
| | array_scalar | 119 | 5 / 0 | -2.6 | +0.5 [-0.6, +1.8] | layout (b) |
| | scalar_precast | 119 | 5 / 0 | -1.5 | -0.4 [-1.4, +0.7] | layout (b) |
| negative (swap `UserPermitStripes::freeze`/`observe`) | alias | 125 | 5 / 0 | +1.0 | -0.4 [-1.2, +0.5] | layout (b) |
| | array_scalar | 125 | 5 / 0 | -0.0 | +0.2 [-0.8, +1.3] | layout (b) |
| | scalar_precast | 125 | 5 / 0 | +0.6 | +0.8 [-0.5, +2.2] | layout (b) |
| positive (`#[inline(never)]` on `PersistentOffset::read_field`) | scalar_precast | 947 | 75 / 26 | +2.1 | **+3.9 [+3.0, +4.9]** | **abstraction cost** |
| | alias | 947 | 79 / 26 | +0.9 | -1.2 [-2.1, -0.2] | unresolved |
| | array_scalar | 947 | 75 / 26 | -1.8 | -1.2 [-2.1, -0.2] | unresolved |

Base layout spread over 30 layouts: 6.8% / 8.3% / 7.4% max/min (CV 1.5-1.9%).

- **A/A.** The same commit built in another directory differs in 119 functions. 118 are `imm-only`: the lengths
  of panic-location path strings (`movq $0x5c` vs `$0x56`, the 6 characters of `85afd4f89d` vs `aa85`). One
  function changed inlining (`direct_chain_install::checkpoint_covers_publication` inlines
  `ValidatedControlBundle::birth_floor` in one build only, from the build path alone). On the path: 5
  `imm-only` functions in `type_registry` (panic-location lengths). The randomized CIs stay within +-1.8% of 0.
  Lessons: give trees equal-length names (all audit trees are 10-character hashes), and a few changed
  functions mean nothing by themselves.
- **Negative control.** The source swap changes nothing beyond the A/A noise (125 vs 119 functions, the same 5
  on the path) and comes out "layout" everywhere. With 10 layouts its scalar_precast was +1.7 [+0.1, +3.3]; at
  30 layouts it is +0.8 [-0.5, +2.2]. 10 layouts can put a CI bound just past 0, so a verdict whose bound lies
  within about 0.5% of 0 needs the 30-layout rerun.
- **Positive control.** Detected and named. `read_field` is the first `only-tip` function on the path (128
  instructions, newly out of line; `fndiff-hot.txt` in `ev/ctl-pos/`), and +3.9% [+3.0, +4.9] is an
  abstraction cost. The same edit shifts LLVM's inlining budget elsewhere (`ConcurrencyControlStateG<LockBased>
  ::release_transaction`/`validate_read` also out of line), and the heavier cases get 1.2% faster. The
  protocol reports that as "unresolved" rather than layout, which is correct: it is a real code effect, too
  small to call.
- **Guest code** is identical in every comparison (offset 24, mvcc 65, table 64 guest symbols; no difference
  in any pair).

## Audit of the accepted shifts

| # | merge (base -> tip) | case | changed fns | executed changed (hot / maybe) | JIT | default link | randomized (layouts) | verdict |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | obj-scaling 45cc58acab (159d469c32 -> c0b0b011f6), accepted +4.3% | offset alias | 1138 | 102 / 17 | 0 | +2.4 | +0.8 [-0.6, +2.4] (10) | **layout (b)** |
| 2 | fairness 783d4572e9 (9dbf63673c -> 78e7444ce1), accepted +5.1% | offset array_scalar | 2306 | 132 / 80 | 0 | +11.2 | -0.5 [-1.8, +0.7] (30) | **layout (b)** |
| 3 | N1 3520ff94cd (fe0da9005e -> 3520ff94cd), accepted +7.5% | offset scalar_precast | 355 | 20 / 15 | 0 | +7.1 | **+4.5 [+3.4, +5.5]** (30) | **abstraction cost** |
| 3 | | mvcc scalar_precast | 512 | 10 / 9 | 0 | +6.1 | **+3.8 [+2.4, +5.0]** (30) | **abstraction cost** |
| 4 | N2 744a76a193 (3520ff94cd -> 744a76a193), accepted +3.4% | mvcc array_scalar | 43 | 1 / 0 | 0 | -3.3 | -1.0 [-3.3, +1.1] (10) | **layout (b)** |
| F2 | cb4552884d (85afd4f89d -> cb4552884d = b0af4e2a44's code), +9.6%/+1.6% | offset scalar_precast | 2077 | 115 / 69 | 0 | -1.4 | +0.5 [-1.2, +2.2] (10) | **layout (b)** |
| gate | ba527b6c0b vs 85afd4f89d, +9.4% | table cold_transactions | 354 | 30 / 2 | 0 | -2.0 | -0.4 [-2.5, +1.9] (10) | **layout (b)** |

`cb4552884d` and the F2 tip `b0af4e2a44` have identical sources outside `docs/`, so one build serves both.

### Item 3 (N1): an abstraction cost from inlining shifts, not from a new layer

N1 changed only `block_region.rs`, `append_policy/capture.rs` and `dirty_lines.rs`. None of the functions on the
read path changed in source, but their machine code did. Per measured iteration (coverage counter growth) the
executed changed functions are `DirectBorrowedView::read_admitted`,
`TransactionStateG<PersistentOffset>::read_direct_reference_value`, `try_managed_direct_read`,
`<DirectReadCacheGuard as Drop>::drop` and `StableReadRange::with_range::<…read_admitted::{closure#0}>`:

- `read_admitted` (108 -> 68 instructions): base inlines `StableReadRange::with_range` and calls
  `decode_direct_value`. Tip calls a new out-of-line `with_range::<DirectBorrowedRead, read_admitted::{closure#0}>`
  (82 instructions) with `decode_direct_value` inlined into it. The call count is the same; the hot read now
  runs through one more frame and two separate bodies.
- `<DirectReadCacheGuard as Drop>::drop` is a new out-of-line function (51 instructions, 5 calls) on the read
  path.
- `DirectMutatorState::clear` (81 -> 49 instructions) is now inlined into `try_managed_direct_read` (+31
  instructions, 2 extra calls to drop glue), `cache_frame`, `cached_direct_identity`, `bump_direct_mutator_workspace`,
  `invalidate_direct_mutator`, `set_direct_mutator_enabled` and `suppress_direct_mutator`.
- The rest are register allocation and block order.

Cost: +4.5% of about 90 ns per read is about 4 ns. The out-of-line `with_range` instance persists on the main
line (`nm`: present in 3520ff94cd, e5541a4fb6, 85afd4f89d and cb4552884d, absent in fe0da9005e). The
cumulative comparison below starts at e5541a4fb6, after N1, so it does not show this cost. What would remove
it (not tested): force the base inlining on the read path, i.e. `#[inline(always)]` on
`StableReadRange::with_range` (`block_region/immutable_read.rs:125` and `:177`) and on
`<DirectReadCacheGuard as Drop>::drop`. Then re-run this protocol on offset/mvcc scalar_precast; the
`fndiff-hot.txt` of the result shows whether the base shape is back.

### Item 5: cumulative, e5541a4fb6 (2026-11-27) -> main line (10 layouts)

| case | -> 85afd4f89d default | -> 85afd4f89d randomized | verdict | -> cb4552884d default | -> cb4552884d randomized | verdict |
| --- | --- | --- | --- | --- | --- | --- |
| mvcc alias | +5.6 | +2.4 [+0.5, +4.7] | unresolved | +3.8 | +0.2 [-0.9, +1.4] | layout (b) |
| mvcc array_scalar | +7.3 | -0.0 [-1.6, +1.6] | layout (b) | +6.1 | -0.2 [-2.4, +2.2] | layout (b) |
| mvcc cold_transactions | +2.5 | +1.3 [-0.1, +2.7] | layout (b) | +1.7 | **+3.6 [+1.8, +5.6]** | **abstraction cost** |
| mvcc round_robin | +3.3 | -0.2 [-1.5, +1.2] | layout (b) | +2.8 | +0.0 [-1.4, +1.6] | layout (b) |
| mvcc scalar_cast | +7.4 | +1.2 [-0.6, +3.1] | unresolved | +8.6 | +1.9 [-0.9, +5.2] | unresolved |
| mvcc scalar_precast | -1.7 | -0.5 [-2.3, +1.3] | layout (b) | +1.5 | +1.1 [-0.6, +2.7] | layout (b) |
| offset alias | +5.2 | +1.3 [+0.0, +2.5] | unresolved | +6.4 | +1.2 [+0.1, +2.4] | unresolved |
| offset array_scalar | +2.7 | +1.2 [-0.3, +2.6] | layout (b) | +3.4 | +1.0 [-0.4, +2.3] | layout (b) |
| offset cold_transactions | +0.3 | +0.8 [-0.8, +2.3] | layout (b) | -0.7 | -0.4 [-2.0, +1.3] | layout (b) |
| offset round_robin | +7.2 | +0.7 [-0.7, +2.0] | layout (b) | +6.2 | -0.1 [-1.7, +1.5] | layout (b) |
| offset scalar_cast | +4.8 | +1.1 [-0.4, +2.6] | layout (b) | +3.1 | +1.7 [+0.2, +3.3] | unresolved |
| offset scalar_precast | +3.1 | -1.4 [-2.9, +0.3] | layout (b) | +1.6 | -0.9 [-2.7, +0.9] | layout (b) |
| table cold_transactions | -1.3 | -2.3 [-3.6, -0.9] | unresolved (faster) | -0.9 | -2.4 [-3.5, -1.2] | abstraction gain |
| table scalar_cast | -0.6 | -1.2 [-2.8, +0.2] | layout (b) | -2.6 | -1.0 [-2.6, +0.7] | layout (b) |

130-150 executed functions differ per case (2,000-2,500 overall; JIT identical), so the cumulative table
separates layout from code but cannot name causes. Every default-link shift above 3% (up to +8.6%) is gone, or
under +2.5%, once layouts are randomized.

- **mvcc cold_transactions vs cb4552884d: +3.6% [+1.8, +5.6]** is the one cumulative regression over the bar.
  The F2 step alone (85afd4f89d -> cb4552884d, same runs) is +2.2% [+0.2, +4.2]. Not attributed yet: F2 was
  analyzed here only for offset scalar_precast. Next step: `la-analyze.sh f2 ... mvcc:cold_transactions` with 30
  layouts.
- Unresolved, all small: offset alias (+1.2/+1.3, lower bound about 0), offset scalar_cast vs cb4552884d (+1.7,
  [+0.2, +3.3]), mvcc scalar_cast (CI upper bound above 3%), mvcc alias vs 85afd4f89d (+2.4 [+0.5, +4.7], gone
  vs cb4552884d). The negative control shows that 10 layouts can put a bound just past 0; these need 30 layouts
  before they mean anything.

## Answer to the question

Of the accepted Zero regressions, items 1, 2 and 4, the gate case and F2 are layout. With function order
randomized, the shift disappears (within +-1% to +2.4%, CIs including 0), although executed code does differ
in each (mostly field offsets, register allocation and inlining flips). Item 2 is the clearest case: +11.2% on
the default link, -0.5% [-1.8, +0.7] over 30 random layouts. **Item 3 (N1) is a real cost of +4.5% (offset) /
+3.8% (mvcc) scalar_precast.** It comes from inlining shifts on the read path (`StableReadRange::with_range`
and `DirectReadCacheGuard::drop` out of line, `DirectMutatorState::clear` inlined elsewhere), not from a new
abstraction layer in the source; the out-of-line `with_range` is still on the main line. The cumulative check
finds one further cost over the bar, mvcc cold_transactions after F2 (+3.6%), not yet attributed.

## Cleanup and what is kept

Removed after the campaign: the source trees `t/` (`git archive` copies; the shared `wasm-tools-transaction`
symlink target is untouched), all binaries `bin/` (13 GB; rebuilds are byte-identical, see the s0 md5 check),
target dirs, Optane data dirs, the scratch branches `scratch/la-gate-inline-2026-11-28` (`#[inline]` on
`fn thread_stripe()`), `scratch/la-pos-2026-11-28` (`#[inline(always)]` -> `#[inline(never)]` on
`PersistentOffset::read_field`, `addressing/offset.rs`) and `scratch/la-neg-2026-11-28` (swap of
`UserPermitStripes::freeze` and `observe` in `user_permits.rs`), and their worktree. None was merged. Kept on Selene
(2.5 GB): `ev/` (runs, statistics, verdicts, disassembly diffs, coverage profiles and hot sets; the
`*.hot.json` files are gzipped, so gunzip them before re-running `la-verdict.py`), `jit/` (serialized modules),
`scripts/`, and `ev/queue-scripts/` (the exact batch scripts that ran).

Follow-ups (1)-(3) of 2026-11-28 are done; see the 2026-11-29 section below.

## Follow-ups 2026-11-29 (main line eee0c63027)

All with 30 random layouts plus the unshuffled link (seeds 0..30). Warm cases: 3 runs per layout. Cold
cases: 9 runs per layout. 5,580 runs, all ok. Evidence on Selene: `ev/fix1/`, `ev/f2m/`, `ev/u30/`,
`ev/fix0-624699505e/` (the first candidate), `ev/suite-8c81ed8168/` (lib suites).

### 1. The N1 read-path cost: fixed by one attribute

`fix/direct-read-inlining-2026-11-29` (`66c137ef70`; measured as `8c81ed8168`, the same tree before the
commit message was reworded): `#[inline(always)]` on `StableReadRange::with_range`
(`block_region/immutable_read.rs`) only.

- A first candidate (`624699505e`) also put `#[inline]` on the `ImmutableMappedRange::with_range` forwarder and
  on `<DirectReadCacheGuard as Drop>::drop`. On the main line the guard's drop is already inline (no
  out-of-line symbol in `eee0c63027`), and the forwarder is not on the path, so both were dropped to keep the
  change minimal.

**Disassembly, main vs fix (offset):**
- 39 functions differ; only 2 are on the path.
  - `DirectBorrowedView::read_admitted` (68 -> 113 instructions) now contains the range check and decode.
  - The out-of-line `StableReadRange::with_range::<DirectBorrowedRead, read_admitted::{closure#0}>`
    (82 instructions) is gone.
- On the scalar path the read makes one call (the numeric decode, through the GOT) where the main line made
  two (`with_range`, then the decode).
- The other new `call *` sites in `read_admitted` are error constructors (`ensure!`/`context` paths).
  `la-fndiff.py` counts GOT-relative calls to functions in other codegen units as "indirect" (rustc's no-plt
  default); they are not dynamic dispatch.
- MVCC: 18 functions on the path. The `transaction_*` libcall shims now inline
  `catch_unwind_and_record_trap` (more inlining, no new out-of-line function).
- Table: the same attribute changes inlining on the table read path. `ObjectTableAddressing::read_field`
  grows 169 -> 321 instructions, and `decode_object_numeric_abi`/`decode_object_value` become out-of-line
  calls. The table cases measure +0.5% [-0.5, +1.6] and -0.6% [-1.7, +0.6], i.e. layout.

| case | default link | randomized fix/main | verdict |
| --- | --- | --- | --- |
| offset scalar_precast | -6.7 | **-5.6 [-7.5, -4.1]** | abstraction gain |
| mvcc scalar_precast | -7.6 | **-6.1 [-7.1, -5.0]** | abstraction gain |
| mvcc alias | -6.2 | -3.2 [-4.0, -2.3] | abstraction gain |
| mvcc scalar_cast | +5.1 | -2.1 [-3.4, -0.7] | unresolved (faster) |
| mvcc round_robin | -0.8 | -1.8 [-2.7, -0.8] | unresolved (faster) |
| mvcc array_scalar | +3.1 | -1.7 [-3.3, -0.0] | unresolved (faster) |
| offset alias | -1.4 | -1.2 [-2.3, -0.2] | unresolved (faster) |
| mvcc cold_transactions | -5.4 | -0.8 [-1.9, +0.3] | layout (b) |
| offset array_scalar | -5.6 | -0.2 [-1.3, +0.9] | layout (b) |
| offset cold_transactions | -5.7 | -0.3 [-1.2, +0.6] | layout (a+b) |
| offset round_robin | -1.4 | -0.7 [-1.7, +0.2] | layout (b) |
| offset scalar_cast | -2.0 | -0.0 [-1.1, +1.0] | layout (b) |
| table cold_transactions | +1.0 | -0.6 [-1.7, +0.6] | layout (b) |
| table scalar_cast | -4.8 | +0.5 [-0.5, +1.6] | layout (b) |

No case got slower: the largest upper bound is +1.6% (table scalar_cast). The "unresolved (faster)" rows are
faster, with an upper bound between -1% and 0. The gain on scalar_precast (-5.6% / -6.1%) matches N1's
+4.5% / +3.8%.

### 2. mvcc cold_transactions after F2 (30 layouts, one run set of four trees)

| step | randomized | verdict |
| --- | --- | --- |
| e5541a4fb6 -> 85afd4f89d | +2.0 [+0.8, +3.2] | not attributed (8 merges) |
| 85afd4f89d -> cb4552884d (F2) | +0.9 [-0.3, +2.0] | **layout (b)** (117 / 41 executed changed; JIT identical) |
| cb4552884d -> eee0c63027 (F4) | -0.4 [-1.7, +0.8] | layout |
| e5541a4fb6 -> eee0c63027 | +2.5 [+1.2, +3.8] | cumulative |

With 30 layouts the +3.6% of the 10-layout run is +2.9% [+1.7, +4.1] (e5541a4fb6 -> cb4552884d). F2 is not
the cause. The remaining +2.0% lies in the merges between e5541a4fb6 and 85afd4f89d: logging cost model,
watchdog, N1 in-flight scan, object-commit scaling, offset commit scaling, MVCC domains, logging fairness and
the matrix harness. Naming it needs a per-merge bisection (about 8 more trees); not done yet.

### 3. The small unresolved cumulative cases, 30 layouts (e5541a4fb6 -> eee0c63027)

| case | default link | randomized | verdict | fix vs main (same day, other run set) |
| --- | --- | --- | --- | --- |
| offset alias | +2.6 | +1.6 [+0.4, +2.8] | unresolved | -1.2 [-2.3, -0.2] |
| offset scalar_cast | -2.2 | +1.4 [+0.3, +2.6] | unresolved | -0.0 [-1.1, +1.0] |
| mvcc alias | +1.1 | +2.0 [+0.8, +3.1] | unresolved | -3.2 [-4.0, -2.3] |
| mvcc scalar_cast | +7.5 | +2.7 [+0.9, +4.3] | unresolved | -2.1 [-3.4, -0.7] |

With 30 layouts all four are small but real slowdowns (lower bounds +0.3 to +0.9%), below the "abstraction
cost" threshold (lower bound > 1%) and under 3% at the point estimate. mvcc scalar_cast's upper bound is
+4.3%. With the fix, the last column more than cancels both alias cases and mvcc scalar_cast. That is an
estimate from two different run sets, not a measured fix-vs-e5541a4fb6 comparison.

### Lib suites of the fix (offset and MVCC rows of the 2026-11-27 matrix)

`cargo test -p wasmtime --lib`, the feature mapping of `fm27-job.sh`, `-j 24 --test-threads 32`, three rows at
a time on node 1 (`ev/queue-scripts/la-suite.sh`, `ev/suite-8c81ed8168/`). All 13 rows compile, and every
test passes except one, which also fails on the main line:

| row | passed / failed / ignored |
| --- | --- |
| offset | 2764 / 1 / 23 |
| offset + mvcc | 2945 / 1 / 24 |
| offset + undo + mvcc | 2982 / 1 / 60 |
| offset + redo + mvcc | 2984 / 1 / 60 |
| gcmoving | 2800 / 1 / 25 |
| gcmoving + redo + mvcc | 3021 / 1 / 63 |
| optimistic-validation + offset + undo | 2752 / 1 / 62 |
| timestamp-ordering + mvcc + offset + redo | 2959 / 1 / 60 |
| mvcc | 2675 / 1 / 24 |
| parallel + mvcc | 2680 / 1 / 26 |
| parallel + undo + mvcc | 2706 / 1 / 61 |
| nowait-abort + mvcc | 2649 / 1 / 24 |
| wound-wait + mvcc | 2660 / 1 / 24 |

The one failure is in every row: `runtime::transaction::benchmark::object::tests::object_cells_run_and_check_their_invariants`
(matrix harness, `db325e5527`). Its assertion `record.metrics.gc.barriers > 0` failed for a different GC
cell (`gc: true, workers: 1`; HotKey, DisjointWrites, WriteSkew) in different rows. That check needs at least
16 write commits inside a 100 ms measurement window.

It is not caused by the fix:
- The test passes alone on both trees.
- With the full offset+mvcc suite run alone, one at a time, it fails on the fix (`seq1`) and on main
  `eee0c63027` (`seq2`, DisjointWrites); see `ev/suite-main-check/`.
- A first main run while two fix suites were also running passed (2946 / 0 / 24).

So it is a load-dependent test on the main line, and its owner should look at it (window or interval). The
other counts equal main's offset+mvcc count (2946 = 2945 + 1); the attribute adds no test.

Cleanup (2026-11-29): trees, binaries, target dirs and the test TMPDIRs are removed again. `ev/` (3.8 GB with
`jit/`; hot sets gzipped) and `scripts/` are kept.
