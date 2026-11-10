//! Shared contracts for the file-backed policy experiment, not Wasmtime APIs.
use std::io;

pub type Result<T> = io::Result<T>;

pub fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogMode {
    /// New authoritative versions plus decisions; no extra value-image journal.
    Zero,
    Redo,
    Undo,
}

impl LogMode {
    pub fn parse(value: &str) -> Result<Self> {
        let mode = match value {
            "zero" => Self::Zero,
            "redo" => Self::Redo,
            "undo" => Self::Undo,
            _ => return Err(invalid("logging must be zero, redo or undo")),
        };
        mode.ensure_compiled()?;
        Ok(mode)
    }

    pub const fn compiled() -> &'static [Self] {
        &[
            #[cfg(feature = "logging-zero")]
            Self::Zero,
            #[cfg(feature = "logging-redo")]
            Self::Redo,
            #[cfg(feature = "logging-undo")]
            Self::Undo,
        ]
    }

    pub fn default_for_build() -> Self {
        Self::compiled()[0]
    }

    pub fn ensure_compiled(self) -> Result<()> {
        if Self::compiled().contains(&self) {
            Ok(())
        } else {
            Err(invalid("logging policy is not compiled into this build"))
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::Redo => "redo",
            Self::Undo => "undo",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TableMode {
    On,
    Off,
}

impl TableMode {
    pub fn parse(value: &str) -> Result<Self> {
        let mode = match value {
            "on" => Self::On,
            "off" => Self::Off,
            _ => return Err(invalid("object-table must be on or off")),
        };
        mode.ensure_compiled()?;
        Ok(mode)
    }

    pub const fn compiled() -> &'static [Self] {
        &[
            #[cfg(feature = "object-table-indexed")]
            Self::On,
            #[cfg(feature = "object-table-scan")]
            Self::Off,
        ]
    }

    pub fn default_for_build() -> Self {
        Self::compiled()[0]
    }

    pub fn ensure_compiled(self) -> Result<()> {
        if Self::compiled().contains(&self) {
            Ok(())
        } else {
            Err(invalid(
                "object-finding policy is not compiled into this build",
            ))
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Record {
    pub id: u64,
    pub version: u64,
    pub tx: u64,
    pub fields: [u64; 2],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub offset: u64,
    pub record: Record,
}

/// Streams only validated accepted candidates. It may include obsolete versions.
/// This operation must not construct an ObjectId -> location index behind Off.
pub trait ObjectSource {
    fn scan(&mut self, visitor: &mut dyn FnMut(Candidate) -> Result<()>) -> Result<()>;
    fn read_at(&mut self, offset: u64) -> Result<Record>;
    fn quiescent(&self) -> bool;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IoStats {
    pub data_bytes_written: u64,
    pub value_log_bytes: u64,
    pub metadata_log_bytes: u64,
    pub syncs: u64,
    pub recovery_bytes_written: u64,
    pub bytes_read: u64,
    pub records_scanned: u64,
    pub steps: usize,
}
