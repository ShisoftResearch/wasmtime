(module
  (type $Account (struct (field $balance (mut i64))))
  (import "twasm.transaction" "begin" (func $begin))
  (import "twasm.transaction" "end" (func $end))
  (import "twasm.transaction" "abort" (func $abort (param i32)))
  (import "twasm.global.initialized" "0" (func $initialized (result i32)))
  (func $__txn_global_get_0 (result (ref null $Account)) unreachable)
  (func $__txn_global_set_0 (param (ref null $Account)) unreachable)
  (func (export "run") (result i64)
    (local $result i64)
    call $begin
    i64.const 123
    struct.new $Account
    call $__txn_global_set_0
    call $__txn_global_get_0
    struct.get $Account $balance
    local.set $result
    call $end
    local.get $result)
  (func (export "abortAndRead") (result i64)
    (local $result i64)
    call $begin
    call $__txn_global_get_0
    i64.const 999
    struct.set $Account $balance
    i32.const 7
    call $abort
    call $end
    call $begin
    call $__txn_global_get_0
    struct.get $Account $balance
    local.set $result
    call $end
    local.get $result))
