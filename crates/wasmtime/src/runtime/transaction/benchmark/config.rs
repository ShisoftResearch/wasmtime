use super::super::TransactionConcurrencyPolicy;
use crate::prelude::*;
use serde_derive::{Deserialize, Serialize};
use std::path::Path;

pub(super) const MAX_BENCHMARK_PHASE_MS: u64 = 24 * 60 * 60 * 1_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum BackendKind {
    Vmemory,
    FileBacked,
    /// Native Optane fsdax storage (`transaction-storage-optane`). Files are
    /// created under `WASMTIME_TRANSACTION_BENCH_PMEM_DIR`, which must be on a
    /// `dax=always` mount; the runtime's preflight rejects anything else.
    OptanePmem,
}

/// Directory for `optane-pmem` benchmark storage.
pub(super) const PMEM_DIRECTORY_ENV: &str = "WASMTIME_TRANSACTION_BENCH_PMEM_DIR";
/// Log blocks (512 KiB each) per `optane-pmem` cell; default 4096 (2 GiB).
pub(super) const PMEM_LOG_BLOCKS_ENV: &str = "WASMTIME_TRANSACTION_BENCH_PMEM_LOG_BLOCKS";

impl BackendKind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Vmemory => "vmemory",
            Self::FileBacked => "file-backed",
            Self::OptanePmem => "optane-pmem",
        }
    }

    pub(super) fn is_durable(self) -> bool {
        !matches!(self, Self::Vmemory)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum WorkloadKind {
    ReadOnly,
    DisjointWrites,
    HotKey,
    WriteSkew,
    /// Object cells only: transfers between accounts; the read operation is
    /// an audit of every account (`object.rs`).
    Bank,
}

/// What a cell's transactions access. Linear memory commits through the
/// benchmark's tmemory kernels (`storage.rs`), where Zero and Undo share one
/// path; objects commit through the production commit driver
/// (`transaction_commit_for_test`, as `logging_cost_profile_tests.rs`), which
/// is where the logging schemes differ (`object.rs`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum DataKind {
    #[default]
    LinearMemory,
    Object,
}

impl DataKind {
    /// The workloads defined over this kind of data. Linear memory keeps the
    /// original four; read-only object transactions are the read share of
    /// every object workload (`read_ratios`), so there is no separate
    /// read-only object workload.
    pub(super) fn supports(self, workload: WorkloadKind) -> bool {
        match self {
            Self::LinearMemory => workload != WorkloadKind::Bank,
            Self::Object => workload != WorkloadKind::ReadOnly,
        }
    }
}

fn default_data_kinds() -> Vec<DataKind> {
    vec![DataKind::LinearMemory]
}

