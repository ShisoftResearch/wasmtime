//! Structural codec for flat control batches, not recovery or trim authority.
//!
//! A decoded/closed batch proves framing and SHA-256 integrity only. Its producer
//! must establish complete cumulative capture, real committed GCRL2 provenance,
//! pinned layouts, resolved undo, and reserved old/new overlap before sealing.
//! No ordinary publication is converted to a certificate here. Root versions
//! and empty replacements survive verbatim; there is no persisted object index.
//!
//! Encoding/hashing is synchronous O(encoded bytes). The accumulator retains
//! O(batch bytes + records) RAM, with no configured cap or spill path. Each frame
//! has checked u32 length (not the unrelated gc_pages 64 KiB limit). Scope in the
//! batch ID names the control publisher; individual payloads retain target scope.

use super::GcCopyCertificate;
use crate::prelude::*;
use crate::runtime::transaction::{
    PersistentRootKey, TableElementKey, pack_persistent_global_root_index,
    pack_persistent_table_root_index, unpack_persistent_global_root_index,
    unpack_persistent_table_root_index,
};
use crate::runtime::vm::{pack_tmemory_size_logical_id, unpack_tmemory_size_logical_id};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use sha2::{Digest, Sha256};

const SEAL_MAGIC: &[u8; 8] = b"GCSL0001";
const CARRIER_MAGIC: &[u8; 8] = b"GCCR0001";
const DIGEST_DOMAIN: &[u8] = b"wasmtime-transaction-control-closure-v1\0";
const COMMON_BYTES: usize = 48;
const CARRIER_BYTES: usize = COMMON_BYTES + 16;
pub(crate) const CONTROL_CLASS_COUNT: usize = 6;
const ENVELOPE_BYTES: usize = COMMON_BYTES + 8 + CONTROL_CLASS_COUNT * 8 + 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct ControlScope {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
}
impl ControlScope {
    fn validate(self) -> Result<()> {
        ensure!(
            self.incarnation_high != 0 || self.incarnation_low != 0,
            "zero control scope incarnation"
        );
        Ok(())
    }
    fn encode(self, out: &mut Vec<u8>) {
        put64(out, self.incarnation_high);
        put64(out, self.incarnation_low);
        put32(out, self.region);
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let s = Self {
            incarnation_high: r.u64()?,
            incarnation_low: r.u64()?,
            region: r.u32()?,
        };
        s.validate()?;
        Ok(s)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ControlBatchId {
    pub(crate) scope: ControlScope,
    pub(crate) serial: u64,
    pub(crate) nonce: u64,
}
impl ControlBatchId {
    fn validate(self) -> Result<()> {
        self.scope.validate()?;
        ensure!(
            self.serial != 0 && self.nonce != 0,
            "zero control serial or attempt nonce"
        );
        Ok(())
    }
    fn encode(self, out: &mut Vec<u8>) {
        self.scope.encode(out);
        put64(out, self.serial);
        put64(out, self.nonce);
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let id = Self {
            scope: ControlScope::decode(r)?,
            serial: r.u64()?,
            nonce: r.u64()?,
        };
        id.validate()?;
        Ok(id)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum ControlClass {
    Copy = 0,
    Global = 1,
    Table = 2,
    Size = 3,
    Cut = 4,
    Floors = 5,
}
impl ControlClass {
    fn decode(n: u32) -> Result<Self> {
        Ok(match n {
            0 => Self::Copy,
            1 => Self::Global,
            2 => Self::Table,
            3 => Self::Size,
            4 => Self::Cut,
            5 => Self::Floors,
            _ => bail!("unknown control carrier class"),
        })
    }
}

/// Untrusted wire position. It is not a CertifiedStreamStart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ControlLogPosition {
    pub(crate) block: u32,
    pub(crate) generation: u32,
    pub(crate) sequence: u32,
    pub(crate) entry: u32,
}
impl ControlLogPosition {
    fn encode(self, out: &mut Vec<u8>) {
        for n in [self.block, self.generation, self.sequence, self.entry] {
            put32(out, n);
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            block: r.u32()?,
            generation: r.u32()?,
            sequence: r.u32()?,
            entry: r.u32()?,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ControlResume {
    RetainedBoundary(ControlLogPosition),
    RetiredThroughBlock {
        first_retained: ControlLogPosition,
    },
    FullyRetiredEmpty {
        next_log_sequence: u32,
        next_data_sequence: u32,
    },
}

/// `closed.entry` is exclusive, after a real final LP, never an append offset.
/// Scope/stream apply to both positions. Empty never-committed streams cannot be
/// encoded as this type: their inventory/creation protocol needs separate work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ControlCut {
    pub(crate) scope: ControlScope,
    pub(crate) stream: u32,
    pub(crate) closed: ControlLogPosition,
    pub(crate) final_txid: u32,
    pub(crate) application_commits: u64,
    pub(crate) resume: ControlResume,
}
impl ControlCut {
    fn validate(&self) -> Result<()> {
        self.scope.validate()?;
        ensure!(
            self.closed.entry > 0 && self.final_txid <= u32::MAX >> 1,
            "control cut does not encode a closed transaction"
        );
        match self.resume {
            ControlResume::RetainedBoundary(p) => ensure!(
                p == self.closed,
                "retained control boundary differs from closed position"
            ),
            ControlResume::RetiredThroughBlock { first_retained: p } => {
                ensure!(
                    p.entry == 0 && self.closed.sequence.checked_add(1) == Some(p.sequence),
                    "retired control boundary lacks exact successor"
                );
            }
            ControlResume::FullyRetiredEmpty {
                next_log_sequence, ..
            } => ensure!(
                self.closed.sequence.checked_add(1) == Some(next_log_sequence),
                "empty control boundary lacks exact next log sequence"
            ),
        }
        Ok(())
    }
    fn encoded_len(&self) -> usize {
        20 + 4
            + 16
            + 4
            + 8
            + 4
            + match self.resume {
                ControlResume::FullyRetiredEmpty { .. } => 8,
                _ => 16,
            }
    }
    fn encode(&self, out: &mut Vec<u8>) {
        self.scope.encode(out);
        put32(out, self.stream);
        self.closed.encode(out);
        put32(out, self.final_txid);
        put64(out, self.application_commits);
        match self.resume {
            ControlResume::RetainedBoundary(p) => {
                put32(out, 0);
                p.encode(out);
            }
            ControlResume::RetiredThroughBlock { first_retained } => {
                put32(out, 1);
                first_retained.encode(out);
            }
            ControlResume::FullyRetiredEmpty {
                next_log_sequence,
                next_data_sequence,
            } => {
                put32(out, 2);
                put32(out, next_log_sequence);
                put32(out, next_data_sequence);
            }
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let scope = ControlScope::decode(r)?;
        let stream = r.u32()?;
        let closed = ControlLogPosition::decode(r)?;
        let final_txid = r.u32()?;
        let application_commits = r.u64()?;
        let resume = match r.u32()? {
            0 => ControlResume::RetainedBoundary(ControlLogPosition::decode(r)?),
            1 => ControlResume::RetiredThroughBlock {
                first_retained: ControlLogPosition::decode(r)?,
            },
            2 => ControlResume::FullyRetiredEmpty {
                next_log_sequence: r.u32()?,
                next_data_sequence: r.u32()?,
            },
            _ => bail!("unknown control resume mode"),
        };
        let cut = Self {
            scope,
            stream,
            closed,
            final_txid,
            application_commits,
            resume,
        };
        cut.validate()?;
        Ok(cut)
    }
}

/// Scalar authority for one target namespace; no per-ObjectId version map.
/// Values must be backed by committed evidence at semantic capture, not merely
/// process-local reservations. Version floors derive from surviving records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ControlFloors {
    pub(crate) scope: ControlScope,
    pub(crate) next_object_id: u64,
    pub(crate) next_stream_id: u32,
    pub(crate) next_copy_serial: u64,
    pub(crate) next_control_serial: u64,
    pub(crate) next_attempt_nonce: u64,
    pub(crate) next_gc_epoch: u64,
    pub(crate) application_commits: u64,
}
impl ControlFloors {
    fn validate(&self) -> Result<()> {
        self.scope.validate()?;
        ensure!(
            self.next_object_id <= 1u64 << 60,
            "control object allocation frontier overflow"
        );
        Ok(())
    }
    fn encode(&self, out: &mut Vec<u8>) {
        self.scope.encode(out);
        put64(out, self.next_object_id);
        put32(out, self.next_stream_id);
        for n in [
            self.next_copy_serial,
            self.next_control_serial,
            self.next_attempt_nonce,
            self.next_gc_epoch,
            self.application_commits,
        ] {
            put64(out, n);
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let f = Self {
            scope: ControlScope::decode(r)?,
            next_object_id: r.u64()?,
            next_stream_id: r.u32()?,
            next_copy_serial: r.u64()?,
            next_control_serial: r.u64()?,
            next_attempt_nonce: r.u64()?,
            next_gc_epoch: r.u64()?,
            application_commits: r.u64()?,
        };
        f.validate()?;
        Ok(f)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ControlPayload {
    /// Exact existing bytes. Decode validates GCRL2 shape, NOT its prior LP or
    /// body readback; those must be established by the writer/semantic reader.
    Copy([u8; GcCopyCertificate::ENCODED_LEN]),
    Global {
        instance: Option<u32>,
        index: u32,
        version: u32,
        roots: Vec<u64>,
    },
    Table {
        instance: Option<u32>,
        table: u32,
        element: u64,
        version: u32,
        roots: Vec<u64>,
    },
    Size {
        instance: Option<u32>,
        memory: u32,
        version: u32,
        pages: u64,
    },
    Cut(ControlCut),
    Floors(ControlFloors),
}

#[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
enum PayloadKey {
    CopySerial(ControlScope, u64),
    Root(u32, u64),
    Size(u64),
    Cut(ControlScope, u32),
    Floors(ControlScope),
}
impl ControlPayload {
    pub(crate) fn class(&self) -> ControlClass {
        match self {
            Self::Copy(_) => ControlClass::Copy,
            Self::Global { .. } => ControlClass::Global,
            Self::Table { .. } => ControlClass::Table,
            Self::Size { .. } => ControlClass::Size,
            Self::Cut(_) => ControlClass::Cut,
            Self::Floors(_) => ControlClass::Floors,
        }
    }
    fn key(&self) -> Result<PayloadKey> {
        Ok(match self {
            Self::Copy(bytes) => {
                let c = GcCopyCertificate::decode(bytes)?;
                PayloadKey::CopySerial(
                    ControlScope {
                        incarnation_high: c.expected.incarnation_high,
                        incarnation_low: c.expected.incarnation_low,
                        region: c.expected.region,
                    },
                    c.serial,
                )
            }
            Self::Global {
                instance, index, ..
            } => PayloadKey::Root(
                ControlClass::Global as u32,
                pack_persistent_global_root_index(*instance, *index)?,
            ),
            Self::Table {
                instance,
                table,
                element,
                ..
            } => PayloadKey::Root(
                ControlClass::Table as u32,
                pack_persistent_table_root_index(TableElementKey {
                    instance: *instance,
                    table_index: *table,
                    element_index: *element,
                })?,
            ),
            Self::Size {
                instance, memory, ..
            } => PayloadKey::Size(pack_tmemory_size_logical_id(*instance, *memory)?),
            Self::Cut(c) => PayloadKey::Cut(c.scope, c.stream),
            Self::Floors(f) => PayloadKey::Floors(f.scope),
        })
    }
    fn validate(&self) -> Result<()> {
        self.key()?;
        match self {
            Self::Global { roots, .. } | Self::Table { roots, .. } => {
                ensure!(
                    roots.iter().all(|id| *id < 1u64 << 60)
                        && roots.windows(2).all(|p| p[0] < p[1]),
                    "control roots must be unique ordered object IDs"
                );
                if matches!(self, Self::Global { .. }) {
                    ensure!(roots.len() <= 1, "control global has multiple roots");
                }
            }
            Self::Cut(c) => c.validate()?,
            Self::Floors(f) => f.validate()?,
            _ => {}
        }
        Ok(())
    }
    fn encoded_len(&self) -> Result<usize> {
        self.validate()?;
        let n = match self {
            Self::Copy(_) => GcCopyCertificate::ENCODED_LEN,
            Self::Global { roots, .. } | Self::Table { roots, .. } => 16usize
                .checked_add(
                    roots
                        .len()
                        .checked_mul(8)
                        .context("control roots length overflow")?,
                )
                .context("control roots length overflow")?,
            Self::Size { .. } => 20,
            Self::Cut(c) => c.encoded_len(),
            Self::Floors(_) => 72,
        };
        u32::try_from(n).context("control payload exceeds u32 framing")?;
        Ok(n)
    }
    fn encode_into(&self, out: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Copy(b) => out.extend_from_slice(b),
            Self::Global {
                instance,
                index,
                version,
                roots,
            } => encode_roots(
                out,
                pack_persistent_global_root_index(*instance, *index)?,
                *version,
                roots,
            )?,
            Self::Table {
                instance,
                table,
                element,
                version,
                roots,
            } => encode_roots(
                out,
                pack_persistent_table_root_index(TableElementKey {
                    instance: *instance,
                    table_index: *table,
                    element_index: *element,
                })?,
                *version,
                roots,
            )?,
            Self::Size {
                instance,
                memory,
                version,
                pages,
            } => {
                put64(out, pack_tmemory_size_logical_id(*instance, *memory)?);
                put32(out, *version);
                put64(out, *pages);
            }
            Self::Cut(c) => c.encode(out),
            Self::Floors(f) => f.encode(out),
        }
        Ok(())
    }
    fn decode(class: ControlClass, bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes);
        let payload = match class {
            ControlClass::Copy => {
                ensure!(
                    bytes.len() == GcCopyCertificate::ENCODED_LEN,
                    "invalid carried certificate length"
                );
                let b = r.take(bytes.len())?.try_into().unwrap();
                Self::Copy(b)
            }
            ControlClass::Global | ControlClass::Table => {
                let packed = r.u64()?;
                let version = r.u32()?;
                let count = r.u32()? as usize;
                // Check exact framing before any count-directed allocation.
                ensure!(
                    count.checked_mul(8) == Some(r.remaining()),
                    "invalid control root count/length"
                );
                let key = if class == ControlClass::Global {
                    unpack_persistent_global_root_index(packed)?
                } else {
                    unpack_persistent_table_root_index(packed)?
                };
                ensure!(
                    class != ControlClass::Global || count <= 1,
                    "control global has multiple roots"
                );
                let mut roots = Vec::new();
                roots
                    .try_reserve_exact(count)
                    .context("control roots allocation failed")?;
                for _ in 0..count {
                    roots.push(r.u64()?);
                }
                match key {
                    PersistentRootKey::Global {
                        instance,
                        global_index,
                    } => Self::Global {
                        instance,
                        index: global_index,
                        version,
                        roots,
                    },
                    PersistentRootKey::TableElement(k) => Self::Table {
                        instance: k.instance,
                        table: k.table_index,
                        element: k.element_index,
                        version,
                        roots,
                    },
                    _ => bail!("unsupported control root key"),
                }
            }
            ControlClass::Size => {
                let (instance, memory) = unpack_tmemory_size_logical_id(r.u64()?)?;
                Self::Size {
                    instance,
                    memory,
                    version: r.u32()?,
                    pages: r.u64()?,
                }
            }
            ControlClass::Cut => Self::Cut(ControlCut::decode(&mut r)?),
            ControlClass::Floors => Self::Floors(ControlFloors::decode(&mut r)?),
        };
        r.end()?;
        payload.validate()?;
        Ok(payload)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ControlCarrier {
    pub(crate) id: ControlBatchId,
    /// One-based contiguous ordinal, independent of LP transaction identity.
    pub(crate) ordinal: u64,
    pub(crate) payload: ControlPayload,
}
impl ControlCarrier {
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        self.id.validate()?;
        ensure!(self.ordinal > 0, "zero control ordinal");
        let n = self.payload.encoded_len()?;
        let len = CARRIER_BYTES
            .checked_add(n)
            .context("control frame overflow")?;
        let mut out = frame(CARRIER_MAGIC, len, self.id)?;
        put64(&mut out, self.ordinal);
        put32(&mut out, self.payload.class() as u32);
        put32(&mut out, u32::try_from(n)?);
        self.payload.encode_into(&mut out)?;
        ensure!(out.len() == len, "control carrier encoder length mismatch");
        Ok(out)
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        let (mut r, id) = read_frame(bytes, CARRIER_MAGIC)?;
        let ordinal = r.u64()?;
        ensure!(ordinal > 0, "zero control ordinal");
        let class = ControlClass::decode(r.u32()?)?;
        let n = r.u32()? as usize;
        ensure!(n == r.remaining(), "control payload length mismatch");
        let payload = ControlPayload::decode(class, r.take(n)?)?;
        r.end()?;
        Ok(Self {
            id,
            ordinal,
            payload,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ControlEnvelope {
    pub(crate) id: ControlBatchId,
    pub(crate) total: u64,
    pub(crate) counts: [u64; CONTROL_CLASS_COUNT],
    pub(crate) digest: [u8; 32],
}
impl ControlEnvelope {
    pub(crate) const ENCODED_LEN: usize = ENVELOPE_BYTES;
    fn validate(&self) -> Result<()> {
        self.id.validate()?;
        let sum = self.counts.iter().try_fold(0u64, |sum, n| {
            sum.checked_add(*n).context("control class count overflow")
        })?;
        ensure!(sum == self.total, "control total differs from class counts");
        Ok(())
    }
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut out = frame(SEAL_MAGIC, ENVELOPE_BYTES, self.id)?;
        put64(&mut out, self.total);
        for n in self.counts {
            put64(&mut out, n);
        }
        out.extend_from_slice(&self.digest);
        Ok(out)
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == ENVELOPE_BYTES,
            "invalid control envelope length"
        );
        let (mut r, id) = read_frame(bytes, SEAL_MAGIC)?;
        let total = r.u64()?;
        let mut counts = [0; CONTROL_CLASS_COUNT];
        for n in &mut counts {
            *n = r.u64()?;
        }
        let digest = r.take(32)?.try_into().unwrap();
        r.end()?;
        let e = Self {
            id,
            total,
            counts,
            digest,
        };
        e.validate()?;
        Ok(e)
    }
}

/// Structural closure only. Not a certificate of complete capture or safe trim.
#[derive(Debug)]
pub(crate) struct ControlBatchAccumulator {
    id: ControlBatchId,
    records: BTreeMap<u64, ControlCarrier>,
    keys: BTreeSet<PayloadKey>,
    poisoned: bool,
}
impl ControlBatchAccumulator {
    pub(crate) fn new(id: ControlBatchId) -> Result<Self> {
        id.validate()?;
        Ok(Self {
            id,
            records: BTreeMap::new(),
            keys: BTreeSet::new(),
            poisoned: false,
        })
    }
    pub(crate) fn push(&mut self, carrier: ControlCarrier) -> Result<()> {
        ensure!(!self.poisoned, "control batch requires restart");
        let result = self.push_inner(carrier);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn push_inner(&mut self, c: ControlCarrier) -> Result<()> {
        ensure!(
            c.id == self.id,
            "control carrier scope/serial/nonce mismatch"
        );
        ensure!(
            c.ordinal > 0 && !self.records.contains_key(&c.ordinal),
            "duplicate or zero control ordinal"
        );
        // Check encoded size before retaining a caller-built payload as well.
        let n = c.payload.encoded_len()?;
        u32::try_from(
            CARRIER_BYTES
                .checked_add(n)
                .context("control frame overflow")?,
        )?;
        let key = c.payload.key()?;
        ensure!(
            !self.keys.contains(&key),
            "duplicate normalized control payload key"
        );
        self.keys.insert(key);
        self.records.insert(c.ordinal, c);
        Ok(())
    }
    /// Canonical digest: domain || encoded envelope with zero digest || complete
    /// encoded carrier frames in ordinal order. All lengths, keys, cuts/floors,
    /// scopes, nonce and class counts are included. No native-layout hashing.
    pub(crate) fn finish(self) -> Result<(ControlEnvelope, Vec<ControlCarrier>)> {
        ensure!(!self.poisoned, "control batch requires restart");
        let mut counts = [0u64; CONTROL_CLASS_COUNT];
        let mut total = 0u64;
        for (&ordinal, c) in &self.records {
            total = total.checked_add(1).context("control ordinal overflow")?;
            ensure!(ordinal == total, "control batch has ordinal hole");
            counts[c.payload.class() as usize] += 1;
        }
        let mut envelope = ControlEnvelope {
            id: self.id,
            total,
            counts,
            digest: [0; 32],
        };
        let mut hash = Sha256::new();
        hash.update(DIGEST_DOMAIN);
        hash.update(envelope.encode()?);
        for c in self.records.values() {
            hash.update(c.encode()?);
        }
        envelope.digest = hash.finalize().into();
        Ok((envelope, self.records.into_values().collect()))
    }
    pub(crate) fn verify(self, expected: &ControlEnvelope) -> Result<Vec<ControlCarrier>> {
        expected.validate()?;
        let (actual, records) = self.finish()?;
        ensure!(&actual == expected, "control batch closure mismatch");
        Ok(records)
    }
}

fn encode_roots(out: &mut Vec<u8>, key: u64, version: u32, roots: &[u64]) -> Result<()> {
    put64(out, key);
    put32(out, version);
    put32(out, u32::try_from(roots.len())?);
    for id in roots {
        put64(out, *id);
    }
    Ok(())
}
fn put32(out: &mut Vec<u8>, n: u32) {
    out.extend_from_slice(&n.to_le_bytes());
}
fn put64(out: &mut Vec<u8>, n: u64) {
    out.extend_from_slice(&n.to_le_bytes());
}
fn frame(magic: &[u8; 8], len: usize, id: ControlBatchId) -> Result<Vec<u8>> {
    let len32 = u32::try_from(len).context("control frame exceeds u32 length")?;
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .context("control frame allocation failed")?;
    out.extend_from_slice(magic);
    put32(&mut out, len32);
    id.encode(&mut out);
    Ok(out)
}
fn read_frame<'a>(bytes: &'a [u8], magic: &[u8; 8]) -> Result<(Reader<'a>, ControlBatchId)> {
    ensure!(
        bytes.len() >= COMMON_BYTES && u32::try_from(bytes.len()).is_ok(),
        "invalid control frame length"
    );
    let mut r = Reader::new(bytes);
    ensure!(r.take(8)? == magic, "unknown control schema");
    ensure!(
        r.u32()? as usize == bytes.len(),
        "control frame length mismatch"
    );
    let id = ControlBatchId::decode(&mut r)?;
    Ok((r, id))
}
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }
    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .context("control decode offset overflow")?;
        let bytes = self
            .bytes
            .get(self.at..end)
            .context("truncated control frame")?;
        self.at = end;
        Ok(bytes)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn end(&self) -> Result<()> {
        ensure!(self.remaining() == 0, "trailing control bytes");
        Ok(())
    }
}

#[cfg(test)]
mod tests;
