use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use super::compatibility::{Target, check_module, require_compatible};
use super::driver::{BuildMode, BuildOptions, build_project, rewrite_file};
use crate::common::{create_parent_dir, read_bytes, write_bytes, write_json};

#[derive(Parser)]
#[command(name = "twasm-kotlin")]
#[command(
    version,
    about = "Build, inspect, and lower Kotlin/Wasm transactional object modules"
)]
pub struct KotlinCli {
    #[command(subcommand)]
    command: KotlinCommand,
}

#[derive(Subcommand)]
enum KotlinCommand {
    #[command(about = "Execute a reference-profile module with its bounded entropy host")]
    RunReference {
        input: PathBuf,
        #[arg(long)]
        interpreter: PathBuf,
        #[arg(long)]
        script: Option<PathBuf>,
        #[arg(long)]
        host_output: Option<PathBuf>,
    },
    #[command(about = "Compile a Kotlin/WASI project and lower its generated Wasm")]
    Build {
        project: PathBuf,
        #[arg(long, default_value = "bank")]
        module: String,
        #[arg(long, value_enum, default_value = "development")]
        mode: BuildMode,
        #[arg(long)]
        gradle: Option<PathBuf>,
        #[arg(long)]
        offline: bool,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        report: Option<PathBuf>,
        #[arg(long)]
        wat: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "wasmtime")]
        target: Target,
        #[arg(long)]
        interpreter: Option<PathBuf>,
    },
    #[command(about = "Validate Wasm and check a runtime target without weakening persistence")]
    Check {
        input: PathBuf,
        #[arg(long, value_enum, default_value = "wasmtime")]
        target: Target,
        #[arg(long)]
        interpreter: Option<PathBuf>,
    },
    #[command(about = "Disassemble Wasm using the bundled transactional printer")]
    Print {
        input: PathBuf,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    #[command(about = "Inspect a Kotlin metadata sidecar and optional compiled module")]
    Inspect {
        #[arg(long = "metadata")]
        metadata: PathBuf,
        #[arg(long = "wasm")]
        wasm: Option<PathBuf>,
    },
    #[command(about = "Lower an existing Kotlin/Wasm module using its generated metadata")]
    Rewrite {
        input: PathBuf,
        #[arg(long = "metadata")]
        metadata: PathBuf,
        #[arg(long = "output")]
        output: PathBuf,
        #[arg(long = "report")]
        report: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "wasmtime")]
        target: Target,
        #[arg(long)]
        interpreter: Option<PathBuf>,
    },
}

pub fn main() -> Result<()> {
    let mut stdout = std::io::stdout();
    run(KotlinCli::parse(), &mut stdout)
}

pub fn run(cli: KotlinCli, stdout: &mut impl Write) -> Result<()> {
    match cli.command {
        KotlinCommand::RunReference {
            input,
            interpreter,
            script,
            host_output,
        } => {
            let commands = if let Some(script) = script {
                std::fs::read_to_string(script)?
            } else {
                "(tinvoke $program \"_start\")".to_string()
            };
            let report = super::reference_host::run(
                &read_bytes(&input)?,
                &interpreter,
                &commands,
                host_output.as_deref(),
            )?;
            writeln!(stdout, "{}", serde_json::to_string_pretty(&report)?)?;
        }
        KotlinCommand::Build {
            project,
            module,
            mode,
            gradle,
            offline,
            output,
            report,
            wat,
            target,
            interpreter,
        } => {
            let report = build_project(BuildOptions {
                project: &project,
                module: &module,
                mode,
                gradle: gradle.as_deref(),
                offline,
                output: &output,
                target,
                interpreter: interpreter.as_deref(),
                report: report.as_deref(),
                wat: wat.as_deref(),
            })?;
            writeln!(stdout, "{}", serde_json::to_string_pretty(&report)?)?;
        }
        KotlinCommand::Check {
            input,
            target,
            interpreter,
        } => {
            let report = check_module(&read_bytes(&input)?, target, interpreter.as_deref())?;
            writeln!(stdout, "{}", serde_json::to_string_pretty(&report)?)?;
            require_compatible(&report)?;
        }
        KotlinCommand::Print { input, output } => {
            let text = wasmprinter::print_bytes(read_bytes(&input)?)?;
            if let Some(output) = output {
                create_parent_dir(&output)?;
                write_bytes(&output, text)?;
            } else {
                write!(stdout, "{text}")?;
            }
        }
        KotlinCommand::Inspect { metadata, wasm } => {
            let bytes = read_bytes(&metadata)?;
            let sidecar = super::metadata::parse_kotlin_sidecar(&bytes[..])
                .with_context(|| format!("failed to parse {}", metadata.display()))?;
            let report = super::inspect::inspect_sidecar(&sidecar);
            if let Some(wasm) = wasm {
                let wasm_bytes = read_bytes(&wasm)?;
                let wasm_shape = super::inspect::inspect_wasm_shape(&wasm_bytes)
                    .with_context(|| format!("failed to inspect {}", wasm.display()))?;
                let mut value = serde_json::to_value(&report)?;
                value["wasm_shape"] = serde_json::to_value(&wasm_shape)?;
                writeln!(stdout, "{}", serde_json::to_string_pretty(&value)?)?;
            } else {
                writeln!(stdout, "{}", serde_json::to_string_pretty(&report)?)?;
            }
        }
        KotlinCommand::Rewrite {
            input,
            metadata,
            output,
            report,
            target,
            interpreter,
        } => {
            let result = rewrite_file(&input, &metadata, &output, target, interpreter.as_deref())?;
            if let Some(report_path) = report {
                create_parent_dir(&report_path)?;
                write_json(&report_path, &result.rewrite)?;
            }
        }
    }

    Ok(())
}