fn default_read_ratios() -> Vec<u8> {
    vec![0]
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct BenchmarkRequest {
    pub schema_version: u32,
    pub expected_policy: String,
    pub warmup_ms: u64,
    pub measure_ms: u64,
    pub repetitions: u32,
    pub backends: Vec<BackendKind>,
    pub workloads: Vec<WorkloadKind>,
    pub workers: Vec<usize>,
    pub seed: u64,
    pub gc_commit_interval: u64,
    pub include_tfunc_control: bool,
    /// Schema 3: the data axis. Schema-2 requests mean linear memory.
    #[serde(default = "default_data_kinds")]
    pub data_kinds: Vec<DataKind>,
    /// Schema 3: percent of an object cell's logical operations that are
    /// read-only transactions (0-100). Linear-memory cells ignore it: their
    /// read share is the workload (`read-only` is 100 %, the others 0 %).
    #[serde(default = "default_read_ratios")]
    pub read_ratios: Vec<u8>,
    /// Schema 3: whether persistent GC runs inside the measurement window.
    /// Linear memory: the periodic barrier every `gc_commit_interval` write
    /// commits (schema 2 always ran it). Objects: a Store-level persistent GC
    /// call at the same cadence, which the runtime admits only with one
    /// attached Store, so object cells with GC on have one worker.
    #[serde(default = "default_true")]
    pub gc: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(super) struct CellSpec {
    pub policy: String,
    pub visibility_mode: String,
    pub concurrency_control: String,
    /// Primary durability logging scheme compiled into the build.
    pub logging_scheme: String,
    /// Object addressing compiled into the build: `table` or `offset`.
    pub addressing: String,
    pub compiled_features: Vec<String>,
    pub backend: BackendKind,
    pub data_kind: DataKind,
    pub workload: WorkloadKind,
    /// Object cells: the read-only share of logical operations, percent.
    pub read_ratio_percent: Option<u8>,
    pub gc: bool,
    pub workers: usize,
    pub repetition: u32,
    pub seed: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum MatrixDisposition {
    Run,
    Skipped(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct MatrixEntry {
    pub spec: CellSpec,
    pub disposition: MatrixDisposition,
}

impl BenchmarkRequest {
    pub(super) fn quick(expected_policy: String) -> Self {
        Self {
            schema_version: 2,
            expected_policy,
            warmup_ms: 100,
            measure_ms: 500,
            repetitions: 1,
            backends: vec![BackendKind::Vmemory, BackendKind::FileBacked],
            workloads: vec![
                WorkloadKind::ReadOnly,
                WorkloadKind::DisjointWrites,
                WorkloadKind::HotKey,
                WorkloadKind::WriteSkew,
            ],
            workers: vec![1, 2, 4, 8, 16],
            seed: 0x5eed_5eed_d15c_a11e,
            gc_commit_interval: 4096,
            include_tfunc_control: true,
            data_kinds: default_data_kinds(),
            read_ratios: default_read_ratios(),
            gc: true,
        }
    }

    pub(super) fn read(path: &Path) -> Result<Self> {
        let contents = std::fs::read(path)?;
        Ok(serde_json::from_slice(&contents)?)
    }

    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.schema_version, 2 | 3),
            "unsupported request schema version {}",
            self.schema_version
        );
        ensure!(!self.data_kinds.is_empty(), "data axis must not be empty");
        ensure!(
            !has_duplicates(&self.data_kinds),
            "data axis must not contain duplicates"
        );
        ensure!(!self.read_ratios.is_empty(), "read-ratio axis must not be empty");
        ensure!(
            !has_duplicates(&self.read_ratios),
            "read-ratio axis must not contain duplicates"
        );
        ensure!(
            self.read_ratios.iter().all(|ratio| *ratio <= 100),
            "read ratios are percentages (0-100)"
        );
        ensure!(self.warmup_ms > 0, "warmup duration must be nonzero");
        ensure!(self.measure_ms > 0, "measurement duration must be nonzero");
        ensure!(
            self.warmup_ms <= MAX_BENCHMARK_PHASE_MS && self.measure_ms <= MAX_BENCHMARK_PHASE_MS,
            "benchmark warmup and measurement duration must each be at most {MAX_BENCHMARK_PHASE_MS} milliseconds"
        );
        ensure!(self.repetitions > 0, "repetitions must be nonzero");
        ensure!(
            self.gc_commit_interval > 0,
            "GC commit interval must be nonzero"
        );
        ensure!(!self.backends.is_empty(), "backend axis must not be empty");
        ensure!(
            !self.workloads.is_empty(),
            "workload axis must not be empty"
        );
        ensure!(!self.workers.is_empty(), "worker axis must not be empty");
        ensure!(
            !has_duplicates(&self.backends),
            "backend axis must not contain duplicates"
        );
        ensure!(
            !has_duplicates(&self.workloads),
            "workload axis must not contain duplicates"
        );
        ensure!(
            !has_duplicates(&self.workers),
            "worker axis must not contain duplicates"
        );
        ensure!(
            self.workers.iter().all(|workers| *workers > 0),
            "worker counts must be nonzero"
        );
        if self.backends.contains(&BackendKind::OptanePmem) {
            ensure!(
                cfg!(feature = "transaction-storage-optane"),
                "optane-pmem backend requires the transaction-storage-optane feature"
            );
            ensure!(
                std::env::var_os(PMEM_DIRECTORY_ENV).is_some(),
                "optane-pmem backend requires {PMEM_DIRECTORY_ENV} on a fsdax mount"
            );
        }
        ensure!(
            self.expected_policy == compiled_policy_name(),
            "requested policy {} does not match compiled policy {}",
            self.expected_policy,
            compiled_policy_name()
        );
        Ok(())
    }

    pub(super) fn cells(&self, available_parallelism: usize) -> Vec<MatrixEntry> {
        let features = compiled_transaction_features()
            .iter()
            .map(|feature| (*feature).to_string())
            .collect::<Vec<_>>();
        let mut cells = Vec::new();

        for &data_kind in &self.data_kinds {
            let ratios: Vec<Option<u8>> = match data_kind {
                DataKind::LinearMemory => vec![None],
                DataKind::Object => self.read_ratios.iter().copied().map(Some).collect(),
            };
            for &backend in &self.backends {
                for &workload in &self.workloads {
                    if !data_kind.supports(workload) {
                        continue;
                    }
                    for &read_ratio_percent in &ratios {
                        for &workers in &self.workers {
                            for repetition in 0..self.repetitions {
                                let spec = CellSpec {
                                    policy: compiled_policy_name().to_string(),
                                    visibility_mode: compiled_visibility_mode().to_string(),
                                    concurrency_control: compiled_concurrency_control_name()
                                        .to_string(),
                                    logging_scheme: compiled_logging_scheme_name().to_string(),
                                    addressing: compiled_addressing_name().to_string(),
                                    compiled_features: features.clone(),
                                    backend,
                                    data_kind,
                                    workload,
                                    read_ratio_percent,
                                    gc: self.gc,
                                    workers,
                                    repetition,
                                    seed: self.seed,
                                };
                                let disposition = cell_disposition(&spec, available_parallelism);
                                cells.push(MatrixEntry { spec, disposition });
                            }
                        }
                    }
                }
            }
        }

        cells
    }
}

/// Whether a cell runs, or the reason it cannot (reported as a skipped cell,
/// never dropped).
fn cell_disposition(spec: &CellSpec, available_parallelism: usize) -> MatrixDisposition {
    let workers = spec.workers;
    if workers > available_parallelism {
        return MatrixDisposition::Skipped(format!(
            "worker count {workers} exceeds available parallelism {available_parallelism}"
        ));
    }
    if spec.data_kind == DataKind::Object {
        if spec.backend == BackendKind::Vmemory {
            return MatrixDisposition::Skipped(
                "not admitted: object cells need checked persistent storage (file-backed or optane-pmem)"
                    .into(),
            );
        }
        if spec.gc && workers > 1 {
            return MatrixDisposition::Skipped(
                "not admitted: a durable persistent GC call requires exactly one attached Store \
                 (`begin_gc_with_policy`, region_runtime.rs), and every object worker is a Store"
                    .into(),
            );
        }
    }
    MatrixDisposition::Run
}

fn has_duplicates<T: Eq>(items: &[T]) -> bool {
    items
        .iter()
        .enumerate()
        .any(|(index, item)| items[index + 1..].contains(item))
}

pub(super) fn compiled_policy_name() -> &'static str {
    match (
        cfg!(feature = "transaction-mvcc"),
        TransactionConcurrencyPolicy::default_for_build(),
    ) {
        (false, policy) => single_version_policy_name(policy),
        (true, TransactionConcurrencyPolicy::LockBased) => "mvcc-lockbased",
        (true, TransactionConcurrencyPolicy::NoWaitAbort) => "mvcc-no-wait",
        (true, TransactionConcurrencyPolicy::StrictTwoPhaseLocking) => "mvcc-strict-2pl",
        (true, TransactionConcurrencyPolicy::WoundWait) => "mvcc-wound-wait",
        (true, TransactionConcurrencyPolicy::WaitDie) => "mvcc-wait-die",
        (true, TransactionConcurrencyPolicy::OptimisticValidation) => "mvcc-optimistic",
        (true, TransactionConcurrencyPolicy::TimestampOrdering) => "mvcc-timestamp",
    }
}

pub(super) fn compiled_visibility_mode() -> &'static str {
    if cfg!(feature = "transaction-mvcc") {
        "mvcc"
    } else {
        "single-version"
    }
}

