(module
  (type $Child (tstruct (field (mut i64))))
  (type $Parent (tstruct (field (tref null $Child)) (field (mut i64))))
  (type $Parents (tarray (mut (tref null $Parent))))
  (type $Values (tarray (mut i64)))
  (pglobal $child (mut (tref null $Child)) (tref.null $Child))
  (pglobal $parents (mut (tref null $Parents)) (tref.null $Parents))
  (pglobal $values (mut (tref null $Values)) (tref.null $Values))
  (pglobal $large (mut (tref null $Values)) (tref.null $Values))
  (global $volatile (mut (tref null $Child)) (tref.null $Child))

  (tfunc (export "seed") (param $n i32) (local $i i32)
    (tglobal.set $child (tstruct.new $Child (i64.const 7)))
    (tglobal.set $parents (tarray.new $Parents (tref.null $Parent) (local.get $n)))
    (tglobal.set $values (tarray.new $Values (i64.const 0) (local.get $n)))
    (block $done (loop $build
      (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
      (tarray.set $Parents (tref.cast_write (tglobal.get $parents)) (local.get $i)
        (tstruct.new $Parent (tglobal.get $child)
          (i64.add (i64.const 1000) (i64.extend_i32_u (local.get $i)))))
      (tarray.set $Values (tref.cast_write (tglobal.get $values)) (local.get $i)
        (i64.add (i64.const 7) (i64.extend_i32_u (local.get $i))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $build))))

  ;; Each update publishes one new child, every parent scalar, and the scalar array.
  ;; Parent child edges remain unchanged, retaining aliases predating the child history.
  (tfunc (export "update") (param $n i32) (result i64)
    (local $i i32) (local $v i64) (local $p (tref null $Parent))
    (local.set $v (i64.add (i64.const 1)
      (tstruct.get $Child 0 (tref.cast_read (tglobal.get $child)))))
    (tstruct.set $Child 0 (tref.cast_write (tglobal.get $child)) (local.get $v))
    (block $done (loop $change
      (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
      (local.set $p (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (local.get $i)))
      (tstruct.set $Parent 1 (tref.cast_write (local.get $p))
        (i64.add (i64.add (local.get $v) (i64.const 993)) (i64.extend_i32_u (local.get $i))))
      (tarray.set $Values (tref.cast_write (tglobal.get $values)) (local.get $i)
        (i64.add (local.get $v) (i64.extend_i32_u (local.get $i))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $change)))
    (local.get $v))

  ;; This object escapes only to an ordinary global and stays volatile.
  (tfunc (export "seed_volatile") (param $v i64)
    (global.set $volatile (tstruct.new $Child (local.get $v))))
  (tfunc (export "capture_parent") (result (tref null $Parent))
    (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (i32.const 0)))

  ;; Full oracle, deliberately invoked after measurement for first-touch runs.
  (tfunc (export "verify") (param $n i32) (param $v i64) (result i64 i64)
    (local $i i32) (local $p (tref null $Parent)) (local $sum i64) (local $pads i64)
    (if (i32.ne (tarray.len (tglobal.get $parents)) (local.get $n)) (then unreachable))
    (if (i32.ne (tarray.len (tglobal.get $values)) (local.get $n)) (then unreachable))
    (if (i64.ne (tstruct.get $Child 0 (tref.cast_read (tglobal.get $child))) (local.get $v))
      (then unreachable))
    (if (i64.ne (tstruct.get $Child 0 (tref.cast_read (global.get $volatile))) (local.get $v))
      (then unreachable))
    (block $done (loop $check
      (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
      (local.set $p (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (local.get $i)))
      (if (i32.eqz (tref.eq (tstruct.get $Parent 0 (tref.cast_read (local.get $p)))
        (tglobal.get $child))) (then unreachable))
      (if (i64.ne (tstruct.get $Child 0 (tref.cast_read
        (tstruct.get $Parent 0 (tref.cast_read (local.get $p))))) (local.get $v))
        (then unreachable))
      (if (i64.ne (tstruct.get $Parent 1 (tref.cast_read (local.get $p)))
        (i64.add (i64.add (local.get $v) (i64.const 993)) (i64.extend_i32_u (local.get $i))))
        (then unreachable))
      (if (i64.ne (tarray.get $Values (tref.cast_read (tglobal.get $values)) (local.get $i))
        (i64.add (local.get $v) (i64.extend_i32_u (local.get $i)))) (then unreachable))
      (local.set $sum (i64.add (local.get $sum)
        (tarray.get $Values (tref.cast_read (tglobal.get $values)) (local.get $i))))
      (local.set $pads (i64.add (local.get $pads)
        (tstruct.get $Parent 1 (tref.cast_read (local.get $p)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $check)))
    (local.get $sum) (local.get $pads))

  ;; Selected export: scalar_precast. Checksum rotates accumulated state before adding value + iteration.
  (tfunc (export "scalar_precast") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $c (tref null read $Child)) (local $i i32) (local $sum i64)
    (local.set $c (tref.cast_read (tglobal.get $child)))
    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (tstruct.get $Child 0 (local.get $c)) (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))

  ;; Selected export: scalar_cast. Checksum rotates accumulated state before adding value + iteration.
  (tfunc (export "scalar_cast") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $c (tref null read $Child)) (local $i i32) (local $sum i64)

    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (tstruct.get $Child 0 (tref.cast_read (tglobal.get $child))) (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))

  ;; Selected export: cold_transactions. Checksum rotates accumulated state before adding value + iteration.
  (tfunc (export "cold_transactions") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $c (tref null read $Child)) (local $i i32) (local $sum i64)

    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (tstruct.get $Child 0 (tref.cast_read (tglobal.get $child))) (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))

  ;; Selected export: alias. Checksum rotates accumulated state before adding value + iteration.
  (tfunc (export "alias") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $c (tref null read $Child)) (local $i i32) (local $sum i64)

    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (tstruct.get $Child 0 (tref.cast_read (tstruct.get $Parent 0 (tref.cast_read (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (i32.rem_u (local.get $i) (local.get $n))))))) (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))

  ;; Selected export: host_alias. Checksum rotates accumulated state before adding value + iteration.
  (tfunc (export "host_alias") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $c (tref null read $Child)) (local $i i32) (local $sum i64)

    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (tstruct.get $Child 0 (tref.cast_read (tstruct.get $Parent 0 (tref.cast_read (local.get $host))))) (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))

  ;; Selected export: round_robin. Checksum rotates accumulated state before adding value + iteration.
  (tfunc (export "round_robin") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $c (tref null read $Child)) (local $i i32) (local $sum i64)

    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (tstruct.get $Parent 1 (tref.cast_read (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (i32.rem_u (local.get $i) (local.get $n))))) (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))

  ;; Selected export: array_scalar. Checksum rotates accumulated state before adding value + iteration.
  (tfunc (export "array_scalar") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $c (tref null read $Child)) (local $i i32) (local $sum i64)

    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (tarray.get $Values (tref.cast_read (tglobal.get $values)) (i32.rem_u (local.get $i) (local.get $n))) (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))

  ;; Selected export: own_write. Checksum rotates accumulated state before adding value + iteration.
  (tfunc (export "own_write") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $c (tref null read $Child)) (local $i i32) (local $sum i64)
    (tstruct.set $Child 0 (tref.cast_write (tglobal.get $child)) (local.get $v))
    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (tstruct.get $Child 0 (tref.cast_read (tglobal.get $child))) (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))

  ;; Selected export: volatile. Checksum rotates accumulated state before adding value + iteration.
  (tfunc (export "volatile") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $c (tref null read $Child)) (local $i i32) (local $sum i64)

    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (tstruct.get $Child 0 (tref.cast_read (global.get $volatile))) (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))

  ;; Selected export: empty. Checksum rotates accumulated state before adding value + iteration.
  (tfunc (export "empty") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $c (tref null read $Child)) (local $i i32) (local $sum i64)

    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (local.get $v) (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))

  ;; Dedicated single-version large payload, seeded after graph history setup.
  (tfunc (export "seed_large") (param $n i32) (param $v i64)
    (tglobal.set $large (tarray.new $Values (local.get $v) (local.get $n))))
  (tfunc (export "verify_large") (param $n i32) (param $v i64) (result i32 i64)
    (if (i32.ne (tarray.len (tglobal.get $large)) (local.get $n)) (then unreachable))
    (if (i64.ne (tarray.get $Values (tref.cast_read (tglobal.get $large)) (i32.const 0))
      (local.get $v)) (then unreachable))
    (if (i64.ne (tarray.get $Values (tref.cast_read (tglobal.get $large))
      (i32.sub (local.get $n) (i32.const 1))) (local.get $v)) (then unreachable))
    (tarray.len (tglobal.get $large))
    (tarray.get $Values (tref.cast_read (tglobal.get $large))
      (i32.sub (local.get $n) (i32.const 1))))
  (tfunc (export "array_large") (param $iters i32) (param $v i64) (param $n i32)
    (param $host (tref null $Parent)) (result i64)
    (local $a (tref null read $Values)) (local $i i32) (local $sum i64)
    (local.set $a (tref.cast_read (tglobal.get $large)))
    (block $done (loop $read
      (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
      (local.set $sum (i64.add (i64.rotl (local.get $sum) (i64.const 7))
        (i64.add (tarray.get $Values (local.get $a) (i32.const 0))
          (i64.extend_i32_u (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $read)))
    (local.get $sum))
)
