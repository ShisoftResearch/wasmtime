//! Raw physical endpoints are not final-LP commit markers. Only a complete
//! selected seal can discharge abandoned transactions or supersede maintenance.
use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CapturedEndpoint {
    pub(crate) last_log: Option<ControlLogPosition>,
    pub(crate) next_log_sequence: u32,
    pub(crate) next_object_data_sequence: u32,
    pub(crate) next_undo_data_sequence: u32,
    pub(crate) application_commits: u64,
    /// Includes provisional entries; 2^31 denotes exhausted transaction IDs.
    pub(crate) next_txid: u32,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CommittedBoundary {
    pub(crate) position: ControlLogPosition,
    pub(crate) txid: u32,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AbandonedStream {
    pub(crate) endpoint: CapturedEndpoint,
    pub(crate) last_committed: Option<CommittedBoundary>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MaintenanceReplacement {
    Pgc { through_epoch: u64 },
    PreviousControl,
    PreviousCarriers,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MaintenanceResume {
    RequiredTail(ControlLogPosition),
    EmptyFrontier,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MaintenancePrefix {
    pub(crate) endpoint: CapturedEndpoint,
    pub(crate) resume: MaintenanceResume,
    pub(crate) replacement: MaintenanceReplacement,
}
impl CapturedEndpoint {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            (1..=1u32 << 31).contains(&self.next_txid),
            "invalid endpoint transaction floor"
        );
        match self.last_log {
            Some(p) => ensure!(
                p.sequence.checked_add(1) == Some(self.next_log_sequence),
                "endpoint log floor is not exact successor"
            ),
            None => ensure!(
                self.next_log_sequence == 0 && self.application_commits == 0,
                "unallocated endpoint has history"
            ),
        }
        Ok(())
    }
    pub(super) fn encoded_len(&self) -> usize {
        28 + if self.last_log.is_some() { 16 } else { 0 }
    }
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        put32(out, u32::from(self.last_log.is_some()));
        if let Some(p) = self.last_log {
            p.encode(out);
        }
        put32(out, self.next_log_sequence);
        put32(out, self.next_object_data_sequence);
        put32(out, self.next_undo_data_sequence);
        put64(out, self.application_commits);
        put32(out, self.next_txid);
    }
    pub(super) fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let last_log = match r.u32()? {
            0 => None,
            1 => Some(ControlLogPosition::decode(r)?),
            _ => bail!("unknown endpoint presence"),
        };
        let value = Self {
            last_log,
            next_log_sequence: r.u32()?,
            next_object_data_sequence: r.u32()?,
            next_undo_data_sequence: r.u32()?,
            application_commits: r.u64()?,
            next_txid: r.u32()?,
        };
        value.validate()?;
        Ok(value)
    }
}
impl AbandonedStream {
    pub(super) fn validate(&self) -> Result<()> {
        self.endpoint.validate()?;
        match self.last_committed {
            Some(c) => {
                let end = self
                    .endpoint
                    .last_log
                    .context("committed endpoint missing log")?;
                ensure!(
                    c.position.entry > 0
                        && c.txid < self.endpoint.next_txid
                        && self.endpoint.application_commits > 0,
                    "invalid abandoned committed boundary/count"
                );
                ensure!(
                    (c.position.sequence, c.position.entry) <= (end.sequence, end.entry)
                        && (c.position.sequence != end.sequence
                            || (c.position.block == end.block
                                && c.position.generation == end.generation)),
                    "abandoned committed boundary exceeds endpoint"
                );
            }
            None => ensure!(
                self.endpoint.application_commits == 0,
                "abandoned commit count lacks actual boundary"
            ),
        }
        Ok(())
    }
    pub(super) fn encoded_len(&self) -> usize {
        self.endpoint.encoded_len() + 4 + if self.last_committed.is_some() { 20 } else { 0 }
    }
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        self.endpoint.encode(out);
        put32(out, u32::from(self.last_committed.is_some()));
        if let Some(c) = self.last_committed {
            c.position.encode(out);
            put32(out, c.txid);
        }
    }
    pub(super) fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let endpoint = CapturedEndpoint::decode(r)?;
        let last_committed = match r.u32()? {
            0 => None,
            1 => Some(CommittedBoundary {
                position: ControlLogPosition::decode(r)?,
                txid: r.u32()?,
            }),
            _ => bail!("unknown committed endpoint presence"),
        };
        let v = Self {
            endpoint,
            last_committed,
        };
        v.validate()?;
        Ok(v)
    }
}
impl MaintenancePrefix {
    pub(super) fn validate(&self) -> Result<()> {
        self.endpoint.validate()?;
        ensure!(
            self.endpoint.application_commits == 0,
            "maintenance contributes application commits"
        );
        if let MaintenanceResume::RequiredTail(p) = self.resume {
            ensure!(
                p.entry == 0 && p.sequence == self.endpoint.next_log_sequence,
                "maintenance successor mismatch"
            );
        }
        if let MaintenanceReplacement::Pgc { through_epoch } = self.replacement {
            through_epoch
                .checked_add(1)
                .context("PGC supersession epoch exhausted")?;
        }
        Ok(())
    }
    pub(super) fn encoded_len(&self) -> usize {
        self.endpoint.encoded_len()
            + 4
            + if matches!(self.replacement, MaintenanceReplacement::Pgc { .. }) {
                8
            } else {
                0
            }
            + 4
            + if matches!(self.resume, MaintenanceResume::RequiredTail(_)) {
                16
            } else {
                0
            }
    }
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        self.endpoint.encode(out);
        match self.replacement {
            MaintenanceReplacement::Pgc { through_epoch } => {
                put32(out, 0);
                put64(out, through_epoch)
            }
            MaintenanceReplacement::PreviousControl => put32(out, 1),
            MaintenanceReplacement::PreviousCarriers => put32(out, 2),
        };
        match self.resume {
            MaintenanceResume::RequiredTail(p) => {
                put32(out, 0);
                p.encode(out)
            }
            MaintenanceResume::EmptyFrontier => put32(out, 1),
        }
    }
    pub(super) fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let endpoint = CapturedEndpoint::decode(r)?;
        let replacement = match r.u32()? {
            0 => MaintenanceReplacement::Pgc {
                through_epoch: r.u64()?,
            },
            1 => MaintenanceReplacement::PreviousControl,
            2 => MaintenanceReplacement::PreviousCarriers,
            _ => bail!("unknown maintenance replacement"),
        };
        let resume = match r.u32()? {
            0 => MaintenanceResume::RequiredTail(ControlLogPosition::decode(r)?),
            1 => MaintenanceResume::EmptyFrontier,
            _ => bail!("unknown maintenance resume"),
        };
        let v = Self {
            endpoint,
            resume,
            replacement,
        };
        v.validate()?;
        Ok(v)
    }
}
impl CapturedStreamState {
    pub(crate) fn endpoint(&self) -> Option<&CapturedEndpoint> {
        match self {
            Self::Abandoned(a) => Some(&a.endpoint),
            Self::SupersededPrefix(p) => Some(&p.endpoint),
            _ => None,
        }
    }
    pub(crate) fn is_abandoned(&self) -> bool {
        matches!(self, Self::Abandoned(_))
    }
    pub(crate) fn data_floors(&self) -> (u32, u32) {
        match self {
            Self::Closed(c) => (c.next_object_data_sequence, c.next_undo_data_sequence),
            Self::GenesisRetained {
                next_object_data_sequence,
                next_undo_data_sequence,
                ..
            } => (*next_object_data_sequence, *next_undo_data_sequence),
            _ => {
                let e = self.endpoint().unwrap();
                (e.next_object_data_sequence, e.next_undo_data_sequence)
            }
        }
    }
    pub(crate) fn application_commits(&self) -> u64 {
        match self {
            Self::Closed(c) => c.application_commits,
            Self::GenesisRetained { .. } => 0,
            _ => self.endpoint().unwrap().application_commits,
        }
    }
    pub(crate) fn next_txid_floor(&self) -> u32 {
        match self {
            Self::Closed(c) => c.final_txid + 1,
            Self::GenesisRetained { .. } => 1,
            _ => self.endpoint().unwrap().next_txid,
        }
    }
}
