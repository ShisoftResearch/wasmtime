use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use wasmparser::{CompositeInnerType, Parser, Payload, TypeRef, ValType};

pub const HOST_MODULE: &str = "twasm.reference.host";

pub fn requirement(bytes: &[u8]) -> Result<Option<wasmparser::MemoryType>> {
    let mut function_types = BTreeMap::new();
    let mut type_index = 0;
    let mut memory = None;
    let mut random = false;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::TypeSection(section) => {
                for group in section {
                    for subtype in group?.into_types() {
                        if let CompositeInnerType::Func(function) = subtype.composite_type.inner {
                            function_types.insert(type_index, function);
                        }
                        type_index += 1;
                    }
                }
            }
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import?;
                    if import.module != HOST_MODULE {
                        continue;
                    }
                    match (import.name, import.ty) {
                        ("memory", TypeRef::TMemory(candidate)) => {
                            ensure!(memory.is_none(), "duplicate reference host memory import");
                            ensure!(
                                !candidate.shared
                                    && !candidate.memory64
                                    && candidate.page_size_log2.is_none(),
                                "unsupported reference host memory type"
                            );
                            memory = Some(candidate);
                        }
                        ("random_get", TypeRef::Func(index)) => {
                            let signature = function_types
                                .get(&index)
                                .context("missing random_get type")?;
                            ensure!(
                                signature.transaction()
                                    && signature.params() == [ValType::I32, ValType::I32]
                                    && signature.results() == [ValType::I32],
                                "reference random_get must be a transactional (i32, i32) -> i32 function"
                            );
                            ensure!(!random, "duplicate reference random_get import");
                            random = true;
                        }
                        _ => anyhow::bail!("unsupported reference host import {}", import.name),
                    }
                }
            }
            _ => {}
        }
    }
    ensure!(
        random == memory.is_some(),
        "reference host random_get and memory must be imported together"
    );
    Ok(memory)
}

pub fn provider(memory: wasmparser::MemoryType, entropy: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        !entropy.is_empty() && entropy.len() <= 16 * 1024 * 1024,
        "entropy pool must contain 1 byte to 16 MiB"
    );
    let minimum = memory.initial;
    let maximum = memory
        .maximum
        .map(|maximum| format!(" {maximum}"))
        .unwrap_or_default();
    let encoded = binary_text(entropy);
    let length = entropy.len();
    let source = format!(
        r#"(module
      (tmemory (export "memory") {minimum}{maximum})
      (tglobal $cursor (mut i32) (i32.const 0))
      (tdata $entropy "{encoded}")
      (tfunc (export "random_get") (param $pointer i32) (param $length i32) (result i32)
        (if (i64.gt_u
          (i64.add (i64.extend_i32_u (tglobal.get $cursor)) (i64.extend_i32_u (local.get $length)))
          (i64.const {length}))
          (then (return (i32.const 6))))
        (if (i64.gt_u
          (i64.add (i64.extend_i32_u (local.get $pointer)) (i64.extend_i32_u (local.get $length)))
          (i64.mul (i64.extend_i32_u (tmemory.size)) (i64.const 65536)))
          (then (return (i32.const 21))))
        (tmemory.init $entropy (local.get $pointer) (tglobal.get $cursor) (local.get $length))
        (tglobal.set $cursor (i32.add (tglobal.get $cursor) (local.get $length)))
        (i32.const 0))
      (tfunc (export "entropyWasUsed") (result i32)
        (i32.gt_u (tglobal.get $cursor) (i32.const 0))))"#
    );
    let bytes = wat::parse_str(source)?;
    wasmparser::Validator::new().validate_all(&bytes)?;
    Ok(bytes)
}

pub fn binary_text(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("\\{byte:02x}")).collect()
}

pub fn script(bytes: &[u8], commands: &str, entropy: &[u8]) -> Result<(Option<Vec<u8>>, String)> {
    wasmparser::Validator::new().validate_all(bytes)?;
    let host = requirement(bytes)?
        .map(|memory| provider(memory, entropy))
        .transpose()?;
    let mut text = String::new();
    if let Some(host) = &host {
        text.push_str(&format!(
            "(module $host binary \"{}\")\n(register \"{HOST_MODULE}\" $host)\n",
            binary_text(host)
        ));
    }
    text.push_str(&format!(
        "(module $program binary \"{}\")\n",
        binary_text(bytes)
    ));
    for payload in Parser::new(0).parse_all(bytes) {
        if let Payload::ExportSection(exports) = payload? {
            for export in exports {
                if export?.name == "__twasm_initialize" {
                    text.push_str("(tinvoke $program \"__twasm_initialize\")\n");
                }
            }
        }
    }
    text.push_str(commands);
    text.push('\n');
    Ok((host, text))
}

#[derive(Serialize)]
pub struct RunReport {
    pub executed: bool,
    pub reference_stdout: String,
    pub host_supplied: bool,
}

pub fn run(
    bytes: &[u8],
    interpreter: &Path,
    commands: &str,
    host_output: Option<&Path>,
) -> Result<RunReport> {
    let compatibility = super::compatibility::check_module(
        bytes,
        super::compatibility::Target::SimpleTransactions,
        Some(interpreter),
    )?;
    super::compatibility::require_compatible(&compatibility)?;
    let mut entropy = vec![0; 65536];
    getrandom::fill(&mut entropy).context("could not obtain OS entropy for the reference host")?;
    let (host, script) = script(bytes, commands, &entropy)?;
    let mut input = tempfile::Builder::new().suffix(".wast").tempfile()?;
    input.write_all(script.as_bytes())?;
    input.flush()?;
    let output = Command::new(interpreter)
        .arg("-b")
        .arg("10000")
        .arg(input.path())
        .output()
        .with_context(|| format!("could not execute {}", interpreter.display()))?;
    ensure!(
        output.status.success(),
        "reference execution failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if let (Some(host), Some(destination)) = (&host, host_output) {
        crate::common::create_parent_dir(destination)?;
        crate::common::write_bytes(destination, host)?;
    }
    Ok(RunReport {
        executed: true,
        reference_stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        host_supplied: host.is_some(),
    })
}
