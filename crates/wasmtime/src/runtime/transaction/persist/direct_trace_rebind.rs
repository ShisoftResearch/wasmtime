//! Exact retained-E rebinding carried only by a selected main control seal.
//! Wire decoding is structural; producer and cold selected validation establish
//! checkpoint commitment, complete inventory and immutable runtime context.
use super::direct_move::{DirectMoveRecord, MOVE_RETAINED_E};
use super::*;
use crate::runtime::transaction::durable_gc::{
    GcView,
    context::{ContextTag, blob_len, read_blob_leaf},
    paged::{PagedDurableGc, PagedGcConfig},
};
use crate::runtime::vm::block_region::ValidatedControlBundle;
use crate::runtime::vm::retained::RetainedObjectCut;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug)]
pub(crate) struct TraceMoveRequest {
    pub(crate) tracing_epoch: u64,
    pub(crate) view: GcView,
    pub(crate) context: Vec<u8>,
    pub(crate) original_cut: Vec<u8>,
    pub(crate) manifest: GcPageRef,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DirectTraceRebind {
    pub(crate) tracing_epoch: u64,
    pub(crate) tracing_view: GcView,
    pub(crate) original_cut_digest: [u8; 32],
    pub(crate) context: Vec<u8>,
    pub(crate) manifest: GcPageRef,
    pub(crate) inventory_digest: [u8; 32],
}
#[derive(Debug)]
pub(crate) struct PreparedDirectTraceRebind {
    payload: DirectTraceRebind,
}
impl PreparedDirectTraceRebind {
    pub(crate) fn payload(&self) -> &DirectTraceRebind {
        &self.payload
    }
    pub(super) fn prepare(
        reader: &GcPageReader,
        selected: &ValidatedControlBundle,
        request: TraceMoveRequest,
        records: &[DirectMoveRecord],
    ) -> Result<Self> {
        let payload = DirectTraceRebind {
            tracing_epoch: request.tracing_epoch,
            tracing_view: request.view,
            original_cut_digest: Sha256::digest(&request.original_cut).into(),
            context: request.context,
            manifest: request.manifest,
            inventory_digest: inventory_digest(
                records
                    .iter()
                    .filter(|r| r.roles & MOVE_RETAINED_E != 0)
                    .map(|r| {
                        (
                            r.expected.object,
                            r.expected.version,
                            r.kind,
                            r.expected.layout,
                            r.semantic_digest,
                        )
                    }),
            )?,
        };
        payload.validate_shape()?;
        ensure!(
            RetainedObjectCut::decode(&request.original_cut)?.encode()? == request.original_cut,
            "trace original cut is not canonical RTVIEW"
        );
        let latest = payload.validate_checkpoint(reader, selected)?;
        ensure!(
            latest == payload.manifest,
            "trace move anchor is not the latest acknowledged progress"
        );
        Ok(Self { payload })
    }
}
impl DirectTraceRebind {
    pub(crate) fn validate_collector(&self, collector: &PagedDurableGc) -> Result<()> {
        ensure!(
            collector.epoch() == self.tracing_epoch
                && collector.view() == self.tracing_view
                && collector.context() == self.context,
            "trace rebind differs from actual collector epoch/view/context"
        );
        let manifest = collector
            .manifest_ref()
            .context("trace collector lacks acknowledged checkpoint")?;
        ensure!(
            manifest.epoch == self.manifest.epoch && manifest.sequence >= self.manifest.sequence,
            "trace collector predates selected anchor"
        );
        Ok(())
    }
    fn validate_shape(&self) -> Result<()> {
        self.manifest.validate()?;
        ensure!(
            self.tracing_epoch > 0
                && self.manifest.kind == 1
                && self.manifest.region == 0
                && self.manifest.stream == PAGED_GC_STREAM
                && self.manifest.epoch == self.tracing_epoch,
            "trace anchor identity mismatch"
        );
        // Bytes 252..260: interleave flag, no final view, the collector
        // marker, Compacting reclamation, four zero bytes. Any collector
        // that supports offset relocation (`PersistentCollector::
        // OFFSET_RELOCATION`) may be bound; recovery checks the carrier
        // against the actual collector (`validate_collector`).
        let collector = self.context.get(254).copied().and_then(
            crate::runtime::transaction::TransactionPersistentCollector::from_context_marker,
        );
        ensure!(
            self.context.len() == 340
                && self.context.starts_with(b"RGC6")
                && self.context[252] <= 1
                && self.context[253] == 0
                && collector.is_some_and(|c| c.supports_offset_relocation())
                && self.context[255..260] == [0; 5]
                && self.context[260..340] == [0; 80],
            "trace rebinding requires exact exclusive unfinished-E runtime context"
        );
        for at in [12, 92, 172] {
            GcPageRef::decode(&self.context[at..at + 80])?;
        }
        Ok(())
    }
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        self.validate_shape()?;
        let mut b = b"GCTR0002".to_vec();
        for n in [
            self.tracing_epoch,
            self.tracing_view.generation,
            self.tracing_view.publication_cut,
            self.tracing_view.birth_frontier,
        ] {
            b.extend_from_slice(&n.to_le_bytes());
        }
        b.extend_from_slice(&self.original_cut_digest);
        b.extend_from_slice(&self.manifest.encode());
        b.extend_from_slice(&self.inventory_digest);
        b.extend_from_slice(&u32::try_from(self.context.len())?.to_le_bytes());
        b.extend_from_slice(&self.context);
        Ok(b)
    }
    pub(crate) fn decode(b: &[u8]) -> Result<Self> {
        ensure!(
            b.len() >= 188 && &b[..8] == b"GCTR0002",
            "invalid trace rebind framing"
        );
        let u64at = |at| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        let n = u32::from_le_bytes(b[184..188].try_into().unwrap()) as usize;
        ensure!(
            n.checked_add(188) == Some(b.len()),
            "trace context length mismatch"
        );
        let value = Self {
            tracing_epoch: u64at(8),
            tracing_view: GcView {
                generation: u64at(16),
                publication_cut: u64at(24),
                birth_frontier: u64at(32),
            },
            original_cut_digest: b[40..72].try_into().unwrap(),
            manifest: GcPageRef::decode(&b[72..152])?,
            inventory_digest: b[152..184].try_into().unwrap(),
            context: b[188..].to_vec(),
        };
        value.validate_shape()?;
        Ok(value)
    }
    /// Both anchor and latest are authenticated ordinary PGC LPs relative to
    /// the selected prefix. Later progress wins; the anchor is never fallback.
    pub(crate) fn validate_checkpoint(
        &self,
        reader: &GcPageReader,
        selected: &ValidatedControlBundle,
    ) -> Result<GcPageRef> {
        self.validate_shape()?;
        let latest = selected
            .trace_checkpoint_manifest(reader, self.manifest)?
            .context("trace PGC checkpoint missing")?;
        for reference in [self.manifest, latest] {
            let mut pages = reader.clone();
            let collector =
                PagedDurableGc::recover_ref(&mut pages, reference, PagedGcConfig::default())?;
            self.validate_collector(&collector)?;
            collector.validate_committed_storage(&mut pages)?;
        }
        let mut original = None;
        for (at, tag) in [
            (12, ContextTag::Roots),
            (92, ContextTag::Frontier),
            (172, ContextTag::View),
        ] {
            let reference = GcPageRef::decode(&self.context[at..at + 80])?;
            ensure!(
                reference.epoch == self.tracing_epoch && reference.stream == PAGED_GC_STREAM,
                "trace context reference belongs to another epoch"
            );
            let bytes = read_context(reader, reference, tag)?;
            if at == 12 {
                ensure!(
                    bytes.len() as u64
                        == u64::from_le_bytes(self.context[4..12].try_into().unwrap())
                            .checked_mul(8)
                            .context("trace root count overflow")?,
                    "trace root context count mismatch"
                );
            }
            if at == 172 {
                original = Some(bytes);
            }
        }
        let original = original.context("trace original cut missing")?;
        ensure!(
            <[u8; 32]>::from(Sha256::digest(&original)) == self.original_cut_digest,
            "trace original cut digest mismatch"
        );
        ensure!(
            RetainedObjectCut::decode(&original)?.encode()? == original,
            "trace cut is not exact canonical RTVIEW"
        );
        Ok(latest)
    }
    pub(crate) fn matches_cut(&self, cut: &RetainedObjectCut) -> Result<bool> {
        Ok(<[u8; 32]>::from(Sha256::digest(cut.encode()?)) == self.original_cut_digest)
    }
}

