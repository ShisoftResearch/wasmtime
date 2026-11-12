//! Private staged structural decoding and canonical closure verification.
//! Physical authentication belongs to the caller; none of these values alone
//! proves a committed LP or semantic completeness. Variable vectors advance
//! one element per unit using the synchronous codec's scalar validators.
//! Canonical bytes are encoded from decoded values, never trusted raw framing.
//! Successful completion drains auxiliary indexes incrementally. Allocator and
//! OS latency, and destruction after cancellation/error, are not real-time
//! bounds; storage/RAM remain proportional to the complete observed batch.
use super::*;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};

// Exact scalar schemas; this is not a group/frame policy cap. Variable payloads
// never reach this route, and each old decoder still checks its exact framing.
fn fixed_payload_limit(class: ControlClass) -> Result<usize> {
    Ok(match class {
        ControlClass::Copy => GcCopyCertificate::ENCODED_LEN,
        #[cfg(feature = "transaction-address-offset")]
        ControlClass::ChainMember => ChainMember::ENCODED_LEN,
        ControlClass::Size => 8 + 4 + 8,
        ControlClass::Cut => 20 + 4 + 16 + 4 + 8 + 8 + 4 + 16,
        ControlClass::Floors => 80,
        #[cfg(feature = "transaction-gc-offset-moving")]
        ControlClass::Move => super::super::direct_move::DirectMoveRecord::ENCODED_LEN,
        #[cfg(feature = "transaction-gc-offset-moving")]
        ControlClass::MovingEpoch => 8 + 8 + 20 + 8 + 8 + 8 + 8 + 4,
        #[cfg(feature = "transaction-gc-offset-moving")]
        ControlClass::TraceRebind => 188 + 340,
        _ => bail!("variable control payload requires staged decoding"),
    })
}

#[derive(Debug)]
pub(crate) struct DecodedCarrier {
    carrier: ControlCarrier,
    encoded_len: usize,
}
impl DecodedCarrier {
    pub(crate) fn identity(&self) -> (ControlBatchId, u64) {
        (self.carrier.id, self.carrier.ordinal)
    }
}

#[derive(Debug)]
enum DecodePhase {
    Start,
    Roots {
        key: PersistentRootKey,
        version: u32,
        count: usize,
        roots: Vec<u64>,
    },
    ContractRegions {
        dependencies: CaptureDependencyPolicy,
        count: usize,
        regions: Vec<ControlScope>,
    },
    ContractStreams {
        dependencies: CaptureDependencyPolicy,
        regions: Vec<ControlScope>,
        count: usize,
        streams: Vec<CapturedStream>,
    },
    #[cfg(feature = "transaction-gc-offset-moving")]
    PhysicalRoot {
        key: PersistentRootKey,
        version: u32,
        count: usize,
        slots: Vec<[u8; 16]>,
    },
    Done,
}