pub(super) fn compiled_concurrency_control_name() -> &'static str {
    single_version_policy_name(TransactionConcurrencyPolicy::default_for_build())
}

fn single_version_policy_name(policy: TransactionConcurrencyPolicy) -> &'static str {
    match policy {
        TransactionConcurrencyPolicy::LockBased => "lockbased",
        TransactionConcurrencyPolicy::NoWaitAbort => "no-wait",
        TransactionConcurrencyPolicy::StrictTwoPhaseLocking => "strict-2pl",
        TransactionConcurrencyPolicy::WoundWait => "wound-wait",
        TransactionConcurrencyPolicy::WaitDie => "wait-die",
        TransactionConcurrencyPolicy::OptimisticValidation => "optimistic",
        TransactionConcurrencyPolicy::TimestampOrdering => "timestamp",
    }
}

pub(super) fn compiled_logging_scheme_name() -> &'static str {
    <crate::runtime::transaction::SelectedLoggingScheme as crate::runtime::transaction::LoggingScheme>::NAME
}

pub(super) fn compiled_addressing_name() -> &'static str {
    if cfg!(feature = "transaction-address-offset") {
        "offset"
    } else {
        "table"
    }
}

pub(super) fn compiled_transaction_features() -> &'static [&'static str] {
    match (
        cfg!(feature = "transaction-mvcc"),
        TransactionConcurrencyPolicy::default_for_build(),
    ) {
        (false, TransactionConcurrencyPolicy::LockBased) => &["transaction-cc-lockbased"],
        (false, TransactionConcurrencyPolicy::NoWaitAbort) => &["transaction-cc-nowait-abort"],
        (false, TransactionConcurrencyPolicy::StrictTwoPhaseLocking) => {
            &["transaction-cc-strict-2pl"]
        }
        (false, TransactionConcurrencyPolicy::WoundWait) => &["transaction-cc-wound-wait"],
        (false, TransactionConcurrencyPolicy::WaitDie) => &["transaction-cc-wait-die"],
        (false, TransactionConcurrencyPolicy::OptimisticValidation) => {
            &["transaction-cc-optimistic-validation"]
        }
        (false, TransactionConcurrencyPolicy::TimestampOrdering) => {
            &["transaction-cc-timestamp-ordering"]
        }
        (true, TransactionConcurrencyPolicy::LockBased) => {
            &["transaction-mvcc", "transaction-cc-lockbased"]
        }
        (true, TransactionConcurrencyPolicy::NoWaitAbort) => {
            &["transaction-mvcc", "transaction-cc-nowait-abort"]
        }
        (true, TransactionConcurrencyPolicy::StrictTwoPhaseLocking) => {
            &["transaction-mvcc", "transaction-cc-strict-2pl"]
        }
        (true, TransactionConcurrencyPolicy::WoundWait) => {
            &["transaction-mvcc", "transaction-cc-wound-wait"]
        }
        (true, TransactionConcurrencyPolicy::WaitDie) => {
            &["transaction-mvcc", "transaction-cc-wait-die"]
        }
        (true, TransactionConcurrencyPolicy::OptimisticValidation) => {
            &["transaction-mvcc", "transaction-cc-optimistic-validation"]
        }
        (true, TransactionConcurrencyPolicy::TimestampOrdering) => {
            &["transaction-mvcc", "transaction-cc-timestamp-ordering"]
        }
    }
}

