# Transactional Wasmtime does not conform to wasm-persistence@9a1151b4

## Verdict

The current `transaction` branch does not fully implement the simple
transactions specification and tests at `wasm-persistence` commit
`9a1151b41b21187f11feb4fbc561175f9ea751e0`.

The updated proposal suite deterministically reports 151 passing tests, 22
failures, and one ignored test. Nineteen failures exercise specification
surface that changed after the transactional `wasm-tools` fork's current
commit. Three failures are older runtime panics that were already present
against the previous proposal revision.

This is a conformance audit, not a security-severity assessment. No runtime or
parser fixes were made as part of the audit.

## Audit context

- Audit date: 2026-08-17
- Model: OpenAI GPT-5 Codex
- Host: Linux 7.0.0-29-generic, x86_64
- Rust: rustc 1.99.0-nightly (89c61a754 2026-07-23)
- Wasmtime: `511cac5532aa0ad3bc2f7738a33c0af49b527024`, 2026-08-11
- wasm-tools-transaction: `5d9d41f45a0830e9c3a61658d73d1d326873d318`,
  2026-06-16
- Previous wasm-persistence revision tested: `985a14ee`, 2024-10-02
- Current wasm-persistence revision tested:
  `9a1151b41b21187f11feb4fbc561175f9ea751e0`, 2026-08-06

## Repository update status

- `virgil`: updated to `34f6a955b7b22349bb12c8e4ac37e29ee5fcd8b0`.
  Existing untracked files were preserved.
- `virgil.roc`: updated cleanly to
  `156798bee8a8c67b812aa1f3935feeb843fd6bb2`.
- `wasm-persistence`: updated to
  `9a1151b41b21187f11feb4fbc561175f9ea751e0`. Existing deleted papers,
  `.vscode/`, and the untracked `tconflict-tmemory_1.wast` were preserved.
- `wizard-engine`: fetched `origin/transactions` at `c0531e1e` and merged it
  into the local `transactions` branch as `f117b4ee`. The branch is now 14
  commits ahead and zero behind; existing untracked files were preserved. No
  rebase or history rewrite was attempted.

## Relevant specification changes

The material changes between `985a14ee` and `9a1151b4` are:

1. Tables and transactional tables may independently contain `ref` or `tref`
   elements. Table kind can no longer be inferred from element type. The same
   orthogonality applies to `elem` and `telem` segments.
2. `table`/`ttable`, `memory`/`tmemory`, `elem`/`telem`, and `data`/`tdata`
   now use separate index spaces. Transactional instructions consume the
   corresponding transactional index.
3. Table binary types use bit `0x40` in the limits byte for `ttable`, and
   transactional table imports use external kind `0x41`.
4. Element flags use bit `0x20` for `telem` and bit `0x40` for `tref`, making
   segment kind and reference kind independent.
5. `call_indirect`, `tcall_indirect`, and their return forms accept optional
   `flags=n`. The low bit selects the table namespace, with instruction-specific
   defaults. Commit `adf3a8c2` revised the packed flags/table-index encoding.
6. A real structured-transaction test was added as `tblock.wast`; the old
   ordinary-block-in-transaction test became `tfunc_block.wast`.
7. `tglobal.get` is explicitly allowed as a constant instruction and may refer
   to preceding immutable globals.
8. Local rollback after abort is now implementation-defined. This is a
   relaxation, so the existing implementation is not made nonconforming by
   retaining or restoring locals.

Key proposal commits are `31dcf717`, `c7af244c`, `fd08dd88`, `1db34199`,
`a47a650b`, `404f03ca`, `8ee9540d`, `adf3a8c2`, and `9a1151b4`.

## Reproduction

From the Wasmtime checkout, with the sibling `wasm-persistence` checkout at
`9a1151b4`:

```console
$ WASMTIME_TEST_TRANSACTION_WAST=1 cargo test --test wast \
    transaction-proposal -- --test-threads=1 --format terse
running 174 tests
test result: FAILED. 151 passed; 22 failed; 1 ignored; 0 measured; \
    3468 filtered out
```

The 22 failures divide into three groups.

### New-surface parser failures (14)

The following proposal files stop at `(telem (ttable ...))` because the text
parser does not accept a `ttable` selector in an active transactional element
segment:

- `timports.wast`
- `ttable_init.wast`
- `tcall_indirect.wast`
- `tref_is_null.wast`
- `tref_tfunc.wast`
- `ttry-abort-commit.wast`
- `ttable_copy.wast`
- `ttable_set.wast`
- `tbulk.wast`
- `telem.wast`
- `tconflict-basic.wast`
- `tglobal.wast`
- `ttable_get.wast`

