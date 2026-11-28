# Layout attribution of Zero A/B shifts (2026-11-28)

Question (user): "Make sure performance degradation comes from layouts, not from different abstraction layers."
Several Zero speed regressions were accepted as "code layout" on indirect evidence: the case does not run the
changed code, or cases moved both ways between builds. This document defines a protocol that separates the two
causes, validates it with controls, and applies it to the accepted shifts. Tools: `scripts/layout-attribution/`
(prefix `la-`). Selene directory: `/mnt/nvme-scratch/shisoft/layout-attr-20261128/` (`ev/` holds the evidence).

STATUS: in progress; sections below are filled as results arrive.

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
| table cold_transactions | 354 | 30 / 2 | 0 | -2.0 [-6.0, +5.7] | -0.4 [-3.2, +1.7] | 6.7% (CV 2.0%) | **layout (b)** |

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
- **Timing**: the layout-randomized difference is -0.4% [-3.2, +1.7]. With the same commits built in this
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
