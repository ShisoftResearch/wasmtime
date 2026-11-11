//! Current selected seal/carrier data-prefix protection, one fixed range/unit.
use super::read::{BlockMeta, MetadataRead};
use super::*;
#[derive(Debug)]
pub(super) struct ProtectionCursor {
    prefix: MaintenancePrefix,
    position: ReplayPosition,
    entry: TxLogEntry,
    read: MetadataRead,
    meta: Option<BlockMeta>,
    phase: u8,
}
impl ProtectionCursor {
    pub(super) fn new(
        prefix: &MaintenancePrefix,
        position: ReplayPosition,
        entry: TxLogEntry,
    ) -> Result<Self> {
        ensure!(
            position.sequence >= prefix.endpoint.next_log_sequence,
            "selected control closure overlaps retired log prefix"
        );
        ensure!(
            (entry.tx_meta >> 1) >= prefix.endpoint.next_txid,
            "selected control transaction precedes preserved attempt floor"
        );
        Ok(Self {
            prefix: prefix.clone(),
            position,
            entry,
            read: MetadataRead::default(),
            meta: None,
            phase: 0,
        })
    }
    pub(super) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        while self.phase != 3 && p.work < budget.work && p.bytes < budget.bytes {
            let bytes = budget.bytes - p.bytes;
            p.bytes += match self.phase {
                0 => {
                    let scope = ControlScope {
                        incarnation_high: self.position.incarnation.high,
                        incarnation_low: self.position.incarnation.low,
                        region: 0, /* scope() validates the incarnation; caller selects the region */
                    };
                    let (n, done) = self.read.scope(view, scope, bytes)?;
                    if done {
                        self.phase = 1;
                    }
                    n
                }
                1 => {
                    let (n, m) = self.read.meta(view, self.entry.data_block, bytes)?;
                    if let Some(m) = m {
                        self.meta = Some(m);
                        self.phase = 2;
                    }
                    n
                }
                2 => {
                    let (n, h) = self.read.part(
                        view,
                        MetadataRead::block(view, self.meta.unwrap().chunk_start)?,
                        size_of::<DataChunkHeader>(),
                        bytes,
                    )?;
                    if let Some(h) = h {
                        let h = DataChunkHeader::from_bytes(h)?;
                        ensure!(
                            h.chunk_seq >= self.prefix.endpoint.next_object_data_sequence,
                            "selected control closure overlaps retired data prefix"
                        );
                        self.phase = 3;
                    }
                    n
                }
                _ => unreachable!(),
            };
            p.work += 1;
        }
        p.done = self.phase == 3;
        Ok(p)
    }
}
