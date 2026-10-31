use std::path::PathBuf;
use twasm_kotlin::kotlin::reference::adapt_module;
use twasm_kotlin::kotlin_metadata::parse_kotlin_sidecar;
use twasm_kotlin::rewrite_kotlin_module;

#[test]
#[ignore = "requires actual Kotlin compiler output and a source-built reference interpreter"]
fn compiled_kotlin_executes_in_reference_interpreter() {
    let input =
        std::env::var_os("TWASM_REFERENCE_KOTLIN_WASM").expect("TWASM_REFERENCE_KOTLIN_WASM");
    let metadata = std::env::var_os("TWASM_REFERENCE_KOTLIN_METADATA")
        .expect("TWASM_REFERENCE_KOTLIN_METADATA");
    let interpreter =
        std::env::var_os("TWASM_REFERENCE_INTERPRETER").expect("TWASM_REFERENCE_INTERPRETER");
    let metadata = parse_kotlin_sidecar(std::fs::read(metadata).unwrap().as_slice()).unwrap();
    let (bytes, _) = rewrite_kotlin_module(&std::fs::read(input).unwrap(), &metadata).unwrap();
    let bytes = adapt_module(&bytes).unwrap();
    let output =
        PathBuf::from(std::env::var_os("TWASM_REFERENCE_OUTPUT").expect("TWASM_REFERENCE_OUTPUT"));
    let host = output.with_extension("host.wasm");
    let report = twasm_kotlin::kotlin::reference_host::run(
        &bytes,
        &PathBuf::from(interpreter),
        include_str!("../kotlin/reference-bank/assertions.wast"),
        Some(&host),
    )
    .unwrap();
    assert!(report.executed && report.host_supplied);
    std::fs::write(&output, bytes).unwrap();
}