#[derive(Debug)]
pub(crate) struct CarrierDecodeCursor {
    phase: DecodePhase,
    id: Option<ControlBatchId>,
    ordinal: u64,
    at: usize,
    result: Option<DecodedCarrier>,
    scopes: BTreeSet<ControlScope>,
    poisoned: bool,
}
impl CarrierDecodeCursor {
    pub(crate) fn new() -> Self {
        Self {
            phase: DecodePhase::Start,
            id: None,
            ordinal: 0,
            at: 0,
            result: None,
            scopes: BTreeSet::new(),
            poisoned: false,
        }
    }
    /// One fixed header/payload or one root/scope/stream/physical slot. The
    /// caller retains the same authenticated owned frame for the whole decode.
    pub(crate) fn step(&mut self, bytes: &[u8]) -> Result<bool> {
        ensure!(!self.poisoned, "control frame decoder requires restart");
        let result = self.unit(bytes);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn complete(&mut self, payload: ControlPayload, len: usize) -> Result<bool> {
        ensure!(self.at == len, "trailing control bytes");
        self.result = Some(DecodedCarrier {
            carrier: ControlCarrier {
                id: self.id.context("control frame ID missing")?,
                ordinal: self.ordinal,
                payload,
            },
            encoded_len: len,
        });
        self.phase = DecodePhase::Done;
        Ok(true)
    }
    fn unit(&mut self, bytes: &[u8]) -> Result<bool> {
        ensure!(
            self.at <= bytes.len(),
            "control frame changed during staged decode"
        );
        let phase = core::mem::replace(&mut self.phase, DecodePhase::Done);
        match phase {
            DecodePhase::Start => {
                let (mut r, id) = read_frame(bytes, CARRIER_MAGIC)?;
                self.id = Some(id);
                self.ordinal = r.u64()?;
                ensure!(self.ordinal > 0, "zero control ordinal");
                let class = ControlClass::decode(r.u32()?)?;
                let n = r.u32()? as usize;
                ensure!(n == r.remaining(), "control payload length mismatch");
                self.at = r.at;
                match class {
                    ControlClass::Global | ControlClass::Table => {
                        let packed = r.u64()?;
                        let version = r.u32()?;
                        let count = r.u32()? as usize;
                        ensure!(
                            count.checked_mul(8) == Some(r.remaining()),
                            "invalid control root count/length"
                        );
                        let key = if class == ControlClass::Global {
                            ensure!(count <= 1, "control global has multiple roots");
                            unpack_persistent_global_root_index(packed)?
                        } else {
                            unpack_persistent_table_root_index(packed)?
                        };
                        self.at = r.at;
                        let mut roots = Vec::new();
                        roots
                            .try_reserve_exact(count)
                            .context("control roots allocation failed")?;
                        self.phase = DecodePhase::Roots {
                            key,
                            version,
                            count,
                            roots,
                        };
                    }
                    ControlClass::CaptureContract => {
                        let dependencies = match r.u32()? {
                            0 => CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
                            1 => CaptureDependencyPolicy::RetainImmutableLayouts,
                            _ => bail!("unknown capture dependency policy"),
                        };
                        let count = r.u32()? as usize;
                        ensure!(count > 0, "empty capture region inventory");
                        let n = count
                            .checked_mul(20)
                            .context("capture region length overflow")?;
                        ensure!(
                            n.checked_add(4).is_some_and(|n| n <= r.remaining()),
                            "truncated control frame"
                        );
                        self.at = r.at;
                        let mut regions = Vec::new();
                        regions
                            .try_reserve_exact(count)
                            .context("capture region allocation failed")?;
                        self.phase = DecodePhase::ContractRegions {
                            dependencies,
                            count,
                            regions,
                        };
                    }
                    #[cfg(feature = "transaction-gc-offset-moving")]
                    ControlClass::PhysicalRoot => {
                        ensure!(r.take(8)? == b"GCPR0001", "unknown physical root format");
                        let key = crate::runtime::transaction::persistent_root_key_from_logical_id(
                            r.u64()?,
                        )?
                        .context("invalid physical root key")?;
                        let version = r.u32()?;
                        let count = r.u32()? as usize;
                        ensure!(
                            count.checked_mul(16) == Some(r.remaining()),
                            "physical root slot framing mismatch"
                        );
                        ensure!(
                            !matches!(key, PersistentRootKey::Recovered),
                            "moving root must have a key"
                        );
                        crate::runtime::transaction::persistent_root_logical_id(key)?;
                        ensure!(
                            !matches!(key, PersistentRootKey::Global { .. }) || count == 1,
                            "moving global requires one physical slot"
                        );
                        self.at = r.at;
                        let mut slots = Vec::new();
                        slots
                            .try_reserve_exact(count)
                            .context("physical root allocation failed")?;
                        self.phase = DecodePhase::PhysicalRoot {
                            key,
                            version,
                            count,
                            slots,
                        };
                    }
                    _ => {
                        // All remaining schemas have a fixed maximum. Reject
                        // oversized framing BEFORE old decoders copy anything.
                        ensure!(
                            n <= fixed_payload_limit(class)?,
                            "fixed control payload exceeds schema size"
                        );
                        let payload = ControlPayload::decode(class, r.take(n)?)?;
                        r.end()?;
                        self.at = bytes.len();
                        return self.complete(payload, bytes.len());
                    }
                }
            }
            DecodePhase::Roots {
                key,
                version,
                count,
                mut roots,
            } => {
                if roots.len() == count {
                    let payload = match key {
                        PersistentRootKey::Global {
                            instance,
                            global_index,
                        } => ControlPayload::Global {
                            instance,
                            index: global_index,
                            version,
                            roots,
                        },
                        PersistentRootKey::TableElement(k) => ControlPayload::Table {
                            instance: k.instance,
                            table: k.table_index,
                            element: k.element_index,
                            version,
                            roots,
                        },
                        _ => bail!("unsupported control root key"),
                    };
                    return self.complete(payload, bytes.len());
                }
                let mut r = Reader::new(&bytes[self.at..]);
                let id = r.u64()?;
                validate_control_root(roots.last().copied(), id)?;
                roots
                    .try_reserve(1)
                    .context("control roots allocation failed")?;
                roots.push(id);
                self.at += r.at;
                self.phase = DecodePhase::Roots {
                    key,
                    version,
                    count,
                    roots,
                };
            }
            DecodePhase::ContractRegions {
                dependencies,
                count,
                mut regions,
            } => {
                let mut r = Reader::new(&bytes[self.at..]);
                if regions.len() < count {
                    let scope = ControlScope::decode(&mut r)?;
                    validate_capture_region(regions.last(), scope)?;
                    self.scopes.insert(scope);
                    regions
                        .try_reserve(1)
                        .context("capture region allocation failed")?;
                    regions.push(scope);
                    self.at += r.at;
                    self.phase = DecodePhase::ContractRegions {
                        dependencies,
                        count,
                        regions,
                    };
                } else {
                    let count = r.u32()? as usize;
                    ensure!(
                        count <= r.remaining() / 48,
                        "capture stream count/length mismatch"
                    );
                    self.at += r.at;
                    let mut streams = Vec::new();
                    streams
                        .try_reserve_exact(count)
                        .context("capture stream allocation failed")?;
                    self.phase = DecodePhase::ContractStreams {
                        dependencies,
                        regions,
                        count,
                        streams,
                    };
                }
            }
            DecodePhase::ContractStreams {
                dependencies,
                regions,
                count,
                mut streams,
            } => {
                if streams.len() < count {
                    let mut r = Reader::new(&bytes[self.at..]);
                    let n = r.u32()? as usize;
                    // CapturedStream has no variable vectors. Its decoder
                    // consumes only fixed scalar/optional-position fields.
                    let mut item = Reader::new(r.take(n)?);
                    let stream = CapturedStream::decode(&mut item)?;
                    item.end()?;
                    validate_capture_stream(
                        streams.last(),
                        &stream,
                        dependencies,
                        self.scopes.contains(&stream.scope),
                    )?;
                    streams
                        .try_reserve(1)
                        .context("capture stream allocation failed")?;
                    streams.push(stream);
                    self.at += r.at;
                    self.phase = DecodePhase::ContractStreams {
                        dependencies,
                        regions,
                        count,
                        streams,
                    };
                } else if self.scopes.pop_first().is_some() {
                    // Release auxiliary per-scope nodes with charged work.
                    self.phase = DecodePhase::ContractStreams {
                        dependencies,
                        regions,
                        count,
                        streams,
                    };
                } else {
                    return self.complete(
                        ControlPayload::CaptureContract(CaptureContract {
                            regions,
                            streams,
                            dependencies,
                        }),
                        bytes.len(),
                    );
                }
            }
            #[cfg(feature = "transaction-gc-offset-moving")]
            DecodePhase::PhysicalRoot {
                key,
                version,
                count,
                mut slots,
            } => {
                if slots.len() == count {
                    return self.complete(
                        ControlPayload::PhysicalRoot(super::super::direct_move::DirectMoveRoot {
                            key,
                            version,
                            slots,
                        }),
                        bytes.len(),
                    );
                }
                let mut r = Reader::new(&bytes[self.at..]);
                let slot: [u8; 16] = r.take(16)?.try_into().unwrap();
                super::super::direct_address::decode_direct_root_slot(&slot)?;
                slots
                    .try_reserve(1)
                    .context("physical root allocation failed")?;
                slots.push(slot);
                self.at += r.at;
                self.phase = DecodePhase::PhysicalRoot {
                    key,
                    version,
                    count,
                    slots,
                };
            }
            DecodePhase::Done => {
                self.phase = DecodePhase::Done;
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(crate) fn finish(mut self) -> Result<DecodedCarrier> {
        ensure!(
            !self.poisoned && matches!(self.phase, DecodePhase::Done),
            "control frame decode incomplete or failed"
        );
        self.result
            .take()
            .context("control frame decode result missing")
    }
}

/// Canonical encoder for a privately decoded carrier. Variable vectors are
/// emitted one element at a time using the same wire primitives as encode().
#[derive(Debug)]
struct CanonicalCarrier {
    decoded: DecodedCarrier,
    phase: u8,
    at: usize,
}
impl CanonicalCarrier {
    fn piece(&mut self) -> Result<Option<Vec<u8>>> {
        let c = &self.decoded.carrier;
        let mut out = Vec::new();
        if self.phase == 0 {
            out.extend_from_slice(CARRIER_MAGIC);
            put32(&mut out, u32::try_from(self.decoded.encoded_len)?);
            c.id.encode(&mut out);
            put64(&mut out, c.ordinal);
            put32(&mut out, c.payload.class() as u32);
            put32(
                &mut out,
                u32::try_from(self.decoded.encoded_len - CARRIER_BYTES)?,
            );
            self.phase = 1;
            return Ok(Some(out));
        }
        match &c.payload {
            ControlPayload::Global {
                instance,
                index,
                version,
                roots,
            } => {
                if self.phase == 1 {
                    put64(
                        &mut out,
                        pack_persistent_global_root_index(*instance, *index)?,
                    );
                    put32(&mut out, *version);
                    put32(&mut out, u32::try_from(roots.len())?);
                    self.phase = 2;
                } else if let Some(root) = roots.get(self.at) {
                    put64(&mut out, *root);
                    self.at += 1;
                } else {
                    return Ok(None);
                }
            }
            ControlPayload::Table {
                instance,
                table,
                element,
                version,
                roots,
            } => {
                if self.phase == 1 {
                    put64(
                        &mut out,
                        pack_persistent_table_root_index(TableElementKey {
                            instance: *instance,
                            table_index: *table,
                            element_index: *element,
                        })?,
                    );
                    put32(&mut out, *version);
                    put32(&mut out, u32::try_from(roots.len())?);
                    self.phase = 2;
                } else if let Some(root) = roots.get(self.at) {
                    put64(&mut out, *root);
                    self.at += 1;
                } else {
                    return Ok(None);
                }
            }
            ControlPayload::CaptureContract(contract) => {
                if self.phase == 1 {
                    put32(
                        &mut out,
                        match contract.dependencies {
                            CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc => 0,
                            CaptureDependencyPolicy::RetainImmutableLayouts => 1,
                        },
                    );
                    put32(&mut out, u32::try_from(contract.regions.len())?);
                    self.phase = 2;
                } else if self.phase == 2 {
                    if let Some(scope) = contract.regions.get(self.at) {
                        scope.encode(&mut out);
                        self.at += 1;
                    } else {
                        put32(&mut out, u32::try_from(contract.streams.len())?);
                        self.at = 0;
                        self.phase = 3;
                    }
                } else if let Some(stream) = contract.streams.get(self.at) {
                    put32(&mut out, u32::try_from(stream.encoded_len())?);
                    stream.encode(&mut out);
                    self.at += 1;
                } else {
                    return Ok(None);
                }
            }
            #[cfg(feature = "transaction-gc-offset-moving")]
            ControlPayload::PhysicalRoot(root) => {
                if self.phase == 1 {
                    out.extend_from_slice(b"GCPR0001");
                    put64(
                        &mut out,
                        crate::runtime::transaction::persistent_root_logical_id(root.key)?,
                    );
                    put32(&mut out, root.version);
                    put32(&mut out, u32::try_from(root.slots.len())?);
                    self.phase = 2;
                } else if let Some(slot) = root.slots.get(self.at) {
                    out.extend_from_slice(slot);
                    self.at += 1;
                } else {
                    return Ok(None);
                }
            }
            _ => {
                if self.phase != 1 {
                    return Ok(None);
                }
                c.payload.encode_into(&mut out)?;
                self.phase = 2;
            }
        }
        Ok(Some(out))
    }
}

#[derive(Debug)]
pub(crate) struct CarrierBatchVerifier {
    expected: ControlEnvelope,
    records: BTreeMap<u64, DecodedCarrier>,
    keys: BTreeSet<PayloadKey>,
    contract: Option<u64>,
    contract_regions: BTreeSet<ControlScope>,
    contract_cuts: BTreeMap<(ControlScope, u32), ControlCut>,
    cuts: BTreeMap<(ControlScope, u32), ControlCut>,
    index_at: usize,
    phase: u8,
    counts: [u64; CONTROL_CLASS_COUNT],
    total: u64,
    hash: Option<Sha256>,
    piece: Vec<u8>,
    piece_at: usize,
    encoding: Option<CanonicalCarrier>,
    output: Vec<ControlCarrier>,
    poisoned: bool,
}
impl CarrierBatchVerifier {
    pub(crate) fn new(expected: ControlEnvelope) -> Result<Self> {
        expected.validate()?;
        Ok(Self {
            expected,
            records: BTreeMap::new(),
            keys: BTreeSet::new(),
            contract: None,
            contract_regions: BTreeSet::new(),
            contract_cuts: BTreeMap::new(),
            cuts: BTreeMap::new(),
            index_at: 0,
            phase: 0,
            counts: [0; CONTROL_CLASS_COUNT],
            total: 0,
            hash: Some(Sha256::new()),
            piece: Vec::new(),
            piece_at: 0,
            encoding: None,
            output: Vec::new(),
            poisoned: false,
        })
    }
    pub(crate) fn push(&mut self, decoded: DecodedCarrier) -> Result<()> {
        ensure!(
            !self.poisoned && self.phase == 0,
            "control batch requires restart"
        );
        let result = self.insert(decoded);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn insert(&mut self, decoded: DecodedCarrier) -> Result<()> {
        let c = &decoded.carrier;
        ensure!(
            c.id == self.expected.id,
            "control carrier scope/serial/nonce mismatch"
        );
        ensure!(
            c.ordinal > 0 && !self.records.contains_key(&c.ordinal),
            "duplicate or zero control ordinal"
        );
        // Only the decoder can create DecodedCarrier; all variable payload
        // validation already completed. PhysicalRoot::key() would rewalk slots.
        let key = match &c.payload {
            #[cfg(feature = "transaction-gc-offset-moving")]
            ControlPayload::PhysicalRoot(root) => PayloadKey::Root(
                if matches!(root.key, PersistentRootKey::Global { .. }) {
                    ControlClass::Global as u32
                } else {
                    ControlClass::Table as u32
                },
                crate::runtime::transaction::persistent_root_logical_id(root.key)?
                    & ((1u64 << 60) - 1),
            ),
            _ => c.payload.key()?,
        };
        ensure!(
            self.keys.insert(key),
            "duplicate normalized control payload key"
        );
        match &c.payload {
            ControlPayload::CaptureContract(_) => {
                self.contract = Some(c.ordinal);
            }
            ControlPayload::Cut(cut) => {
                self.cuts.insert((cut.scope, cut.stream), cut.clone());
            }
            _ => {}
        }
        self.records.insert(c.ordinal, decoded);
        Ok(())
    }
    pub(crate) fn step(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        ensure!(!self.poisoned, "control batch requires restart");
        let result = self.advance(budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn advance(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        let mut progress = SourcePreparation::default();
        while progress.work < budget.work && self.phase != 6 {
            if self.piece_at < self.piece.len() {
                if progress.bytes == budget.bytes {
                    break;
                }
                let n = (self.piece.len() - self.piece_at)
                    .min(usize::try_from(budget.bytes - progress.bytes).unwrap_or(usize::MAX));
                self.hash
                    .as_mut()
                    .unwrap()
                    .update(&self.piece[self.piece_at..self.piece_at + n]);
                self.piece_at += n;
                progress.bytes += n as u64;
            } else {
                self.unit()?;
            }
            progress.work += 1;
        }
        progress.done = self.phase == 6;
        Ok(progress)
    }
    fn unit(&mut self) -> Result<()> {
        match self.phase {
            0 => {
                if let Some(ordinal) = self.contract {
                    let ControlPayload::CaptureContract(contract) =
                        &self.records[&ordinal].carrier.payload
                    else {
                        unreachable!()
                    };
                    if let Some(scope) = contract.regions.get(self.index_at) {
                        self.contract_regions.insert(*scope);
                        self.index_at += 1;
                    } else {
                        ensure!(
                            self.contract_regions.contains(&self.expected.id.scope),
                            "capture publisher scope is not inventoried"
                        );
                        self.index_at = 0;
                        self.phase = 1;
                    }
                } else {
                    self.phase = 2;
                }
            }
            1 => {
                let ControlPayload::CaptureContract(contract) =
                    &self.records[&self.contract.unwrap()].carrier.payload
                else {
                    unreachable!()
                };
                if let Some(stream) = contract.streams.get(self.index_at) {
                    if let CapturedStreamState::Closed(cut) = &stream.state {
                        self.contract_cuts
                            .insert((cut.scope, cut.stream), cut.clone());
                    }
                    self.index_at += 1;
                } else {
                    self.phase = 2;
                }
            }
            2 => {
                if let Some((key, cut)) = self.cuts.pop_first() {
                    ensure!(
                        self.contract.is_none() || self.contract_cuts.get(&key) == Some(&cut),
                        "standalone cut differs from capture inventory"
                    );
                } else {
                    self.output
                        .try_reserve_exact(self.records.len())
                        .context("control batch output allocation failed")?;
                    let mut zero = self.expected.clone();
                    zero.digest = [0; 32];
                    self.piece = DIGEST_DOMAIN.to_vec();
                    self.piece.extend_from_slice(&zero.encode()?);
                    self.piece_at = 0;
                    self.phase = 3;
                }
            }
            3 => {
                if let Some(encoding) = &mut self.encoding {
                    if let Some(piece) = encoding.piece()? {
                        self.piece = piece;
                        self.piece_at = 0;
                    } else {
                        let c = self.encoding.take().unwrap().decoded.carrier;
                        self.output
                            .try_reserve(1)
                            .context("control batch output allocation failed")?;
                        self.output.push(c);
                    }
                } else if let Some((ordinal, decoded)) = self.records.pop_first() {
                    self.total = self
                        .total
                        .checked_add(1)
                        .context("control ordinal overflow")?;
                    ensure!(ordinal == self.total, "control batch has ordinal hole");
                    self.counts[decoded.carrier.payload.class() as usize] += 1;
                    self.encoding = Some(CanonicalCarrier {
                        decoded,
                        phase: 0,
                        at: 0,
                    });
                } else {
                    let digest: [u8; 32] = self.hash.take().unwrap().finalize().into();
                    ensure!(
                        self.expected.total == self.total
                            && self.expected.counts == self.counts
                            && self.expected.digest == digest,
                        "control batch closure mismatch"
                    );
                    self.phase = 4;
                }
            }
            4 => {
                if self.keys.pop_first().is_none() {
                    self.phase = 5;
                }
            }
            5 => {
                if self.contract_regions.pop_first().is_some() {
                } else if self.contract_cuts.pop_first().is_none() {
                    self.phase = 6;
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub(crate) fn finish(self) -> Result<Vec<ControlCarrier>> {
        ensure!(
            !self.poisoned && self.phase == 6,
            "control batch verification incomplete or failed"
        );
        Ok(self.output)
    }
}

#[cfg(test)]
mod tests;
