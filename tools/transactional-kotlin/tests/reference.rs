use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use twasm_kotlin::kotlin::compatibility::{Target, check_module, require_compatible};
use twasm_kotlin::kotlin_metadata::parse_kotlin_sidecar;
use twasm_kotlin::rewrite_kotlin_module;

#[test]
#[ignore = "set TWASM_REFERENCE_INTERPRETER to the simple-transactions OCaml executable"]
fn bounded_entropy_host_checks_bounds_and_rolls_back_consumption() {
    use twasm_kotlin::kotlin::reference_host;
    let interpreter = PathBuf::from(std::env::var_os("TWASM_REFERENCE_INTERPRETER").unwrap());
    let program = wat::parse_str(
        r#"(module
      (import "twasm.reference.host" "memory" (tmemory 0 1))
      (import "twasm.reference.host" "random_get" (tfunc $random (param i32 i32) (result i32)))
      (tfunc (export "random") (param i32 i32) (result i32)
        (tcall $random (local.get 0) (local.get 1)))
      (tfunc (export "grow") (result i32) (tmemory.grow (i32.const 1)))
      (tfunc (export "read") (result i32) (i32.tload (i32.const 0)))
      (tfunc $abort
        (drop (tcall $random (i32.const 0) (i32.const 4))) (tfail (i32.const 0)))
      (func (export "abort") (result i32)
        (ttry (result i32)
          ((tcall $abort) (i32.const 1))
          (else drop (i32.const 0)))))"#,
    )
    .unwrap();
    let commands = r#"
      (assert_return (tinvoke $program "random" (i32.const 0) (i32.const 4)) (i32.const 21))
      (assert_return (tinvoke $host "entropyWasUsed") (i32.const 0))
      (assert_return (tinvoke $program "random" (i32.const 0) (i32.const 9)) (i32.const 6))
      (assert_return (tinvoke $program "grow") (i32.const 0))
      (assert_return (tinvoke $program "random" (i32.const -1) (i32.const 1)) (i32.const 21))
      (assert_return (invoke $program "abort") (i32.const 0))
      (assert_return (tinvoke $host "entropyWasUsed") (i32.const 0))
      (assert_return (tinvoke $program "read") (i32.const 0))
      (assert_return (tinvoke $program "random" (i32.const 0) (i32.const 4)) (i32.const 0))
      (assert_return (tinvoke $program "read") (i32.const 67305985))
      (assert_return (tinvoke $program "random" (i32.const 0) (i32.const 5)) (i32.const 6))
      (assert_return (tinvoke $program "random" (i32.const 0) (i32.const 4)) (i32.const 0))
      (assert_return (tinvoke $program "read") (i32.const 134678021))
      (assert_return (tinvoke $program "random" (i32.const 0) (i32.const 1)) (i32.const 6))
    "#;
    let (_, script) =
        reference_host::script(&program, commands, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    let mut input = tempfile::Builder::new().suffix(".wast").tempfile().unwrap();
    input.write_all(script.as_bytes()).unwrap();
    let result = Command::new(interpreter)
        .arg(input.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

#[test]
#[ignore = "set TWASM_REFERENCE_INTERPRETER to the simple-transactions OCaml executable"]
fn shared_subset_executes_commit_and_abort_in_the_reference_interpreter() {
    let interpreter = PathBuf::from(
        std::env::var_os("TWASM_REFERENCE_INTERPRETER")
            .expect("TWASM_REFERENCE_INTERPRETER must be set"),
    );
    let input = wat::parse_str(include_str!("fixtures/shared-input.wat")).unwrap();
    let metadata =
        parse_kotlin_sidecar(include_bytes!("fixtures/shared-metadata.json").as_slice()).unwrap();
    let (output, _) = rewrite_kotlin_module(&input, &metadata).unwrap();
    let report = check_module(&output, Target::SimpleTransactions, Some(&interpreter)).unwrap();
    require_compatible(&report).unwrap();
    assert!(report.reference_decoder_validated);
    if let Some(destination) = std::env::var_os("TWASM_SHARED_OUTPUT") {
        std::fs::write(destination, &output).unwrap();
    }
    let encoded = output
        .iter()
        .map(|byte| format!("\\{byte:02x}"))
        .collect::<String>();
    let mut script = tempfile::Builder::new().suffix(".wast").tempfile().unwrap();
    write!(script,
        "(module binary \"{encoded}\")\n(assert_return (invoke \"run\") (i64.const 123))\n(assert_return (invoke \"abortAndRead\") (i64.const 123))\n"
    ).unwrap();
    let result = Command::new(interpreter)
        .arg(script.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}
