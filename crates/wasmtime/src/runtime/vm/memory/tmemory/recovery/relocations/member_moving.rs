//! Reducer for selected-member E moves. A matching publication key is never a
//! lineage edge: joins require an identical carried descriptor, an exact prior
//! moving destination/batch, or the exact certified ordinary source member.
use super::*;
use crate::runtime::transaction::persist::direct_move::DirectMoveSourceAuthority;

impl ObjectCandidate {
    pub(super) fn join_member_moving<'a>(&'a self, other: &'a Self) -> Result<&'a Self> {
        if let (Some(a), Some(b)) = (self.moving_witness(), other.moving_witness()) {
            ensure!(
                a.batch().scope == b.batch().scope,
                "moving candidates have foreign selected scopes"
            );
            if a.record() == b.record() {
                // A fact-preserving carry changes its selected witness batch,
                // never the encoded source provenance of the old descriptor.
                return Ok(if b.batch().serial > a.batch().serial {
                    other
                } else {
                    self
                });
            }
            ensure!(
                a.record().epoch != b.record().epoch,
                "conflicting moving epoch record"
            );
            let (new, old, selected) = if a.record().epoch > b.record().epoch {
                (a, b, self)
            } else {
                (b, a, other)
            };
            let DirectMoveSourceAuthority::SelectedCommittedMember { batch, member } =
                new.record().authority
            else {
                bail!("ordinary moving authority cannot replace selected-member lineage");
            };
            ensure!(
                batch == old.batch()
                    && member.reference == old.record().replacement
                    && new.record().expected == old.record().replacement
                    && new.record().kind == old.record().kind
                    && member.publication == old.record().authority.publication()
                    && new.record().semantic_digest == old.record().semantic_digest,
                "selected moving candidate lacks exact prior destination lineage"
            );
            return Ok(selected);
        }
        let (selected, previous) = if self.moving_witness().is_some() {
            (self, other)
        } else {
            (other, self)
        };
        let record = selected
            .moving_witness()
            .context("member join lacks moving witness")?
            .record();
        let DirectMoveSourceAuthority::SelectedCommittedMember { member, .. } = record.authority
        else {
            bail!("member join lacks selected-member authority");
        };
        if let Some(origin) = previous.ordinary_origin() {
            let bound = origin.bind(member.reference, record.kind)?;
            ensure!(
                bound.stream == member.publication.stream
                    && bound.txid == member.publication.transaction,
                "selected moving source conflicts with exact ordinary member"
            );
        } else if let Some(copy) = previous.certificate() {
            ensure!(
                copy.replacement == member.reference
                    && copy.kind == record.kind
                    && copy.origin.stream == member.publication.stream
                    && copy.origin.txid == member.publication.transaction,
                "selected moving source conflicts with certified physical member"
            );
        } else {
            bail!("selected moving candidate has no explicit source lineage");
        }
        Ok(selected)
    }
}
