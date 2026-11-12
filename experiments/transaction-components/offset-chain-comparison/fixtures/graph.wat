(module
  (type $Child (tstruct (field (mut i64))))
  (type $Parent (tstruct (field (tref null $Child)) @PADDING_FIELDS@))
  (type $Parents (tarray (mut (tref null $Parent))))
  (pglobal $child (mut (tref null $Child)) (tref.null $Child))
  (pglobal $parents (mut (tref null $Parents)) (tref.null $Parents))

  (tfunc (export "seed") (param $n i32) (local $i i32)
    (tglobal.set $child (tstruct.new $Child (i64.const 7)))
    (tglobal.set $parents (tarray.new $Parents (tref.null $Parent) (local.get $n)))
    (block $done
      (loop $build
        (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
        (tarray.set $Parents (tref.cast_write (tglobal.get $parents)) (local.get $i)
          (tstruct.new $Parent (tglobal.get $child) @PADDING_VALUES@))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $build))))

  ;; Exactly one native transaction/commit per host invocation. No root or
  ;; parent field is explicitly rewritten by this program after seed.
  (tfunc (export "update") (result i64) (local $value i64)
    (local.set $value (i64.add
      (tstruct.get $Child 0 (tref.cast_read (tglobal.get $child))) (i64.const 1)))
    (tstruct.set $Child 0 (tref.cast_write (tglobal.get $child)) (local.get $value))
    (local.get $value))

  (tfunc (export "read_child") (result i64)
    (tstruct.get $Child 0 (tref.cast_read (tglobal.get $child))))
  (tfunc (export "read_alias") (param $i i32) (result i64)
    (tstruct.get $Child 0 (tref.cast_read
      (tstruct.get $Parent 0 (tref.cast_read
        (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (local.get $i)))))))
  (tfunc (export "capture_parent") (result (tref null $Parent))
    (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (i32.const 0)))
  (tfunc (export "read_host_alias") (param $p (tref null $Parent)) (result i64)
    (tstruct.get $Child 0 (tref.cast_read
      (tstruct.get $Parent 0 (tref.cast_read (local.get $p))))))
  (tfunc (export "verify_host_alias") (param $p (tref null $Parent)) (result i32)
    (i32.and
      (tref.eq (local.get $p)
        (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (i32.const 0)))
      (tref.eq (tstruct.get $Parent 0 (tref.cast_read (local.get $p))) (tglobal.get $child))))

  ;; Each repeat export has one transaction containing all iterations. The
  ;; indexed alias load stays inside the loop and contributes to the result.
  (tfunc (export "repeat_child") (param $iters i32) (result i64)
    (local $i i32) (local $sum i64)
    (block $done
      (loop $read
        (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
        (local.set $sum (i64.add (local.get $sum) (i64.add
          (tstruct.get $Child 0 (tref.cast_read (tglobal.get $child)))
          (i64.extend_i32_u (local.get $i)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $read)))
    (local.get $sum))
  (tfunc (export "repeat_alias") (param $iters i32) (result i64)
    (local $i i32) (local $sum i64)
    (block $done
      (loop $read
        (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
        (local.set $sum (i64.add (local.get $sum) (i64.add
          (tstruct.get $Child 0 (tref.cast_read
            (tstruct.get $Parent 0 (tref.cast_read
              (tarray.get $Parents (tref.cast_read (tglobal.get $parents))
                (i32.rem_u (local.get $i) (tarray.len (tglobal.get $parents))))))))
          (i64.extend_i32_u (local.get $i)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $read)))
    (local.get $sum))

  ;; The cast and pglobal lookup happen once. The loop retains only a read
  ;; capability, a fixed scalar field load, checksum arithmetic and control.
  (tfunc (export "repeat_child_precast") (param $iters i32) (result i64)
    (local $child (tref null read $Child)) (local $i i32) (local $sum i64)
    (local.set $child (tref.cast_read (tglobal.get $child)))
    (block $done
      (loop $read
        (br_if $done (i32.ge_u (local.get $i) (local.get $iters)))
        (local.set $sum (i64.add (local.get $sum) (i64.add
          (tstruct.get $Child 0 (local.get $child))
          (i64.extend_i32_u (local.get $i)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $read)))
    (local.get $sum))

  ;; Outside every timed read/write window. Check every scalar, array slot,
  ;; alias and padding field. Unique padding proves distinct parent identities;
  ;; with no padding use exhaustive pairwise identity checks instead.
  (tfunc (export "verify") (param $n i32) (param $expected i64) (result i64 i64)
    (local $i i32) (local $j i32) (local $p (tref null $Parent))
    (local $c (tref null $Child)) (local $sum i64) (local $padding_sum i64)
    (if (i32.ne (tarray.len (tglobal.get $parents)) (local.get $n)) (then unreachable))
    (if (i64.ne (tstruct.get $Child 0 (tref.cast_read (tglobal.get $child)))
      (local.get $expected)) (then unreachable))
    (local.set $sum (local.get $expected))
    (block $done
      (loop $check
        (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
        (local.set $p (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (local.get $i)))
        (local.set $c (tstruct.get $Parent 0 (tref.cast_read (local.get $p))))
        (if (i32.eqz (tref.eq (local.get $c) (tglobal.get $child))) (then unreachable))
        (if (i64.ne (tstruct.get $Child 0 (tref.cast_read (local.get $c)))
          (local.get $expected)) (then unreachable))
        @PADDING_CHECKS@
        @DISTINCT_CHECKS@
        (local.set $sum (i64.add (local.get $sum)
          (tstruct.get $Child 0 (tref.cast_read (local.get $c)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $check)))
    (local.get $sum) (local.get $padding_sum)))
