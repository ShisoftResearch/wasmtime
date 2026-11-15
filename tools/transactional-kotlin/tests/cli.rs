use std::process::Command;
use twasm_kotlin::kotlin::compatibility::{Target, check_module};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_twasm-kotlin"))
}

fn fixture(persistent: bool) -> (Vec<u8>, Vec<u8>) {
    let input = wat::parse_str(include_str!("fixtures/shared-input.wat")).unwrap();
    let mut metadata: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/shared-metadata.json")).unwrap();
    metadata["globals"][0]["persistent"] = persistent.into();
    (input, serde_json::to_vec(&metadata).unwrap())
}

#[test]
fn help_and_version_work() {
    for argument in ["--help", "--version"] {
        let result = cli().arg(argument).output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("twasm-kotlin"));
    }
}

#[test]
fn rewrite_print_and_check_work_without_repository_paths() {
    let directory = tempfile::tempdir().unwrap();
    let (input, metadata) = fixture(true);
    std::fs::write(directory.path().join("input.wasm"), input).unwrap();
    std::fs::write(directory.path().join("metadata.json"), metadata).unwrap();
    let result = cli()
        .current_dir(directory.path())
        .args([
            "rewrite",
            "input.wasm",
            "--metadata",
            "metadata.json",
            "--output",
            "nested/output.wasm",
            "--report",
            "nested/report.json",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let result = cli()
        .current_dir(directory.path())
        .args(["print", "nested/output.wasm"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let text = String::from_utf8(result.stdout).unwrap();
    assert!(text.contains("pglobal"));
    assert!(text.contains("tstruct.get"));
    assert!(!text.contains("(import \"twasm.transaction\""));
    let result = cli()
        .current_dir(directory.path())
        .args(["check", "nested/output.wasm"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn reference_rejection_preserves_existing_output() {
    let directory = tempfile::tempdir().unwrap();
    let (input, metadata) = fixture(true);
    std::fs::write(directory.path().join("input.wasm"), input).unwrap();
    std::fs::write(directory.path().join("metadata.json"), metadata).unwrap();
    let destination = directory.path().join("output.wasm");
    std::fs::write(&destination, b"existing output").unwrap();
    let result = cli()
        .current_dir(directory.path())
        .args([
            "rewrite",
            "input.wasm",
            "--metadata",
            "metadata.json",
            "--output",
            "output.wasm",
            "--target",
            "simple-transactions",
        ])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("no pglobal"));
    assert_eq!(std::fs::read(destination).unwrap(), b"existing output");
}

#[test]
fn reference_target_reports_exception_and_host_requirements() {
    let input = wat::parse_str(
        r#"(module
          (import "wasi_snapshot_preview1" "random_get" (func))
          (tag (param i32))
          (func i32.const 1 throw 0))"#,
    )
    .unwrap();
    let report = check_module(&input, Target::SimpleTransactions, None).unwrap();
    assert!(
        report
            .blockers
            .iter()
            .any(|text| text.contains("exception tags"))
    );
    assert!(
        report
            .blockers
            .iter()
            .any(|text| text.contains("exception instructions"))
    );
    assert!(
        report
            .blockers
            .iter()
            .any(|text| text.contains("wasi_snapshot_preview1"))
    );
    assert!(!report.reference_decoder_validated);
}

#[test]
fn reference_validation_requires_the_real_interpreter() {
    let input = wat::parse_str("(module)").unwrap();
    let report = check_module(&input, Target::SimpleTransactions, None).unwrap();
    assert!(!report.blockers.is_empty());
    assert!(!report.reference_decoder_validated);
}

#[test]
fn invalid_build_module_fails_before_launching_gradle() {
    let result = cli()
        .args([
            "build",
            ".",
            "--module",
            "../escape",
            "--output",
            "unused.wasm",
        ])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("single Gradle subproject"));
}

#[cfg(unix)]
fn prepared_project(directory: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let (input, metadata) = fixture(true);
    let module = directory.join("project/bank");
    let artifact = module.join("build/compileSync/wasmWasi/main/productionExecutable/kotlin");
    std::fs::create_dir_all(&artifact).unwrap();
    std::fs::create_dir_all(module.join("build/txnGlobals")).unwrap();
    std::fs::write(artifact.join("program.wasm"), input).unwrap();
    std::fs::write(module.join("build/txnGlobals/twasm.kotlin.json"), metadata).unwrap();
    let executable = directory.join("gradle");
    std::fs::write(&executable, "#!/bin/sh\nprintf '%s\\n' \"$@\" > args.txt\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    executable
}

#[cfg(unix)]
#[test]
fn build_selects_requested_mode_and_writes_reports() {
    let directory = tempfile::tempdir().unwrap();
    let executable = prepared_project(directory.path());
    let result = cli()
        .current_dir(directory.path())
        .args(["build", "project", "--gradle"])
        .arg(executable)
        .args([
            "--mode",
            "production",
            "--offline",
            "--output",
            "dist/program.wasm",
            "--report",
            "dist/report.json",
            "--wat",
            "dist/program.wat",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let arguments = std::fs::read_to_string(directory.path().join("args.txt")).unwrap();
    assert!(arguments.contains(":bank:compileProductionExecutableKotlinWasmWasi"));
    assert!(arguments.contains("--offline"));
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["compatibility"]["persistent_globals"], 1);
    assert!(directory.path().join("dist/report.json").is_file());
    assert!(directory.path().join("dist/program.wat").is_file());
}

#[cfg(unix)]
#[test]
fn build_rejects_ambiguous_compiler_artifacts() {
    let directory = tempfile::tempdir().unwrap();
    let executable = prepared_project(directory.path());
    let artifact = directory.path().join(
        "project/bank/build/compileSync/wasmWasi/main/productionExecutable/kotlin/duplicate.wasm",
    );
    std::fs::write(artifact, fixture(true).0).unwrap();
    let result = cli()
        .current_dir(directory.path())
        .args(["build", "project", "--gradle"])
        .arg(executable)
        .args(["--mode", "production", "--output", "output.wasm"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("expected exactly one"));
    assert!(!directory.path().join("output.wasm").exists());
}
