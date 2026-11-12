(module
  (rec
    (type $Node (tstruct (field $value (mut i32))
      (field $next (mut (tref null $Node)))))
    (type $Parent (tstruct (field $tag i32) (field $child (tref $Node))))
    (type $Parents (tarray (mut (tref null $Parent)))))
  (type $Values (tarray (mut i32)))
  (pglobal $parents (mut (tref null $Parents)) (tref.null $Parents))
  (pglobal $child (mut (tref null $Node)) (tref.null $Node))
  (pglobal $values (mut (tref null $Values)) (tref.null $Values))
  (pglobal $trash (mut (tref null $Values)) (tref.null $Values))

  ;; Initialization is explicit so reopening never silently replaces lost roots.
  (tfunc $initialize (export "initialize")
    (local $child (tref null write $Node))
    (local $parents (tref null write $Parents))
    (local $i i32)
    (if (i32.eqz (tref.is_null (tglobal.get $parents))) (then unreachable))
    (local.set $child (tstruct.new $Node (i32.const 10) (tref.null $Node)))
    (tstruct.set $Node $next (local.get $child) (local.get $child))
    (local.set $parents (tarray.new_default $Parents (i32.const 128)))
    (loop $fill
      (tarray.set $Parents (local.get $parents) (local.get $i)
        (tstruct.new $Parent (local.get $i) (tref.as_non_null (local.get $child))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $fill (i32.lt_u (local.get $i) (i32.const 128))))
    (tglobal.set $child (local.get $child))
    (tglobal.set $parents (local.get $parents))
    (tglobal.set $values (tarray.new $Values (i32.const 20) (i32.const 8))))

  (tfunc (export "child") (result (tref $Node))
    (tref.as_non_null (tglobal.get $child)))
  (tfunc (export "parent") (param i32) (result (tref $Parent))
    (tref.as_non_null
      (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (local.get 0))))
  (tfunc (export "values") (result (tref $Values))
    (tref.as_non_null (tglobal.get $values)))
  (tfunc (export "read_alias") (param (tref $Node)) (result i32 i32)
    (tstruct.get $Node $value (tref.cast_read (local.get 0)))
    (tref.eq (local.get 0)
      (tstruct.get $Node $next (tref.cast_read (local.get 0)))))
  (tfunc (export "read_parent") (param (tref $Parent)) (result i32)
    (tstruct.get $Node $value (tref.cast_read
      (tstruct.get $Parent $child (tref.cast_read (local.get 0))))))
  (tfunc (export "read_values") (param (tref $Values)) (result i32)
    (tarray.get $Values (tref.cast_read (local.get 0)) (i32.const 0)))

  ;; Check every incoming edge, both persistent aliases, and the self-cycle.
  (tfunc $read (export "read") (result i32 i32 i32)
    (local $i i32) (local $ok i32) (local $value i32)
    (local $parent (tref null read $Parent))
    (local.set $ok (i32.const 1))
    (local.set $value (tstruct.get $Node $value (tref.cast_read (tglobal.get $child))))
    (loop $check
      (local.set $parent (tref.cast_read
        (tarray.get $Parents (tref.cast_read (tglobal.get $parents)) (local.get $i))))
      (local.set $ok (i32.and (local.get $ok)
        (i32.and
          (i32.eq (tstruct.get $Parent $tag (local.get $parent)) (local.get $i))
          (i32.and
            (tref.eq (tstruct.get $Parent $child (local.get $parent)) (tglobal.get $child))
            (i32.eq (tstruct.get $Node $value (tref.cast_read
              (tstruct.get $Parent $child (local.get $parent)))) (local.get $value))))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $check (i32.lt_u (local.get $i) (i32.const 128))))
    (local.get $value)
    (tarray.get $Values (tref.cast_read (tglobal.get $values)) (i32.const 0))
    (i32.and (local.get $ok)
      (tref.eq (tglobal.get $child)
        (tstruct.get $Node $next (tref.cast_read (tglobal.get $child))))))

  ;; Return a read after staging the write, inside the same transaction.
  (tfunc (export "write_child") (param i32) (result i32)
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $child)) (local.get 0))
    (tstruct.get $Node $value (tref.cast_read (tglobal.get $child))))
  (tfunc $write_pair (export "write_pair") (param i32) (result i32 i32)
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $child)) (local.get 0))
    (tarray.set $Values (tref.cast_write (tglobal.get $values)) (i32.const 0) (local.get 0))
    (tstruct.get $Node $value (tref.cast_read (tglobal.get $child)))
    (tarray.get $Values (tref.cast_read (tglobal.get $values)) (i32.const 0)))
  (func $abort_pair (export "abort_pair") (result i32)
    (tblock (result i32)
      ((tstruct.set $Node $value (tref.cast_write (tglobal.get $child)) (i32.const 999))
       (tarray.set $Values (tref.cast_write (tglobal.get $values)) (i32.const 0) (i32.const 999))
       (tglobal.set $parents (tref.null $Parents))
       (tfail (i32.const 7)))
      (else)))

  ;; Eight separately committed 256 KiB arrays create dead source chunks without
  ;; increasing fan-in. The host clears the last root before collecting.
  (tfunc (export "garbage") (param i32)
    (tglobal.set $trash (tarray.new $Values (local.get 0) (i32.const 65536))))
  (tfunc (export "clear_trash") (tglobal.set $trash (tref.null $Values)))
  (tfunc (export "clear")
    (tglobal.set $parents (tref.null $Parents))
    (tglobal.set $child (tref.null $Node))
    (tglobal.set $values (tref.null $Values))
    (tglobal.set $trash (tref.null $Values)))
  ;; Standalone entry for validation with an already-built CLI. Each tblock is
  ;; a separate real native transaction. This is a volatile semantic smoke test,
  ;; not evidence for file persistence or the no-cascade publication assertion.
  (func (export "fixture_smoke") (result i32 i32 i32)
    (tblock ((tcall $initialize)) (else (drop) unreachable))
    (tblock ((tcall $write_pair (i32.const 21)) drop drop) (else (drop) unreachable))
    (if (i32.ne (call $abort_pair) (i32.const 7)) (then unreachable))
    (tblock ((tcall $write_pair (i32.const 22)) drop drop) (else (drop) unreachable))
    (tblock (result i32 i32 i32) ((tcall $read)) (else (drop) unreachable)))
  (tfunc (export "empty") (result i32)
    (i32.and (tref.is_null (tglobal.get $parents))
      (i32.and (tref.is_null (tglobal.get $child))
        (i32.and (tref.is_null (tglobal.get $values)) (tref.is_null (tglobal.get $trash)))))))