`tblock.wast` is the fourteenth parser failure. It stops at the label in
`(ttry $t (result i32) ...)` with `expected an instruction`.

These failures prevent later assertions in the same files, including the new
`flags=n` indirect-call cases, from running.

### New diagnostic-oracle mismatches (5)

These tests reach validation but receive ordinary-namespace diagnostics:

- `ttable.wast`: expected `unknown ttable`, received `unknown table`
- `texports.wast`: expected `unknown ttable`, received `unknown table`
- `tfunc_ptrs.wast`: expected `unknown ttable`, received `unknown table`
- `return_tcall_indirect.wast`: expected `unknown ttable`, received
  `unknown table`
- `tmemory_init.wast`: expected `unknown tdata segment`, received
  `unknown data segment`

These five failures are not, by themselves, proof of different runtime
semantics: their immediate cause is diagnostic text. Together with the parser
and representation evidence below, however, they expose the combined index
spaces in the current implementation.

### Pre-existing runtime failures (3)

- `tarray.wast`: panic, `BUG: gc object out-of-bounds`
- `tstruct.wast`: panic, `BUG: gc object out-of-bounds`
- `tconflict-tmemory_1.wast`: panic, attempted GC-heap access before allocation

Before pulling the new proposal, the same command at `985a14ee` reported 168
passes and five failures out of 173 tests. The three panics above were among
those failures. `tconflict-basic.wast` and `ttry-abort-commit.wast` also failed
at runtime then; their current earlier parser failures mask those older bugs.

## Root-cause evidence

The transactional `wasm-tools` fork predates all proposal changes after
2026-06-16.

1. `../wasm-tools-transaction/crates/wast/src/core/table.rs:56` stores table
   kind as a boolean on the ordinary table representation. Lines 88, 110, and
   121 combine explicit `ttable` syntax with whether the element type starts
   transactional. This directly conflicts with the new orthogonality rule.
2. The `Elem` representation at the same file's line 142 retains no
   `elem`/`telem` kind. Active elements retain only an ordinary table index.
3. `../wasm-tools-transaction/crates/wast/src/core/resolve/names.rs:425`
   resolves `TTableInit`, `TTableCopy`, all other transactional table
   operations, and all indirect calls through the ordinary table namespace.
   `TElemDrop` is likewise resolved through the ordinary element namespace.
4. `../wasm-tools-transaction/crates/wast/src/core/expr.rs:1850` represents all
   indirect-call forms with only `table` and `ty`; there is no flags field.
5. `../wasm-tools-transaction/crates/wasmparser/src/readers/core/tables.rs:68`
   detects a transactional table by peeking for the old `0xf0` element-type
   prefix, then rejects limits bits outside `0b111`. It does not implement the
   new `0x40` table-kind bit.
6. `../wasm-tools-transaction/crates/wasmparser/src/readers/core/data.rs:64`
   discards `0x40`, and the element reader similarly does not retain the new
   independent `0x20`/`0x40` meanings.
7. `../wasm-tools-transaction/crates/wast/src/core/expr.rs:384` explicitly says
   its `tblock` support parses but discards the abort arm until abort-handler
   control flow is modeled.
8. `crates/environ/src/transaction.rs:149` represents transactional objects as
   subsets of ordinary `MemoryIndex`, `GlobalIndex`, `FuncIndex`, and
   `TableIndex` spaces. A remapping layer would be required to preserve the new
   separate module namespaces; the observed proposal failures show that such a
   layer is not currently present end to end.

## Harness inventory drift

The newly renamed `tfunc_block.wast` is absent from the Wasmtime allowlist, so
it is the suite's one ignored test. Running it explicitly succeeds:

```console
$ WASMTIME_TEST_TRANSACTION_WAST=1 cargo test --test wast \
    transaction-proposal/simple-transactions/tfunc_block.wast \
    -- --ignored --exact --format terse
test result: ok. 1 passed; 0 failed; 0 ignored
```

This ignored result is an inventory issue, not a semantic failure.

## Suggested implementation order

1. Update the transactional `wasm-tools` AST, name resolution, binary reader,
   and encoder for separate namespaces and the new table/element encodings.
2. Add indirect-call flags to the AST, validation, encoder/decoder, and
   Wasmtime/Cranelift lowering.
3. Model labeled `tblock`/`ttry` control flow and the abort arm rather than
   discarding it.
4. Adapt Wasmtime module metadata and translation to map separate proposal
   namespaces without treating transactional entities as ordinary-index
   subsets.
5. Add `tfunc_block.wast` to the enabled proposal inventory, then use the full
   proposal suite as the conformance gate.
6. Diagnose the three pre-existing GC/runtime panics independently after the
   updated syntax can reach their assertions.
