> Part of the [component interface manual](00-overview.md). Describes commit `51100ce5e6`; passages marked **changing** are affected by the freeze changes listed in the overview (0.5).

# 5. Guest-facing interface: Wasm extensions, guest SDK, rewriters, and the host API

This section describes what a guest program sees and what an embedder calls.
It covers five interfaces, from the lowest level up:

1. the Wasm-level extensions (instructions, types, declarations);
2. the `twasm_intrinsics` import ABI used by Rust guests;
3. the Rust SDK and the Rust rewriter (`twasm-rust`);
4. the Kotlin toolchain (`twasm-kotlin`);
5. the host (embedder) API on `Store`, `Instance` and `Linker`.

All paths are relative to the repository root at commit `51100ce5e6`, unless
they start with `wasm-tools-transaction/` (the parser fork, a sibling of the
repository root, commit `048b5f89b`) or `wasm-persistence/` (the reference
proposal and OCaml interpreter, also a sibling).

Conventions: "tfunc" means a function whose type carries the transaction flag.
"Transactional context" means the body of a tfunc or the main arm of a
`tblock`. "Persistent" means reachable after a restart; "transactional" alone
means commit/abort semantics only.

---

## 5.1 Wasm-level contract

### Purpose

The extensions add a second, transactional namespace beside every ordinary
Wasm entity (functions, globals, memories, tables, GC types). Code in a
transactional context reads and writes that namespace with commit/abort
semantics. The reference definition is
`wasm-persistence/proposals/simple-transactions/MVP.md`. This fork implements
it in the parser fork and lowers it in Cranelift.

### Files and key types

| Concern | Location |
| --- | --- |
| Operator list (`@transaction` group) | `wasm-tools-transaction/crates/wasmparser/src/lib.rs:247-344` |
| Binary decoding, `0xFA` prefix | `wasm-tools-transaction/crates/wasmparser/src/binary_reader.rs:1156,1172-1272,1274-1404` |
| Transactional composite types | `wasm-tools-transaction/crates/wasmparser/src/readers/core/types.rs:2526-2548` |
| `tref` value type and permission byte | `wasm-tools-transaction/crates/wasmparser/src/readers/core/types.rs:2157-2183`, `TransactionRefPermission` at `:1062-1100` |
| Import/export kinds `0x41/0x42/0x43/0x53` | `wasm-tools-transaction/crates/wasmparser/src/binary_reader.rs:266-269` |
| Memory namespace bit | `wasm-tools-transaction/crates/wasmparser/src/readers/core/memories.rs:21-30` |
| Validator rules | `wasm-tools-transaction/crates/wasmparser/src/validator/operators.rs` (lines cited below) |
| Cranelift lowering of `tblock`/`ttry`/`tfail` | `crates/cranelift/src/translate/code_translator.rs:376-417` |
| Module environment (`tmemories`, `tglobals`, `persistent`) | `crates/environ/src/module.rs:315,343,349`; `crates/environ/src/types.rs:2038` |
| Global flags, `pglobal` | `docs/shisoft/transactional-globals.md` |
| Permissions, identity | `docs/shisoft/transaction-object-identity-and-lifetimes.md`, `docs/shisoft/transactional-wasm-runtime-core-design.md:1125-1190` |

### Encoding namespace

All transactional instructions use the one-byte prefix `0xFA`, followed by a
LEB128 sub-opcode. The proposal writes this prefix as `PP` because it is
provisional (`MVP.md:995-1000`). The sub-opcode reuses the ordinary opcode of
the counterpart instruction where one exists.

| Family | Encoding | Examples |
| --- | --- | --- |
| Core counterparts | `0xFA <core opcode>` | `tcall` `0xFA 0x10`, `return_tcall` `0xFA 0x12`, `tblock` `0xFA 0x02`, `ttry` `0xFA 0x04`, `tfail` `0xFA 0x0F`, `tglobal.get/set` `0xFA 0x23/0x24`, `i32.tload` `0xFA 0x28` ... `i64.tstore32` `0xFA 0x3E`, `tmemory.size/grow` `0xFA 0x3F/0x40` |
| `tref` basics | `0xFA 0x50`-`0x56` | `tref.null`, `tref.is_null`, `tref.tfunc` (`0x52`), `tref.eq`, `tref.as_non_null`, `br_on_tnull`, `br_on_tnon_null` |
| GC counterparts | `0xFA` + sub-opcode whose low byte is `0x7B`; the GC opcode is in the upper bits | `tstruct.new` (GC `0x00`), `tref.cast_read` (`0x1F`), `tref.cast_write` (`0x20`) |
| Bulk counterparts | low byte `0x7C` | `tmemory.copy` (`0x0A7C`), `tmemory.fill` (`0x0B7C`), `ttable.*`, `tdata.drop` |
| SIMD counterparts | low byte `0x7D` | `v128.tload*`, `v128.tstore*` |

Type and declaration encodings:

| Entity | Encoding |
| --- | --- |
| tfunc type | `0xE0 0x7D` + ordinary func type (sets `FuncType::transaction`) |
| `tstruct` / `tarray` | `0xDF 0x7D` / `0xDE 0x7D` + ordinary struct/array body |
| `tref` value type | `0xE3 0x7D` (nullable) or `0xE4 0x7D` (non-null), heap type, then a permission byte: `0` none, `1` read, `2` write |
| Abstract transactional heap types | `0xEA 0x7D` (`tarray`) ... `0xF3 0x7D` (`tnofunc`) |
| `tmemory`, `ttable` | ordinary limits with flag bit `0x40` set |
| `global` / `tglobal` / `pglobal` | flags `0x00/0x01`, `0x40/0x41`, `0x50/0x51` (immutable/mutable) |
| Import/export kind | `ttable 0x41`, `tmemory 0x42`, `tglobal 0x43`, `pglobal 0x53` |

`0x10` (persistence) without `0x40` (transactional) is malformed. A `pglobal`
import cannot be satisfied by a `tglobal` export and vice versa
(`transactional-globals.md`, "Encoding and access"). `tglobal` and `pglobal`
share one index space and the same `tglobal.get`/`tglobal.set` opcodes.

