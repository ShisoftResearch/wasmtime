//! Exhaustive stress validation with grouped head checks and an anchor-tail loop.
//! The ordinary seven-case measurement verifier is deliberately unchanged.
use super::*;

const EXTRA: &str = r#"
  (tfunc (export "verify_head_chunk")
    (param $start i32) (param $count i32) (param $presentmask i32)
    (param $v0 i32) (param $v1 i32) (param $v2 i32) (param $v3 i32)
    (param $v4 i32) (param $v5 i32) (param $v6 i32) (param $v7 i32)
    (result i32)
    (local $i i32) (local $len i32) (local $value i32) (local $n (tref null $N))
    (local.set $len (tarray.len (tref.cast_read (tglobal.get $array))))
    (if (i32.gt_u (local.get $count) (i32.const 8))
      (then (return (i32.const 0))))
    (if (i32.gt_u (local.get $start) (local.get $len))
      (then (return (i32.const 0))))
    (if (i32.gt_u (local.get $count) (i32.sub (local.get $len) (local.get $start)))
      (then (return (i32.const 0))))
    (block $done
      (loop $next
        (br_if $done (i32.ge_u (local.get $i) (local.get $count)))
        (local.set $n (tarray.get $A (tref.cast_read (tglobal.get $array))
          (i32.add (local.get $start) (local.get $i))))
        (if (i32.and (i32.shr_u (local.get $presentmask) (local.get $i)) (i32.const 1))
          (then
            (if (tref.is_null (local.get $n)) (then (return (i32.const 0))))
            (local.set $value (local.get $v0))
            (if (i32.eq (local.get $i) (i32.const 1)) (then (local.set $value (local.get $v1))))
            (if (i32.eq (local.get $i) (i32.const 2)) (then (local.set $value (local.get $v2))))
            (if (i32.eq (local.get $i) (i32.const 3)) (then (local.set $value (local.get $v3))))
            (if (i32.eq (local.get $i) (i32.const 4)) (then (local.set $value (local.get $v4))))
            (if (i32.eq (local.get $i) (i32.const 5)) (then (local.set $value (local.get $v5))))
            (if (i32.eq (local.get $i) (i32.const 6)) (then (local.set $value (local.get $v6))))
            (if (i32.eq (local.get $i) (i32.const 7)) (then (local.set $value (local.get $v7))))
            (if (i32.ne (tstruct.get $N $value (tref.cast_read (local.get $n))) (local.get $value))
              (then (return (i32.const 0))))
            (if (i32.eqz (tref.eq (local.get $n)
              (tstruct.get $N $self (tref.cast_read (local.get $n)))))
              (then (return (i32.const 0)))))
          (else
            (if (i32.eqz (tref.is_null (local.get $n))) (then (return (i32.const 0))))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (i32.const 1))
  (tfunc (export "verify_tail") (param $start i32) (param $value i32) (result i32)
    (local $i i32) (local $len i32) (local $n (tref null $N))
    (local.set $len (tarray.len (tref.cast_read (tglobal.get $array))))
    (if (i32.gt_u (local.get $start) (local.get $len))
      (then (return (i32.const 0))))
    (local.set $i (local.get $start))
    (block $done
      (loop $next
        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
        (local.set $n (tarray.get $A (tref.cast_read (tglobal.get $array)) (local.get $i)))
        (if (tref.is_null (local.get $n)) (then (return (i32.const 0))))
        (if (i32.ne (tstruct.get $N $value (tref.cast_read (local.get $n))) (local.get $value))
          (then (return (i32.const 0))))
        (if (i32.eqz (tref.eq (local.get $n)
          (tstruct.get $N $self (tref.cast_read (local.get $n)))))
          (then (return (i32.const 0))))
        (if (i32.eqz (tref.eq (local.get $n) (tglobal.get $anchor)))
          (then (return (i32.const 0))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (i32.const 1))
  (tfunc (export "break_self") (param $i i32)
    (tstruct.set $N $self
      (tref.cast_write (tarray.get $A (tref.cast_read (tglobal.get $array)) (local.get $i)))
      (tref.null $N)))
"#;

pub(in super::super) fn stress_graph() -> Result<String> {
    let graph = graph(0);
    let body = graph
        .trim_end()
        .strip_suffix(')')
        .context("stress graph lacks final module delimiter")?;
    Ok(format!("{body}\n{EXTRA}\n)"))
}

pub(in super::super) fn verify_stress(
    store: &mut Store<()>,
    instance: &Instance,
    expected: &[Option<i32>],
    length: usize,
) -> Result<Value> {
    ensure!(
        !expected.is_empty() && expected.len() <= length && length <= i32::MAX as usize,
        "invalid stress validation range"
    );
    let anchor = expected[0].context("stress tail requires a live anchor")?;
    let len = instance.get_typed_func::<(), i32>(&mut *store, "length")?;
    ensure!(
        len.call(&mut *store, ())? == length as i32,
        "array length changed"
    );
    let head = instance
        .get_typed_func::<(i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32), i32>(
            &mut *store,
            "verify_head_chunk",
        )?;
    let mut guest_calls = 1usize;
    let mut non_null_slots = length - expected.len();
    let mut head_group_calls = 0usize;
    for (group, chunk) in expected.chunks(8).enumerate() {
        let mut mask = 0i32;
        let mut values = [0i32; 8];
        for (i, expected) in chunk.iter().enumerate() {
            if let Some(value) = expected {
                mask |= 1 << i;
                values[i] = *value;
                non_null_slots += 1;
            }
        }
        ensure!(
            head.call(
                &mut *store,
                (
                    (group * 8) as i32,
                    chunk.len() as i32,
                    mask,
                    values[0],
                    values[1],
                    values[2],
                    values[3],
                    values[4],
                    values[5],
                    values[6],
                    values[7],
                ),
            )? == 1,
            "head null/value/self-identity mismatch in slots {}..{}",
            group * 8,
            group * 8 + chunk.len()
        );
        guest_calls += 1;
        head_group_calls += 1;
    }
    let tail = instance.get_typed_func::<(i32, i32), i32>(&mut *store, "verify_tail")?;
    ensure!(
        tail.call(&mut *store, (expected.len() as i32, anchor))? == 1,
        "stress tail value/null/self/anchor identity mismatch"
    );
    guest_calls += 1;
    for export in ["alias", "check_roots"] {
        let check = instance.get_typed_func::<(), i32>(&mut *store, export)?;
        ensure!(
            check.call(&mut *store, ())? == 1,
            "root alias mismatch: {export}"
        );
        guest_calls += 1;
    }
    Ok(
        json!({"slots_checked": length, "non_null_slots": non_null_slots,
        "guest_calls": guest_calls, "guest_group_checked_head_slots": expected.len(),
        "head_group_width": 8, "head_group_calls": head_group_calls,
        "guest_loop_checked_tail_slots": length - expected.len(),
        "scope": "all slots checked; each head group checks up to eight independent host-supplied expected null/value/self identities in one guest transaction; each repeated tail slot checks nonnull/value/self identity/exact anchor identity in one guest transaction"}),
    )
}

#[test]
fn stress_verifier_rejects_actual_guest_corruptions() -> Result<()> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, stress_graph()?)?;
    let expected = [Some(71), Some(70), Some(69)];
    for corruption in [
        "wrong_value",
        "null",
        "other_identity",
        "self",
        "length",
        "head_wrong_value",
        "head_null",
        "head_self",
    ] {
        let directory = tempfile::tempdir()?;
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(
            &module,
            directory.path().join("memory"),
            directory.path().join("log"),
            64,
        )?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(i32, i32, i32), ()>(&mut store, "seed")?
            .call(&mut store, (3, 32, 71))?;
        let counts = verify_stress(&mut store, &instance, &expected, 32)?;
        ensure!(counts["slots_checked"] == 32 && counts["guest_loop_checked_tail_slots"] == 29);
        match corruption {
            "wrong_value" | "other_identity" => instance
                .get_typed_func::<(i32, i32), ()>(&mut store, "replace")?
                .call(
                    &mut store,
                    (31, if corruption == "wrong_value" { 99 } else { 71 }),
                )?,
            "null" => instance
                .get_typed_func::<i32, ()>(&mut store, "remove")?
                .call(&mut store, 31)?,
            "self" => {
                // Keep exact anchor identity and value, but break its self-link.
                // The direct verify_tail assertion below independently exercises
                // the guest self-link check even though the host head also fails.
                instance
                    .get_typed_func::<i32, ()>(&mut store, "break_self")?
                    .call(&mut store, 31)?;
            }
            "head_wrong_value" => instance
                .get_typed_func::<(i32, i32), ()>(&mut store, "replace")?
                .call(&mut store, (1, 99))?,
            "head_null" => instance
                .get_typed_func::<i32, ()>(&mut store, "remove")?
                .call(&mut store, 1)?,
            "head_self" => instance
                .get_typed_func::<i32, ()>(&mut store, "break_self")?
                .call(&mut store, 1)?,
            "length" => {}
            _ => unreachable!(),
        }
        if corruption != "length" && !corruption.starts_with("head_") {
            let tail = instance.get_typed_func::<(i32, i32), i32>(&mut store, "verify_tail")?;
            ensure!(
                tail.call(&mut store, (3, 71))? == 0,
                "tail corruption accepted: {corruption}"
            );
        }
        ensure!(
            verify_stress(
                &mut store,
                &instance,
                &expected,
                if corruption == "length" { 33 } else { 32 }
            )
            .is_err(),
            "stress verifier accepted {corruption}"
        );
    }
    Ok(())
}

#[test]
fn stress_verifier_checks_full_and_partial_head_groups_with_nulls() -> Result<()> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, stress_graph()?)?;
    let directory = tempfile::tempdir()?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        64,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(i32, i32, i32), ()>(&mut store, "seed")?
        .call(&mut store, (17, 32, 71))?;
    let mut expected = (0..17).map(|i| Some(71 ^ i)).collect::<Vec<_>>();
    for i in [7, 8, 16] {
        instance
            .get_typed_func::<i32, ()>(&mut store, "remove")?
            .call(&mut store, i)?;
        expected[i as usize] = None;
    }
    let counts = verify_stress(&mut store, &instance, &expected, 32)?;
    ensure!(counts["head_group_calls"] == 3 && counts["guest_calls"] == 7);
    ensure!(
        counts["guest_group_checked_head_slots"] == 17
            && counts["guest_loop_checked_tail_slots"] == 15
            && counts["non_null_slots"] == 29
    );
    // An expected-null slot in the partial final group must reject a live node.
    instance
        .get_typed_func::<(i32, i32), ()>(&mut store, "replace")?
        .call(&mut store, (16, 0))?;
    ensure!(verify_stress(&mut store, &instance, &expected, 32).is_err());
    Ok(())
}
