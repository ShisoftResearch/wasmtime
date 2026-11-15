use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::compatibility::{CompatibilityReport, Target, check_module, require_compatible};
use super::metadata::parse_kotlin_sidecar;
use super::rewrite::{KotlinRewriteReport, rewrite_kotlin_module};
use crate::common::{create_parent_dir, read_bytes, write_bytes, write_json};

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
pub enum BuildMode {
    #[default]
    Development,
    Production,
}

impl BuildMode {
    fn directory(self) -> &'static str {
        match self {
            Self::Development => "developmentExecutable",
            Self::Production => "productionExecutable",
        }
    }

    fn task(self) -> &'static str {
        match self {
            Self::Development => "compileDevelopmentExecutableKotlinWasmWasi",
            Self::Production => "compileProductionExecutableKotlinWasmWasi",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct BuildReport {
    pub input: PathBuf,
    pub metadata: PathBuf,
    pub output: PathBuf,
    pub rewrite: KotlinRewriteReport,
    pub compatibility: CompatibilityReport,
}

pub struct BuildOptions<'a> {
    pub project: &'a Path,
    pub module: &'a str,
    pub mode: BuildMode,
    pub gradle: Option<&'a Path>,
    pub offline: bool,
    pub output: &'a Path,
    pub target: Target,
    pub interpreter: Option<&'a Path>,
    pub report: Option<&'a Path>,
    pub wat: Option<&'a Path>,
}

pub fn rewrite_file(
    input: &Path,
    metadata: &Path,
    output: &Path,
    target: Target,
    interpreter: Option<&Path>,
) -> Result<BuildReport> {
    let sidecar = parse_kotlin_sidecar(read_bytes(metadata)?.as_slice())
        .with_context(|| format!("failed to parse {}", metadata.display()))?;
    let (bytes, rewrite) = rewrite_kotlin_module(&read_bytes(input)?, &sidecar)
        .with_context(|| format!("failed to rewrite {}", input.display()))?;
    let bytes = if target == Target::SimpleTransactions {
        super::reference::adapt_module(&bytes)?
    } else {
        bytes
    };
    let compatibility = check_module(&bytes, target, interpreter)?;
    require_compatible(&compatibility)?;
    create_parent_dir(output)?;
    write_bytes(output, bytes)?;
    Ok(BuildReport {
        input: input.to_path_buf(),
        metadata: metadata.to_path_buf(),
        output: output.to_path_buf(),
        rewrite,
        compatibility,
    })
}

pub fn build_project(options: BuildOptions<'_>) -> Result<BuildReport> {
    ensure!(
        !options.module.is_empty()
            && options.module.chars().all(
                |character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
            ),
        "--module must be a single Gradle subproject name containing only letters, digits, '-' or '_'"
    );
    let project = options.project.canonicalize().with_context(|| {
        format!(
            "Kotlin project does not exist: {}",
            options.project.display()
        )
    })?;
    let executable = options.gradle.map(Path::to_path_buf).unwrap_or_else(|| {
        let wrapper = project.join(if cfg!(windows) {
            "gradlew.bat"
        } else {
            "gradlew"
        });
        if wrapper.is_file() {
            wrapper
        } else {
            PathBuf::from("gradle")
        }
    });
    let mut command = Command::new(&executable);
    command
        .arg("--project-dir")
        .arg(&project)
        .arg("--console=plain")
        .arg("--no-daemon")
        .arg(format!(":{}:{}", options.module, options.mode.task()));
    if options.offline {
        command.arg("--offline");
    }
    if options.target == Target::SimpleTransactions {
        command.arg("-PtwasmTarget=simple-transactions");
    }
    let output = command.output().with_context(|| {
        format!(
            "could not start {}; install Gradle, use the bundled wrapper, or pass --gradle PATH",
            executable.display()
        )
    })?;
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    ensure!(
        output.status.success(),
        "Kotlin compilation failed: {}",
        output.status
    );
    let module = project.join(options.module);
    let directory = module
        .join("build/compileSync/wasmWasi/main")
        .join(options.mode.directory());
    let mut artifacts = Vec::new();
    collect_wasm(&directory, &mut artifacts)?;
    ensure!(
        artifacts.len() == 1,
        "expected exactly one Kotlin .wasm artifact under {}, found {}",
        directory.display(),
        artifacts.len()
    );
    let report = rewrite_file(
        &artifacts[0],
        &module.join("build/txnGlobals/twasm.kotlin.json"),
        options.output,
        options.target,
        options.interpreter,
    )?;
    if let Some(destination) = options.wat {
        create_parent_dir(destination)?;
        write_bytes(
            destination,
            wasmprinter::print_bytes(read_bytes(options.output)?)?,
        )?;
    }
    if let Some(destination) = options.report {
        create_parent_dir(destination)?;
        write_json(destination, &report)?;
    }
    Ok(report)
}

fn collect_wasm(directory: &Path, artifacts: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(directory)
        .with_context(|| format!("Kotlin compiler output is missing: {}", directory.display()))?
    {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            collect_wasm(&entry.path(), artifacts)?;
        } else if entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "wasm")
        {
            artifacts.push(entry.path());
        }
    }
    Ok(())
}