#[test]
fn quick_request_expands_and_marks_unsupported_workers() {
    let request = BenchmarkRequest::quick(compiled_policy_name().to_string());
    let cells = request.cells(4);
    assert_eq!(cells.len(), 2 * 4 * 5);
    assert!(cells.iter().any(|entry| {
        entry.spec.workers == 16
            && matches!(&entry.disposition, MatrixDisposition::Skipped(reason)
                if reason == "worker count 16 exceeds available parallelism 4")
    }));
}

#[test]
fn request_rejects_a_policy_other_than_the_compiled_policy() {
    let mut request = BenchmarkRequest::quick("definitely-not-this-build".into());
    let error = request.validate().unwrap_err().to_string();
    assert!(error.contains("requested policy"), "{error}");
    request.expected_policy = compiled_policy_name().into();
    request.validate().unwrap();
}

#[test]
fn approved_single_version_policy_names_match_the_orchestrator_contract() {
    assert_eq!(
        single_version_policy_name(TransactionConcurrencyPolicy::LockBased),
        "lockbased"
    );
    assert_eq!(
        single_version_policy_name(TransactionConcurrencyPolicy::NoWaitAbort),
        "no-wait"
    );
    assert_eq!(
        single_version_policy_name(TransactionConcurrencyPolicy::StrictTwoPhaseLocking),
        "strict-2pl"
    );
    assert_eq!(
        single_version_policy_name(TransactionConcurrencyPolicy::WoundWait),
        "wound-wait"
    );
    assert_eq!(
        single_version_policy_name(TransactionConcurrencyPolicy::WaitDie),
        "wait-die"
    );
    assert_eq!(
        single_version_policy_name(TransactionConcurrencyPolicy::OptimisticValidation),
        "optimistic"
    );
    assert_eq!(
        single_version_policy_name(TransactionConcurrencyPolicy::TimestampOrdering),
        "timestamp"
    );
}

#[test]
fn request_rejects_phase_durations_above_twenty_four_hours() {
    const TWENTY_FOUR_HOURS_MS: u64 = 24 * 60 * 60 * 1_000;
    let mut request = BenchmarkRequest::quick(compiled_policy_name().into());

    request.warmup_ms = TWENTY_FOUR_HOURS_MS + 1;
    let error = request.validate().unwrap_err().to_string();
    assert!(error.contains("at most"), "{error}");

    request.warmup_ms = TWENTY_FOUR_HOURS_MS;
    request.measure_ms = TWENTY_FOUR_HOURS_MS + 1;
    let error = request.validate().unwrap_err().to_string();
    assert!(error.contains("at most"), "{error}");

    request.measure_ms = TWENTY_FOUR_HOURS_MS;
    request.validate().unwrap();
}