### Instruction reference

| Construct | Stack type | Validation rule | Runtime semantics |
| --- | --- | --- | --- |
| `tfunc` | as its type | body is a transactional context (`operators.rs:443-444`) | Called from the host or ordinary code: starts a transaction; normal return commits; trap or uncaught `tfail` aborts. Called from a tfunc: joins the caller's transaction (flat nesting). |
| `call` / `return_call` | as callee | callee must not be a tfunc: `"call must target a normal function"` (`operators.rs:3314-3329`) | ordinary call |
| `tcall` / `return_tcall` | as callee | callee must be a tfunc: `"tcall must target a transactional function"` (`:3330-3345`) | allowed in ordinary code, where it starts a transaction. `return_tcall` stays in the same transaction. |
| `tcall_ref`, `tcall_indirect` and return forms | as callee | type must be a tfunc type (`:3382`, `:3400`); ordinary table requires `flags=0` (`:3445`, `:3485`) | as `tcall`, through a reference or table |
| `tblock bt ... else ... end` | `bt` | sets transactional context (`:2479-2487`). `else` is mandatory in binary: `"transaction control requires an \`else\` handler"` (`:3240-3248`). Handler receives `bt` params plus `i32` code (`:3115-3135`). | Starts a transaction if none is running. Exit commits. On failure control enters `else` with the abort code; Wasmtime restores the entry local snapshots. |
| `ttry bt ... else ... end` | `bt` | does not set transactional context (`:2488-2494`) | Does not start a transaction. Its `else` catches failures of transactional calls made inside it (`MVP.md:900-909`). |
| `tfail` | `[i32] -> []` (unreachable after) | transactional context only (`:2495-2500`) | Fails the current transaction with the code. Uncaught at the host boundary it becomes an error (see 5.5). |
| `tglobal.get` | `[] -> [t]` | mutable globals need a transactional context (`:2501-2508`) | reads staged/committed value; joins the read set |
| `tglobal.set` | `[t] -> []` | transactional context only (`:2509-2514`) | staged; published on commit; `pglobal` publishes the reachable object graph as a persistent root |
| `*.tload`, `*.tstore`, `tmemory.*` | as ordinary | transactional context; memory operand indexes `tmemory` space | byte ranges join read/write sets at granule size (64 B in the Rust allocator's assumption, `crates/transaction-sdk/src/alloc.rs:12`) |
| `tstruct.*`, `tarray.*` | as GC counterparts | operand `tref` must carry `read` (gets) or `write` (sets) permission | object-granule access |
| `tref.cast_read` / `tref.cast_write` | `[tref] -> [tref]` | transactional context only (`:2937-2944`) | dynamic acquisition point; same identity, upgraded permission type-state |
| `tref.eq` | `[tref tref] -> [i32]` | | identity comparison of transactional references |

Permission rules (`transactional-wasm-runtime-core-design.md:1125-1190`):

- A fresh `tref` read from a global or field has permission `none`.
- Field access needs a permissioned type; `tarray.len` is the one exception.
- Permissions are transaction-scoped. A `tblock` handler that starts its own
  transaction strips permissions from its results (`operators.rs:3120-3126`).
- Returning a reference to ordinary code never exports write authority.
  Scalars returned from a transaction are plain copies.

Persistence roots: only committed `pglobal` values are durable roots. A
committed `tglobal` keeps its graph alive in the volatile transactional heap
and resets to its initializer on reopen. Checked storage accepts only
transactional any-hierarchy object references (and nullable `textern`) as
persistent roots (`crates/wasmtime/src/runtime/transaction/reopen.rs:106-121`).

### Worked example

`examples/transaction_storage.wat` is the smallest complete module. It
declares a `pglobal` root, initialises it in a tfunc called from `start`
through a `tblock`, and exports `balance`, `withdraw` and `aliases` as tfuncs.
The ordinary export `abort` shows explicit failure:

```wat
(func (export "abort") (param $amount i64) (result i32)
  (tblock (result i32)
    ((drop (tcall $withdraw (local.get $amount))) (tfail (i32.const 7)))
    (else)))   ;; handler leaves the i32 code (7) as the result
```

`withdraw` joins the `tblock`'s transaction, `tfail` aborts it, and the
handler returns 7. The withdrawal is rolled back.

---

## 5.2 The `twasm_intrinsics` ABI

### Purpose

Rust cannot emit transactional opcodes. The SDK instead calls a small set of
imported functions in the module `twasm_intrinsics`. The rewriter recognises
each import, removes it, and replaces each call with real instructions. A
rewritten module has no `twasm_intrinsics` imports left.

### Files

- Declarations: `crates/transaction-sdk/src/marker.rs:8-21` (wasm32 only; host
  builds get stubs that panic or do nothing).
- Recognition and lowering: `crates/transaction-tools/src/rust/rewrite.rs:13-17`
  (names), `:53-59` (`IntrinsicKind`), `:2555-2570` (`intrinsic_kind`),
  `:686-712` (lowering), `:2195-2215` (taint analysis).

### Import table

| Import | Wasm signature | SDK wrapper | Lowered to | Status |
| --- | --- | --- | --- | --- |
| `__twasm_persistent_addr_mut` | `(i64) -> i32` | `marker::persistent_addr_mut(PersistentId) -> *mut u8` (`marker.rs:24`) | `i64.const 0x0fff_ffff_ffff_ffff; i64.and; i32.wrap_i64; i32.const 0x8000_0000; i32.or`. The result is a tagged persistent pointer. | stable |
| `__twasm_mark_transaction_func` | `() -> ()` | `marker::mark_transaction_func()` (`marker.rs:38`) | deleted. The enclosing function becomes a tfunc. | stable |
| `__twasm_mark_persistent_arg` | `(i32) -> ()` | `marker::mark_persistent_arg(index)` (`marker.rs:46`) | deleted. Parameter `index` is treated as a persistent pointer. The argument must be an `i32.const` directly before the call, or a local last set from an `i32.const`. | stable |
| `__twasm_abort` | `(i32) -> ()` | `marker::abort(code) -> !` (`marker.rs:60`), `Tx::abort` | `tfail` | stable |
| `__twasm_chunk_hint_get` | `() -> i32` | `marker::chunk_hint()` | `tglobal.get $hint` in transactional code; `i32.const 0` elsewhere | stable (landed after `51100ce5e6`) |
| `__twasm_chunk_hint_set` | `(i32) -> ()` | `marker::set_chunk_hint(base)` | `tglobal.set $hint` in transactional code; `drop` elsewhere | stable (landed after `51100ce5e6`) |
| `__twasm_tx_depth_get` | `() -> i32` | `marker::transaction_depth()` | `tglobal.get $depth` in transactional code; `i32.const 0` elsewhere | stable (landed after `51100ce5e6`) |
| `__twasm_tx_depth_set` | `(i32) -> ()` | `marker::set_transaction_depth(depth)` | `tglobal.set $depth` in transactional code; `drop` elsewhere | stable (landed after `51100ce5e6`) |

The chunk-hint and transaction-depth intrinsics are guest slots
(`GuestSlot` in `crates/transaction-tools/src/rust/rewrite.rs`): the rewriter
appends one mutable, non-persistent `i32` `tglobal` per slot to the module's
global section, so an aborted transaction also rolls back the allocator's
chunk hint and the `transaction!` nesting depth. It fails with `"the guest slot
intrinsics require a module with a global section"` when the input has no
global section. On wasm32 the SDK keeps no ordinary-memory copy of either
(`crates/transaction-sdk/src/alloc.rs`); host builds keep a static depth.

Any other function import from `twasm_intrinsics` is rejected:
`"unsupported twasm_intrinsics function import {name}"` (`rewrite.rs:468`).

### How to add an intrinsic

1. Declare it in `marker.rs` inside the `#[link(wasm_import_module =
   "twasm_intrinsics")]` block with a `__twasm_` link name. Add a public
   wrapper with a non-wasm32 fallback so the SDK stays host-testable.
2. In `rewrite.rs`, add a name constant, an `IntrinsicKind` variant and a
   match arm in `intrinsic_kind`.
3. Lower it in `rewrite_function_body`, inside the `Operator::Call` arm. Keep
   the analysis stack consistent: pop one entry per parameter and push one
   per result, tainted only if the result is a persistent pointer.
4. Mirror its stack effect in `analyze_function_taints_for_body`. Both matches
   are on `Option<IntrinsicKind>`, so the compiler reports any arm you missed.
5. Decide what happens outside a transactional context. The chunk-hint change
   is the model: a plain fallback there, a transactional instruction inside.
6. If it needs new module entities (globals, types), count them in
   `analyze_module` and emit them in `rewrite_module`. The chunk-hint diff does
   this for its `tglobal`.
7. Add WAT tests to `crates/transaction-tools/tests/rewrite_tmemory.rs`. An old
   rewriter rejects the new import by name, so a version mismatch fails loudly.

---

## 5.3 Rust guest SDK (`wasmtime-transaction-sdk`)

### Purpose

The SDK lets ordinary `no_std` Rust (with `alloc`) keep data in transactional
linear memory (`tmemory`). Guests use normal `Vec`, `String`, `Box` and
`BTreeMap`. Persistence comes from the allocator and the rewriter, not from
special collection types.

### Files and key types

| Item | Location | Notes |
| --- | --- | --- |
| `transaction!` | `crates/transaction-sdk/src/lib.rs:30-38` | enters allocation mode, marks the function, binds a `Tx` |
| global allocator | `lib.rs:21-23` | `TxAllocator`, wasm32 only |
| `Tx<'tx>` | `src/tx.rs:6-68` | `root_ref`, `root_mut`, `abort`, `write_root` |
| `StaticRoot<T>`, `Root<T>`, `PersistentRoot<T>` (sealed) | `src/root.rs:12,43,70` | root identity |
| `PRef<'tx,T>`, `PMut<'tx,T>` | `src/root.rs:94,113` | `as_ref()`, `as_mut()` |
| `Persist` trait, `PersistField` | `src/persist.rs:1-65` | unsafe marker with layout metadata |
| `PersistentId`, `PersistentIdKind` | `src/id.rs` | 4-bit kind, 60-bit payload |
| `TxAllocator`, `enter_transaction`, `CHUNK_BYTES`, `current_chunk` | `src/alloc.rs:85,101,16,436` | |
| `#[derive(Persist)]`, `#[txn_func]` | `crates/transaction-sdk-macros/src/lib.rs:14,22` | |

### Signatures

```rust
macro_rules! transaction { ($tx:ident, $body:block) => { ... } }

impl<'tx> Tx<'tx> {
    pub unsafe fn from_marker() -> Self;
    pub fn root_ref<'b, T: Persist>(&'b self, root: &(impl PersistentRoot<T> + ?Sized)) -> PRef<'b, T>;
    pub fn root_mut<'b, T: Persist>(&'b mut self, root: &(impl PersistentRoot<T> + ?Sized)) -> PMut<'b, T>;
    pub fn abort(&mut self, code: u32) -> !;
    pub fn write_root<T: Persist>(&mut self, root: &(impl PersistentRoot<T> + ?Sized), value: T);
}

impl<T: Persist> StaticRoot<T> { pub const fn new() -> Self; pub fn id(&self) -> PersistentId; }
impl<T: Persist> Root<T> {
    pub const fn from_id(id: PersistentId) -> Self;
    pub const fn tmemory_offset(offset: u32) -> Self;
}

pub unsafe trait Persist: Sized + 'static {
    const TYPE_NAME: &'static str;
    const SIZE: usize = size_of::<Self>();
    const ALIGN: usize = align_of::<Self>();
    const FIELDS: &'static [PersistField] = &[];
}

pub fn marker::abort(code: u32) -> !;
```

### Contracts

- **Transaction scope is the whole function.** `transaction!` calls
  `mark_transaction_func`, and the rewriter turns the entire enclosing
  function into a tfunc. Code before the macro in the same function also runs
  inside the transaction. An exported function that uses `transaction!`
  becomes an exported tfunc.
- **Roots.** Declare roots as `static ROOT: StaticRoot<T> =
  StaticRoot::new();`. The static's linked address is used as an offset into
  `tmemory`. Its ordinary bytes are never accessed. `Root::tmemory_offset` is
  for a fixed, hand-chosen layout. The linked layout is part of the
  persistence ABI. A rebuild that moves statics needs a data migration
  (`docs/shisoft/transactional-rust-heap-allocator-design.md`, "Allocator
  Metadata").
- **Borrowing.** `PRef`/`PMut` borrow the `Tx`. A doc-test checks that a
  `PMut` cannot escape the macro (`tx.rs:24-38`, `compile_fail`).
- **`write_root`** copies a fresh value byte by byte and `forget`s it. It
  never drops the old value.
- **Allocation.** `TxAllocator` routes to the persistent heap while the
  transaction depth is above zero, and to a volatile bump heap above
  `__heap_base` otherwise. The persistent heap is a chain of chunks (16 KiB
  default) claimed from one cursor. Each chunk has a 64-byte header
  `[bump, end]`. Dealloc is a no-op. `realloc` grows in place when it can.
  `TWASM_ALLOC_CHUNK_BYTES` overrides the chunk size at guest build time. It
  must be a multiple of 64 and at least 128.
- **`#[derive(Persist)]`** requires a non-generic struct with `#[repr(C)]` or
  `#[repr(transparent)]`. Every field type must be `Persist`. It emits a
  `twasm.persist` custom-section record (`TPRS`, version 1, name). Errors:
  `"Persist can only be derived for non-generic structs"`, `"Persist can only
  be derived for structs; enums and unions are unsupported"`, `"Persist derive
  requires #[repr(C)] or #[repr(transparent)]"`.
- **`#[txn_func]`** takes no arguments (`"txn_func attribute does not accept
  arguments"`). It inserts `mark_transaction_func()` and one
  `mark_persistent_arg(i)` per `&mut` parameter (including `&mut self`). It
  also adds `T: Persist` bounds for those parameters.
- **Host builds.** Dereferencing a persistent reference outside wasm32
  panics: `"persistent references are only materialized for wasm32
  transaction guests"`.

### Example (`examples/transaction-rust/accounts/src/lib.rs`)

```rust
#[derive(Persist)] #[repr(C)]
pub struct Bank { pub balances: Vec<i64> }
static BANK: StaticRoot<Bank> = StaticRoot::new();

#[unsafe(no_mangle)]
pub extern "C" fn withdraw(id: u32, amount: i64) -> i64 {
    wasmtime_transaction_sdk::transaction!(tx, {
        let bank = tx.root_mut(&BANK);
        match bank.as_mut().balances.get_mut(id as usize) {
            Some(b) if *b >= amount => { *b -= amount; *b }
            Some(_) => abort(INSUFFICIENT_FUNDS),
            None => abort(NO_SUCH_ACCOUNT),
        }
    })
}
```

The crate is a `cdylib`. Its `build.rs` sets `--initial-memory`, because the
allocator does not grow `tmemory` (see Limits). Other guests in
`examples/transaction-rust/` are `bank` (`#[txn_func]`), `heap` (`String`,
`Vec`), `kv` (`BTreeMap`), `lanes` (per-worker lists, reports
`current_chunk`) and `pressure` (all scalar widths).

---

## 5.4 Rust rewriter (`twasm-rust`)

### Purpose

The rewriter turns the `wasm32-unknown-unknown` output of an SDK guest into a
transactional module. It removes intrinsics, creates tfuncs, adds a
transactional copy of linear memory, and routes persistent accesses to it.

### Files and entry points

| Item | Location |
| --- | --- |
| CLI `twasm-rust {inspect, rewrite, build}` | `crates/transaction-tools/src/rust/cli.rs:10-40` |
| `build` driver | `cli.rs:80-124` |
| `pub fn rewrite_module(&[u8]) -> Result<(Vec<u8>, RewriteReport)>` | `src/rust/rewrite.rs:155` |
| `RewriteReport` (serialised as JSON) | `rewrite.rs:30-51` |
| Module analysis | `analyze_module`, `rewrite.rs:432` |
| Per-function rewrite | `rewrite_function_body`, `rewrite.rs:561` |
| Clone set | `transactional_clones`, `rewrite.rs:1447` |
| Call routing | `call_target`, `rewrite.rs:1409` |
| Memory cap | `capped_memory_type`, `rewrite.rs:1500` |
| `pub fn inspect_module` (reads `twasm.persist`) | `src/rust/metadata.rs:16` |
| Library re-exports | `crates/transaction-tools/src/lib.rs:35-39` |

```text
twasm-rust inspect <input.wasm>                        # prints MetadataReport JSON
twasm-rust rewrite <input.wasm> -o <out.wasm> [--report r.json]
twasm-rust build --manifest-path <Cargo.toml> -o <out.wasm> [--release] [--report r.json]
```

`build` runs `cargo build --target wasm32-unknown-unknown --target-dir target`,
reads `target/wasm32-unknown-unknown/<profile>/<package_with_underscores>.wasm`,
rewrites it and writes the output. The target directory is relative to the
current directory.

### Pipeline

1. **Analyse.** Record intrinsic imports and drop them from the function index
   space. Find functions that call `__twasm_mark_transaction_func`. Record
   `mark_persistent_arg` parameters. Compute return taints and
   parameter-store taints to a fixed point (`recompute_function_return_taints`).
2. **Clone.** Every defined function reachable by direct `call`/`return_call`
   from a marked function, and not itself marked, gets a tfunc clone. Clones
   are appended after the last function, in source order.
3. **Types.** For each source type used by a tfunc or clone, append a tfunc
   type with the same params and results.
4. **Memory.** The single source memory stays as ordinary memory 0. An
   identical `tmemory` 0 is added. Both are capped at 32,768 pages (2 GiB), so
   bit 31 is never a valid offset. Every data segment is emitted twice, once
   in each namespace, and the data count is doubled.
5. **Bodies.** In ordinary functions, accesses stay plain. In tfuncs and
   clones:
   - an access through a proven persistent pointer is untagged
     (`i32.xor 0x8000_0000`) and becomes `*.tload`/`*.tstore`/`tmemory.copy`;
   - any other access dispatches at run time:
     `addr < 0 ? untag; tload : load`. The same applies to stores,
     `memory.copy` and `memory.fill`, and mixed copies become byte loops.
6. **Calls.** A call to a marked function is a `tcall` from anywhere. From an
   ordinary caller this starts a transaction. In transactional code a call to
   a function that has a clone becomes a `tcall` to the clone. Everything else
   stays a `call`. `return_call` maps the same way to `return_tcall`.
7. **Custom sections.** `name` is dropped. Others pass through.

Taint (persistent-pointer) tracking follows locals, arithmetic, full-width
`i32.load` from a tainted address, out-parameters and return values. It does
not follow narrow loads or pointers spilled to memory and reloaded. The
pointer tag makes a missed taint a trap rather than a silent wrong read
(`docs/shisoft/transactional-rust-heap-allocator-design.md`, "Persistent
Pointer Tagging").

### Rejections

| Message | Cause |
| --- | --- |
| `unsupported non-core wasm module` | component input |
| `unsupported twasm_intrinsics function import {name}` | unknown intrinsic |
| `native transaction rewrite does not support an imported source memory` | imported memory |
| `native transaction rewrite requires exactly one source memory, found {n}` | multi-memory or none |
| `native transaction rewrite requires an unshared 32-bit memory with 64 KiB pages` | memory64, shared, custom page size |
| `memory minimum of {n} pages exceeds the 32768-page limit that keeps persistent pointers tagged` | initial memory above 2 GiB |
| `persistent pointer escapes to imported function {callee} from function index {caller} with tainted args [...]` | passing a persistent pointer to a host import. Allowed when the call is followed directly by `unreachable`, the panic path. |
| `persistent pointer escapes to unrecognized call in function index {i}` | tainted operand to `call_indirect`, `call_ref` or their return forms, or `return_call` to an intrinsic |
| `persistent arg marker refers to non-parameter {p} in function index {i}` | bad `mark_persistent_arg` index |
| `expected i32.const before __twasm_mark_persistent_arg in function index {i}` | non-constant marker argument |
| `obsolete shisoft.transaction.objects metadata is not accepted` | old metadata format |
| `function return taint analysis did not converge` | analysis limit |

A module with no markers and no `persistent_addr_mut` import passes through
unchanged except for the `name` section (`rewrite_module_is_noop` test).

### Build a Rust guest end to end

```sh
rustup target add wasm32-unknown-unknown
cargo run -p wasmtime-transaction-tools --bin twasm-rust -- \
  build --manifest-path examples/transaction-rust/accounts/Cargo.toml \
  --release --output /tmp/accounts.twasm.wasm --report /tmp/accounts.json
```

Then load it with the host API in 5.6. The tests do exactly this
(`tests/transaction_rust_toolset.rs:36-72`, `:85-112`).

### Tests

- `crates/transaction-tools/tests/rewrite_tmemory.rs` (28 tests): scalar and
  narrow lowering, mixed `memory.copy`, taint through spills, out-params,
  branchy helpers, returns, the import and indirect-call escape rejections,
  unknown intrinsics, clone routing for `return_call`.
- `crates/transaction-tools/tests/{inspect,build_cli,module_layout}.rs`: CLI
  and `twasm.persist` framing.
- `crates/transaction-sdk/tests/macros.rs` (10 tests) and the unit tests in
  `src/{lib,alloc,id,root}.rs`: macro expansion, chunk-size parsing, nesting
  depth, host panics.
- `tests/transaction_rust_simple_transactions.rs`: rewritten `pressure` covers
  every scalar t-op, and `bank` runs on Wasmtime.
- `tests/transaction_rust_toolset.rs`: file-backed recovery of `bank`,
  `pressure`, `heap`, `accounts` and `kv`; abort codes; tag dispatch and
  traps (`rust_untracked_persistent_pointer_dispatches_or_traps`); per-worker
  chunks under contention (`rust_lane_workers_allocate_from_separate_chunks`).
- `tests/transaction_gc_tla/rust_alloc_chunks`: TLC model of the chunk
  allocator.

---

## 5.5 Kotlin toolchain (`twasm-kotlin`)

### Purpose

Kotlin/Wasm (WASI target) produces WasmGC code. The Kotlin toolchain rewrites
annotated classes into `tstruct`/`tarray` objects, annotated properties into
`tglobal`/`pglobal` roots, and `transaction { }` blocks into `tblock`s. It is
packaged so that it can be built outside this repository.

### Files and key types

| Item | Location |
| --- | --- |
| Package, README, limits | `tools/transactional-kotlin/README.md`, `VERIFICATION.md` |
| Kotlin SDK (common) | `tools/transactional-kotlin/kotlin/sdk/src/commonMain/kotlin/twasm/Transaction.kt` |
| Kotlin SDK (marker imports) | `.../sdk/src/wasmWasiMain/kotlin/twasm/TransactionMarkers.kt` |
| Global frontend (Gradle `buildSrc`) | `tools/transactional-kotlin/kotlin/buildSrc/src/main/kotlin/TxnGlobalFrontend.kt` |
| CLI | `tools/transactional-kotlin/src/kotlin/cli.rs:17-90` |
| Build driver | `src/kotlin/driver.rs:87` (`build_project`) |
| Sidecar schema | `src/kotlin/metadata.rs:11-171` (`KotlinSidecar`, version 1) |
| Rewriter | `src/kotlin/rewrite.rs:1035` (`rewrite_kotlin_module`) |
| Marker recognition | `src/kotlin/rewrite.rs:41-91` |
| Reference-profile adapter | `src/kotlin/reference.rs`, `reference_host.rs` |
| In-tree forwarding | `crates/transaction-tools/src/lib.rs:1-4`, `src/kotlin/main.rs` |

### Guest API

```kotlin
annotation class TxnClass          // class becomes a tstruct
annotation class TxnFunc           // function becomes a tfunc
annotation class TxnPersistent     // top-level var -> pglobal (durable root)
annotation class TxnGlobal         // top-level var -> tglobal (volatile)
annotation class TxCopyable
class TransactionAbortedException(val code: Int = 1) : IllegalStateException
inline fun <T> transaction(block: () -> T): T
inline fun abortTransaction(code: Int = 1)
inline fun <reified T> root(name: String): T              // lowered marker
inline fun <reified T> setRoot(name: String, value: T)    // lowered marker
```

`transaction` calls the imports `twasm.transaction.begin`, `end_result` and
`abort_code`. When `end_result` returns false it throws
`TransactionAbortedException(code)`. `abortTransaction` calls
`twasm.transaction.abort`. The frontend replaces each annotated property with
getter/setter stubs, a `twasm.global.initialized` import and an exported
`__txn_global_initialize_<n>` that initialises the property once, inside a
transaction.

### Lowering

| Kotlin construct | Output |
| --- | --- |
| `begin` ... `end_result` | snapshot locals; `tblock`; `else` stores the code, clears the status and restores the snapshots; the status is then pushed as the result |
| `abort` | `tfail` |
| `@TxnFunc` / sidecar `transactionFunctions` | tfunc; callers use `tcall` |
| field read / write on a persistent type | `tref.cast_read` / `tref.cast_write` then `tstruct.get/set` |
| getter / setter of an annotated property | `tglobal.get` / `tglobal.set` |
| field reads between blocks (production build) | routed through generated accessor tfuncs |

### Inputs and outputs

- Input: a Gradle project with one `wasmWasi` executable subproject, and the
  sidecar `twasm.kotlin.json`. The sidecar lists `persistentTypes`,
  `copyableTypes`, `transactionFunctions`, `roots`, the `gcWasm` capture
  policy (`sidecarTypes` or `allModuleGcTypes`) and `denyTypes`. `globals` is
  generated into `build/txnGlobals/twasm.kotlin.json`. Do not write it by hand.
- Output: one `.txn.wasm` module. Optionally also WAT, a JSON report
  (`KotlinRewriteReport`: transaction functions, persistent types, roots,
  rewritten tfuncs, rewritten object ops), and target-check results.

```sh
twasm-kotlin build kotlin --module bank --output dist/bank.txn.wasm \
  --wat dist/bank.txn.wat --report dist/bank.build.json [--mode production]
twasm-kotlin rewrite in.wasm --metadata twasm.kotlin.json --output out.txn.wasm
twasm-kotlin check out.txn.wasm --target wasmtime|simple-transactions
twasm-kotlin inspect --metadata twasm.kotlin.json [--wasm in.wasm]
twasm-kotlin print out.txn.wasm [--output out.wat]
twasm-kotlin run-reference out.wasm --interpreter wasm.exe [--script a.wast]
```

The in-tree tests call the library directly:
`parse_kotlin_sidecar` and then `rewrite_kotlin_module(&input, &sidecar)`
(`tests/transaction_kotlin_apps.rs:46-95`).

### Rejections and limits

- **Binaryen-optimised output cannot be rewritten.** Binaryen strips the GC
  type names that the rewriter maps by. The production build is supported
  only before Binaryen (`tests/transaction_kotlin_apps.rs:38-41`;
  `docs/shisoft/2026-09-08-transactional-kotlin-wasmtime-conceptual-design.md:1051-1054`).
- `exception handling inside Kotlin transaction blocks is not supported yet`;
  `native Kotlin rewrite cannot encode transactional operator throw`.
- `Kotlin return cannot bypass transaction end`; `Kotlin branch cannot bypass
  transaction end`.
- `Kotlin functions containing transaction blocks must not also be @TxnFunc`.
- Nested `transaction { }` blocks do not give independent rollback.
- `@TxnGlobal`/`@TxnPersistent` must be on top-level, explicitly typed,
  non-null reference `var`s with an initializer and no custom accessors or
  delegates. Scalar properties are rejected. Using both annotations is
  rejected.
- Type metadata is partly manual. The build accepts only the template's
  single-subproject layout.
- `unknown Kotlin transaction marker {name}` and `invalid Kotlin transaction
  marker signature for {name}` guard the import ABI.
- The OCaml reference profile (`--target simple-transactions`) is volatile
  only. It rejects `pglobal` and requires output without tables.

### Tests

`crates/transaction-tools/tests/kotlin_{rewrite,metadata,inspect,wasm_shape}.rs`
include the package's own tests. Integration tests are in
`tests/transaction_kotlin_toolset.rs` (18 tests: build, inspect, atomic
global initialisation, inline-block local restore, zero-code abort,
promotion, recovery), `tests/transaction_kotlin_apps.rs` (accounts and kv in
development and production builds) and
`tests/transaction_kotlin_collections.rs`. They need Gradle. Without it they
reuse prebuilt artifacts or skip with a printed message.

---

## 5.6 Host API

### Purpose

The embedder enables transaction support, attaches storage to a `Store`,
instantiates, and calls exports. A call to an exported tfunc is one
transaction.

### Files and signatures

| API | Location |
| --- | --- |
| Cargo feature `transaction` (plus `transaction-mvcc`, `transaction-cc-*`, `transaction-logging-{undo,redo}`, `transaction-address-offset`, `transaction-storage-{optane,cxl}`, `transaction-gc-*`) | `crates/wasmtime/Cargo.toml:173-216` |
| `Store::create_transaction_storage` | `crates/wasmtime/src/runtime/store.rs:1052` |
| `Store::open_transaction_storage` | `store.rs:1158` |
| `Store::configure_transaction_components` | `store.rs:974` |
| `TransactionComponentConfig`, `TransactionStorageConfig`, `TransactionStorageMode`, `TransactionBuildComponents` | `crates/wasmtime/src/runtime/transaction/components.rs:31,88,103,179` |
| `TransactionModuleNamespace`, `Instance::new_with_transaction_module_namespace` | `crates/wasmtime/src/runtime/instance.rs:50,158` |
| `Linker::instantiate_with_transaction_module_namespace` | `crates/wasmtime/src/runtime/linker.rs:1110` |
| Uncaught failure conversion | `crates/wasmtime/src/runtime/func.rs:1777-1786` |
| `Store::transaction_gc` | `crates/wasmtime/src/runtime/store/gc.rs:83` |
| `Store::transaction_persistent_gc`, `TransactionPersistentGcConfig` | `store/gc.rs:157`; `transaction/state.rs:86` |
| Automatic GC: `set_…_schedule`, `request_…`, `…_status`, `poll_…` | `store/transaction_gc_schedule.rs:181,218,233,241` |

```rust
impl<T> Store<T> {
    pub fn create_transaction_storage(&mut self, module: &Module,
        memory_path: impl AsRef<Path>, log_path: impl AsRef<Path>,
        tx_log_blocks: u32) -> Result<()>;
    pub fn open_transaction_storage(&mut self, module: &Module,
        memory_path: impl AsRef<Path>, log_path: impl AsRef<Path>) -> Result<()>;
    pub fn configure_transaction_components(&mut self, module: &Module,
        config: &TransactionComponentConfig) -> Result<()>;
    pub fn transaction_gc(&mut self) -> Result<TransactionGcReport>;
    pub fn transaction_persistent_gc(&mut self,
        config: TransactionPersistentGcConfig) -> Result<TransactionPersistentGcReport>;
    pub fn set_transaction_persistent_gc_schedule(&mut self,
        config: Option<TransactionPersistentGcSchedule>) -> Result<()>;
    pub fn request_transaction_persistent_gc(&mut self) -> Result<()>;
    pub fn transaction_persistent_gc_status(&self) -> TransactionPersistentGcStatus;
    pub fn poll_transaction_persistent_gc(&mut self) -> Result<TransactionPersistentGcStatus>;
}
```

### Storage contract

- Call before any instance exists in the Store. Otherwise: `"transaction
  storage must be configured before creating instances"`. A second call fails
  with `"transaction storage is already configured"`.
- The `Config` must set `retain_wasm_bytecode(true)`. The exact module bytes
  are written to a `<log_path>.module` manifest and checked on open
  (`"persistent module fingerprint mismatch"`).
- `tx_log_blocks` is the log capacity in 512 KiB blocks. It must be nonzero
  and the log does not grow. `create` never overwrites existing files.
  `open` never falls back to creating.
- Paths must be distinct regular files, not symlinks, with existing parent
  directories.
- Rejected modules: cross-engine modules, transactional tables, imported
  `tglobal`s, and persistent roots that are not transactional object
  references (`reopen.rs:84-121`). Optane and CXL backends also reject
  modules that contain a `tmemory`.
- The checked recovery contract covers `pglobal` object roots only. The file
  backend accepts `tmemory` modules, but persistent linear memory is not
  covered by this API (doc comment at `store.rs:1031-1033`). The Rust
  file-backed tests use the test-only helpers
  `wasmtime::_internal::transaction_persistence::{create,open}_file_backed_storage_for_test`
  (`crates/wasmtime/src/lib.rs:628-647`).
- A Store with no storage call runs transactions on volatile, process-local
  storage.
- One module instance per Store. The caller must give the Store exclusive
  access to the files. If setup fails after preflight, discard the Store.
- Instantiation with `Instance::new` or `Linker::instantiate` binds recovered
  roots before `start` and derives the function-identity namespace from the
  module fingerprint. An explicit `TransactionModuleNamespace` is only for
  lower-level embeddings, such as the volatile Kotlin reference profile.

### Calling, aborts, conflicts, retries

- **Entry.** `instance.get_typed_func::<P, R>(&mut store, "name")?.call(&mut
  store, args)`. Calling an exported tfunc starts a transaction. Normal return
  commits it before `call` returns.
- **Abort.** An uncaught `tfail`, including Rust `abort(code)`, returns
  `Err` with the message `uncaught transaction failure with code {code}`.
  Staged state and new allocations are discarded. The error is a formatted
  `wasmtime::Error`, not a typed variant, so hosts match on the text
  (`tests/transaction_rust_toolset.rs:271-285`).
- **Trap.** A trap aborts the transaction and returns the trap as usual.
- **Conflict.** Under concurrency the call returns `Err` whose text contains
  one of `transaction read conflict`, `transaction write conflict`,
  `transaction conflict would wait`, `transaction was conflict-aborted` or
  `transaction MVCC certification conflict`
  (`tests/transaction_rust_toolset.rs:512-523`). The runtime does not retry.
  The caller retries, usually with backoff, as the lanes test does
  (`:597-623`).
- **Poisoned publication.** After an uncertain commit publication, every
  entry fails with `transaction publication requires recovery; discard the
  Store before entering Wasm` (`func.rs:1731-1734`).
- **Kotlin exports** usually catch the abort inside the guest, because Wasm
  exports cannot throw to the host. The examples return a sentinel
  (`Long.MIN_VALUE`) and expose `lastAbortCode()`.

### GC calls

- `transaction_gc()` collects unreachable volatile transactional objects. It
  is deferred (an empty report) while Wasm frames or a transaction are live.
- `transaction_persistent_gc(config)` advances persistent collection at a
  quiescent boundary. It needs checked file storage and exactly one
  participating Store. Use `transactions_allowed` in the report to decide
  whether application calls may run next.
- The schedule APIs run collection automatically between outer calls. No
  background thread is used. The schedule is process-local, so re-enable it
  after reopening.

### Worked example (host side)

From `examples/transaction_storage.rs`:

```rust
let mut config = Config::new();
config.wasm_gc(true).retain_wasm_bytecode(true);
let engine = Engine::new(&config)?;
let module = Module::new(&engine, include_str!("transaction_storage.wat"))?;
let mut store = Store::new(&engine, ());
if create {
    store.create_transaction_storage(&module, dir.join("bank.memory"), dir.join("bank.log"), 64)?;
} else {
    store.open_transaction_storage(&module, dir.join("bank.memory"), dir.join("bank.log"))?;
}
let instance = Instance::new(&mut store, &module, &[])?;
let committed = instance.get_typed_func::<i64, i64>(&mut store, "withdraw")?.call(&mut store, 25)?;
```

Run it with `cargo run --features transaction --example transaction_storage --
create <dir>` and then `-- open <dir>`.

Engine features by guest:

- Rust guests: bulk memory, GC, reference types, function references and tail
  calls (`tests/transaction_rust_toolset.rs:74-83`).
- Kotlin guests: the same plus exceptions, and WASI preview 1 linked. After
  instantiation, call `_start` and then `__txn_global_initialize_<n>`
  (`tests/transaction_kotlin_apps.rs:97-138`).

### Tests

`tests/transaction_storage.rs`, `tests/transaction_reopen.rs`,
`tests/transaction_globals.rs`, `tests/transaction_gc.rs`,
`tests/transaction_reference_boundaries.rs` and
`tests/transaction_persistence_wast.rs`. The proposal WAST corpus runs with
`WASMTIME_TEST_TRANSACTION_WAST=1 cargo test --test wast`. Its status is in
`docs/shisoft/transactional-wasm-wast-ledger.md`.

---

## 5.7 Adding a language toolchain

Both toolchains follow the same pattern. A new language should too.

1. **Mark in source, lower in a post-pass.** Expose transaction boundaries as
   imports from a reserved module. Rust uses `twasm_intrinsics`, Kotlin uses
   `twasm.transaction`, `twasm.root.*` and `twasm.global.initialized`. The
   rewriter must remove every such import and must reject unknown names.
2. **Choose the state model.** Linear-memory languages use `tmemory` with a
   tagged-pointer split (Rust). GC languages use `tstruct`/`tarray` plus
   `pglobal` roots (Kotlin). Only `pglobal` object roots are covered by checked
   recovery today.
3. **Emit tfuncs and `tcall`s only where the validator allows them.** `call`
   cannot target a tfunc. Ordinary code may `tcall`, which starts a
   transaction. `tblock` handlers are mandatory in binary.
4. **Reuse the encoder and validator.** Build on the fork's `wasm-encoder` and
   `wasmparser` (`Instruction::TCall`, `TBlock`, `TFail`, `TGlobalGet`, and so
   on). Validate the output before writing it. `twasm-kotlin check` does this.
5. **Report.** Emit a JSON report like `RewriteReport` so tests can assert the
   shape.
6. **Test.** Add WAT-level rewriter tests under
   `crates/transaction-tools/tests/`. Add an end-to-end test in
   `tests/transaction_<lang>_*.rs` that builds an example, commits, aborts,
   reopens and checks the abort codes. The Kotlin `accounts` and `kv` examples
   mirror the Rust ones for this purpose.

---

## 5.8 Known limits (summary)

| Area | Limit |
| --- | --- |
| Wasm | `0xFA` and the type bytes are provisional, branch-local allocations. Exceptions inside transactions are not designed (`MVP.md:378-410`). |
| Rust SDK | The allocator is append-only: dealloc is a no-op. It does not grow `tmemory`, and allocation past the end traps. Chunk claims serialise on one cursor. The chunk hint is a rolled-back `tglobal`, so an aborted claim no longer leaves two workers sharing a chunk. |
| Rust SDK | Static-root layout is part of the persistence ABI and there is no migration. Images written before pointer tagging are incompatible. |
| Rust rewriter | One unshared 32-bit memory, at most 2 GiB. Indirect calls and `call_ref` from tfuncs reach ordinary originals, so a persistent pointer argument traps or is rejected. Volatile accesses in tfuncs still pay a dispatch check. No persistent pointer may be passed to a host import. |
| Kotlin | No Binaryen-optimised input, no exception handling in blocks, no early return or branch out of blocks, no scalar roots, partly manual metadata, single-subproject Gradle layout. |
| Host | One instance per Store. Exact module bytes on reopen. Fixed log size. No schema migration. No cross-process locking. Abort and conflict errors are strings, not typed. No automatic retry. |

## Open questions

1. **Transaction depth after an abort.** Resolved: on wasm32 the depth is the
   rewriter-provided `tglobal` behind `__twasm_tx_depth_get/set`, which rolls
   back with the aborted transaction; `TRANSACTION_DEPTH` is a host-only static
   (`crates/transaction-sdk/src/alloc.rs`).
2. **Who reads `twasm.persist`?** `#[derive(Persist)]` emits the section and
   `twasm-rust inspect` decodes it. I found no consumer in the rewriter or in
   the runtime.
3. **`ttry` in the toolchains.** The validator and Cranelift implement `ttry`.
   Neither rewriter emits it, and its runtime contract is only described in
   `MVP.md:900-909` and the WAST ledger.
4. **Persistent `tmemory` through the public API.** Public
   `create_transaction_storage` accepts `tmemory` modules on the file backend,
   but its doc comment excludes linear memory from the recovery contract.
   Rust recovery is tested only through the `_internal` helpers. Is a public
   path planned?
5. **Rules for plain memory in tfuncs.** The MVP forbids access to mutable
   non-transactional state in transactional code (`MVP.md:323-328`). The Rust
   rewriter emits plain loads and stores in tfuncs (the dispatch branch), and
   these validate and run. Which validator rule applies in this fork is not
   documented.
6. **Final ABI of the chunk-hint intrinsics.** Resolved: the intrinsics landed
   with the names and signatures above.