pub(crate) fn inventory_digest(
    entries: impl IntoIterator<Item = (u64, u32, u32, u32, [u8; 32])>,
) -> Result<[u8; 32]> {
    let mut entries = entries.into_iter().collect::<Vec<_>>();
    entries.sort_by_key(|e| (e.0, e.1));
    ensure!(
        entries.windows(2).all(|w| w[0].0 != w[1].0),
        "trace inventory repeats an identity"
    );
    let mut hash = Sha256::new();
    hash.update(b"wasmtime.direct-trace-inventory.normalized.v2\0");
    hash.update((entries.len() as u64).to_le_bytes());
    for (id, version, kind, layout, digest) in entries {
        ensure!(
            matches!(kind, 6 | 7) && layout != 0,
            "invalid trace inventory kind/layout"
        );
        hash.update(id.to_le_bytes());
        hash.update(version.to_le_bytes());
        hash.update(kind.to_le_bytes());
        hash.update(layout.to_le_bytes());
        hash.update(digest);
    }
    Ok(hash.finalize().into())
}
fn read_context(reader: &GcPageReader, reference: GcPageRef, tag: ContextTag) -> Result<Vec<u8>> {
    let mut pages = reader.clone();
    ensure!(
        pages.read_page(reference)?.get(4) == Some(&(tag as u8)),
        "trace context role mismatch"
    );
    let len = blob_len(&mut pages, reference)?;
    let mut bytes = Vec::new();
    let mut offset = 0;
    while offset < len {
        let (leaf, at) = read_blob_leaf(&mut pages, reference, offset)?;
        let part = leaf.get(at..).context("trace context cursor invalid")?;
        ensure!(
            !part.is_empty() && (part.len() as u64) <= len - offset,
            "trace context coverage mismatch"
        );
        bytes.extend_from_slice(part);
        offset += part.len() as u64;
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn binding() -> DirectTraceRebind {
        let page = GcPageRef {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: 1,
            block: 1,
            generation: 0,
            offset: 28,
            len: 64,
            stream: PAGED_GC_STREAM,
            txid: 1,
            epoch: 3,
            sequence: 1,
            checksum: 7,
            kind: 0,
        };
        let mut context = b"RGC6".to_vec();
        context.extend_from_slice(&0u64.to_le_bytes());
        for _ in 0..3 {
            context.extend_from_slice(&page.encode());
        }
        context.extend_from_slice(&[0; 88]);
        DirectTraceRebind {
            tracing_epoch: 3,
            tracing_view: GcView {
                generation: 1,
                publication_cut: 2,
                birth_frontier: 8,
            },
            original_cut_digest: [4; 32],
            context,
            manifest: GcPageRef { kind: 1, ..page },
            inventory_digest: [5; 32],
        }
    }
    #[test]
    fn trace_rebind_wire_requires_exact_context_and_complete_frame() -> Result<()> {
        let value = binding();
        let bytes = value.encode()?;
        assert_eq!(DirectTraceRebind::decode(&bytes)?, value);
        for n in 0..bytes.len() {
            assert!(DirectTraceRebind::decode(&bytes[..n]).is_err());
        }
        let mut extra = bytes;
        extra.push(0);
        assert!(DirectTraceRebind::decode(&extra).is_err());
        let mut foreign = value.clone();
        foreign.manifest.epoch += 1;
        assert!(foreign.encode().is_err());
        let mut interleaved = value;
        interleaved.context[252] = 2;
        assert!(interleaved.encode().is_err());
        Ok(())
    }
    #[test]
    fn trace_inventory_digest_is_canonical_and_binds_versions_and_semantics() -> Result<()> {
        let a = (1, 2, 6, 3, [7; 32]);
        let b = (4, 5, 7, 6, [8; 32]);
        let digest = inventory_digest([a, b])?;
        assert_eq!(digest, inventory_digest([b, a])?);
        assert_ne!(digest, inventory_digest([a, (4, 6, 7, 6, [8; 32])])?);
        assert_ne!(digest, inventory_digest([a, (4, 5, 7, 6, [9; 32])])?);
        assert!(inventory_digest([a, (1, 3, 6, 3, [7; 32])]).is_err());
        Ok(())
    }
}
