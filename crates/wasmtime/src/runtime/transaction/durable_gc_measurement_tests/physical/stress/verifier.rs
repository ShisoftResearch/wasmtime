//! Exhaustive stress validation with one guest loop for the repeated anchor tail.
//! The ordinary seven-case measurement verifier is deliberately unchanged.
use super::*;

const EXTRA: &str = r#"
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

pub(super) fn stress_graph() -> Result<String> {
    let graph = graph(0);
    let body = graph
        .trim_end()
        .strip_suffix(')')
        .context("stress graph lacks final module delimiter")?;
    Ok(format!("{body}\n{EXTRA}\n)"))
}

pub(super) fn verify_stress(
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
    let null = instance.get_typed_func::<i32, i32>(&mut *store, "is_null")?;
    let read = instance.get_typed_func::<i32, (i32, i32)>(&mut *store, "read")?;
    let mut guest_calls = 1usize;
    let mut non_null_slots = length - expected.len();
    for (i, expected) in expected.iter().enumerate() {
        ensure!(
            null.call(&mut *store, i as i32)? == i32::from(expected.is_none()),
            "null mismatch at {i}"
        );
        guest_calls += 1;
        if let Some(value) = expected {
            ensure!(
                read.call(&mut *store, i as i32)? == (*value, 1),
                "value/self-identity mismatch at {i}"
            );
            guest_calls += 1;
            non_null_slots += 1;
        }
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
        "guest_calls": guest_calls, "host_checked_slots": expected.len(),
        "guest_loop_checked_tail_slots": length - expected.len(),
        "scope": "all slots checked; distinct head values/nulls checked via host calls, each repeated tail slot checks nonnull/value/self identity/exact anchor identity inside one guest transaction"}),
    )
}

#[test]
fn stress_verifier_rejects_actual_guest_corruptions() -> Result<()> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, stress_graph()?)?;
    let expected = [Some(71), Some(70), Some(69)];
    for corruption in ["wrong_value", "null", "other_identity", "self", "length"] {
        let mut store = Store::new(&engine, ());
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
            "length" => {}
            _ => unreachable!(),
        }
        if corruption != "length" {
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
