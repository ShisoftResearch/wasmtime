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
        match value {
            "zero" => Ok(Self::Zero),
            "redo" => Ok(Self::Redo),
            "undo" => Ok(Self::Undo),
            _ => Err(invalid("logging must be zero, redo or undo")),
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
        match value {
            "on" => Ok(Self::On),
            "off" => Ok(Self::Off),
            _ => Err(invalid("object-table must be on or off")),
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
