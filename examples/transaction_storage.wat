(module
  (type $Account (tstruct (field $balance (mut i64))))
  (type $Bank (tstruct
    (field $alice (tref $Account))
    (field $mirror (tref $Account))))
  (pglobal $bank (mut (tref null $Bank)) (tref.null $Bank))
  (tfunc $initialize
    (local $alice (tref $Account))
    (if (tref.is_null (tglobal.get $bank))
      (then
        (local.set $alice (tstruct.new $Account (i64.const 1000)))
        (tglobal.set $bank
          (tstruct.new $Bank (local.get $alice) (local.get $alice))))))
  (func $start
    (tblock ((tcall $initialize)) (else (drop) unreachable)))
  (start $start)
  (tfunc $balance (export "balance") (result i64)
    (tstruct.get $Account $balance
      (tref.cast_read
        (tstruct.get $Bank $alice (tref.cast_read (tglobal.get $bank))))))
  (tfunc (export "aliases") (result i32)
    (local $bank (tref null read $Bank))
    (local.set $bank (tref.cast_read (tglobal.get $bank)))
    (tref.eq
      (tstruct.get $Bank $alice (local.get $bank))
      (tstruct.get $Bank $mirror (local.get $bank))))
  (tfunc $withdraw (export "withdraw") (param $amount i64) (result i64)
    (local $alice (tref write $Account))
    (local.set $alice (tref.cast_write
      (tstruct.get $Bank $alice (tref.cast_read (tglobal.get $bank)))))
    (tstruct.set $Account $balance (local.get $alice)
      (i64.sub (tstruct.get $Account $balance (local.get $alice)) (local.get $amount)))
    (tcall $balance))
  (func (export "abort") (param $amount i64) (result i32)
    (tblock (result i32)
      ((drop (tcall $withdraw (local.get $amount))) (tfail (i32.const 7)))
      (else))))
