use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde::Serialize;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use wasmparser::{Operator, Parser, Payload, TypeRef, Validator};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    #[default]
    Wasmtime,
    SimpleTransactions,
}

#[derive(Debug, Serialize)]
pub struct CompatibilityReport {
    pub target: Target,
    pub validator_passed: bool,
    pub reference_decoder_validated: bool,
    pub persistent_globals: usize,
    pub reference_host_required: bool,
    pub blockers: BTreeSet<String>,
}

pub fn check_module(
    bytes: &[u8],
    target: Target,
    interpreter: Option<&Path>,
) -> Result<CompatibilityReport> {
    Validator::new().validate_all(bytes)?;
    let mut report = CompatibilityReport {
        target,
        validator_passed: true,
        reference_decoder_validated: false,
        persistent_globals: 0,
        reference_host_required: false,
        blockers: BTreeSet::new(),
    };
    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::GlobalSection(section) => {
                for global in section {
                    report.persistent_globals += usize::from(global?.ty.persistent);
                }
            }
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import?;
                    if let TypeRef::Global(global) | TypeRef::TGlobal(global) = import.ty {
                        report.persistent_globals += usize::from(global.persistent);
                    }
                    if target == Target::SimpleTransactions
                        && !matches!(
                            import.module,
                            "env" | "spectest" | super::reference_host::HOST_MODULE
                        )
                    {
                        report.blockers.insert(format!(
                            "the default OCaml host does not provide import module {:?} ({})",
                            import.module, import.name
                        ));
                    }
                }
            }
            Payload::TagSection(section)
                if target == Target::SimpleTransactions && section.count() != 0 =>
            {
                report
                    .blockers
                    .insert("the reference interpreter does not support exception tags".into());
            }
            Payload::CodeSectionEntry(body) if target == Target::SimpleTransactions => {
                for operator in body.get_operators_reader()? {
                    if matches!(
                        operator?,
                        Operator::TryTable { .. }
                            | Operator::Try { .. }
                            | Operator::Throw { .. }
                            | Operator::ThrowRef
                            | Operator::Rethrow { .. }
                            | Operator::Delegate { .. }
                    ) {
                        report.blockers.insert(
                            "the reference interpreter does not support Kotlin's exception instructions"
                                .into(),
                        );
                    }
                }
            }
            _ => {}
        }
    }
    if target == Target::SimpleTransactions {
        report.reference_host_required = super::reference_host::requirement(bytes)?.is_some();
        if report.persistent_globals != 0 {
            report.blockers.insert(
                "the reference interpreter has tglobal but no pglobal; persistent roots cannot be silently downgraded"
                    .into(),
            );
        }
        if let Some(interpreter) = interpreter {
            if report.blockers.is_empty() {
                let mut input = tempfile::Builder::new().suffix(".wasm").tempfile()?;
                input.write_all(bytes)?;
                input.flush()?;
                let output = Command::new(interpreter)
                    .arg("-d")
                    .arg(input.path())
                    .output()
                    .with_context(|| format!("could not execute {}", interpreter.display()))?;
                if output.status.success() {
                    report.reference_decoder_validated = true;
                } else {
                    report.blockers.insert(format!(
                        "reference interpreter rejected the module: {}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    ));
                }
            }
        } else {
            report.blockers.insert(
                "--interpreter PATH is required to validate the reference target with its actual decoder"
                    .into(),
            );
        }
    }
    Ok(report)
}

pub fn require_compatible(report: &CompatibilityReport) -> Result<()> {
    ensure!(
        report.blockers.is_empty(),
        "target compatibility check failed:\n{}",
        report
            .blockers
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    Ok(())
}
