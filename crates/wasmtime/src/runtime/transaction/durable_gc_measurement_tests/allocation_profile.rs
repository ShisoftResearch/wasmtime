//! Harness-owned opt-in process-wide requested-allocation run. JSON construction
//! stays outside GC/Recovery phases and is charged as application/harness work.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "linux")]
use crate::runtime::transaction::allocation_measurement as measurement;

static ACTIVE: AtomicBool = AtomicBool::new(false);

pub(super) struct Run {
    #[cfg(target_os = "linux")]
    inner: Option<measurement::Run<'static>>,
}

impl Run {
    pub(super) fn begin_from_env() -> Result<Self> {
        let enabled = match std::env::var_os(format!("{PREFIX}PROFILE")) {
            None => false,
            Some(value) if value == "0" => false,
            Some(value) if value == "1" => true,
            Some(_) => bail!("PROFILE must be 0 or 1"),
        };
        #[cfg(target_os = "linux")]
        {
            let inner = if enabled {
                Some(
                    measurement::begin(measurement::Config::default()).map_err(|error| {
                        crate::format_err!("cannot begin allocation profile: {error:?}")
                    })?,
                )
            } else {
                None
            };
            ACTIVE.store(enabled, Ordering::Release);
            Ok(Self { inner })
        }
        #[cfg(not(target_os = "linux"))]
        {
            ensure!(!enabled, "allocation profiling requires Linux libtests");
            Ok(Self {})
        }
    }

    pub(super) fn configuration(&self) -> Value {
        #[cfg(target_os = "linux")]
        if self.inner.is_some() {
            return json!({"enabled": true, "config": measurement::Config::default(),
                "instrumentation_storage_bytes": measurement::instrumentation_bytes(),
                "pointer_table_capacity": measurement::TABLE_CAPACITY,
                "timing_scope": "instrumented; allocator bookkeeping serializes operations; not a baseline latency comparison",
                "scope": "one process-wide requested-allocation run spanning engine and all scenarios; allocation origins and activity/windows are distinct; Resident labels explicitly tagged owner allocations, including staged clones and failed-operation staging, not only currently installed resident state; coverage is partial and moved-in buffers retain their original origin",
                "limits": "pre-run allocations excluded; requested hook-lifetime overlap envelopes are not physical peaks/RSS/mmap/allocator metadata; retained GC-origin bytes are not pure workspace; usable bytes disabled"});
        }
        json!({"enabled": false})
    }

    /// Finish before constructing final JSON. Return validity separately so the
    /// caller can preserve an INVALID snapshot in its ledger before failing.
    pub(super) fn finish(mut self) -> Result<(Value, bool)> {
        ACTIVE.store(false, Ordering::Release);
        #[cfg(target_os = "linux")]
        if let Some(run) = self.inner.take() {
            let snapshot = run.finish();
            let valid = snapshot.is_valid();
            return Ok((
                json!({"enabled": true, "valid": valid,
                "instrumentation_storage_bytes": measurement::instrumentation_bytes(),
                "snapshot": snapshot,
                "timing_scope": "instrumented; use profiling-disabled runs for baseline latency"}),
                valid,
            ));
        }
        Ok((Value::Null, true))
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
        // The inner Run closes on early error; never reset/rebegin a live map.
    }
}

pub(super) struct Guard {
    #[cfg(target_os = "linux")]
    _inner: Option<measurement::PhaseWindow<'static>>,
}

fn phase(recovery: bool) -> Result<Guard> {
    #[cfg(target_os = "linux")]
    {
        let inner = if ACTIVE.load(Ordering::Acquire) {
            measurement::phase_scope(if recovery {
                measurement::Phase::Recovery
            } else {
                measurement::Phase::Gc
            })
            .map_err(|error| crate::format_err!("allocation profile phase failed: {error:?}"))?
        } else {
            None
        };
        Ok(Guard { _inner: inner })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = recovery;
        Ok(Guard {})
    }
}

pub(super) fn gc_phase() -> Result<Guard> {
    phase(false)
}
pub(super) fn recovery_phase() -> Result<Guard> {
    phase(true)
}
pub(super) fn snapshot() -> Result<Value> {
    #[cfg(target_os = "linux")]
    if ACTIVE.load(Ordering::Acquire) {
        let snapshot = measurement::snapshot();
        return Ok(json!({"valid": snapshot.is_valid(), "snapshot": snapshot}));
    }
    Ok(Value::Null)
}
